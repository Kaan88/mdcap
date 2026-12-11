//! Windows process and shared-memory edge of the codec protocol.

use std::{
    io::{self, Read},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use mdcap_model::image_export::{ImageFormat, ImageOptions};
use mdcap_proto::codec::{self, Codec, Request};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE,
        },
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
                JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, SetInformationJobObject,
            },
            Memory::{
                CreateFileMappingW, FILE_MAP, FILE_MAP_READ, FILE_MAP_WRITE,
                MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            },
            Threading::{CREATE_NO_WINDOW, GetCurrentProcess},
        },
    },
    core::PCWSTR,
};

use crate::{Error, RgbaImage, animation, local_encode, output_limit, validate};

const WALL_LIMIT: Duration = Duration::from_secs(45);
const PROCESS_CPU_100NS: i64 = 30 * 10_000_000;
const PROCESS_COMMIT_LIMIT: usize = 1024 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Clone this token to cancel from another thread. Use a fresh token for a new request.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn check(&self) -> Result<(), Error> {
        if self.0.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub struct EncodeContext {
    helper: PathBuf,
    pub cancellation: Cancellation,
}

impl EncodeContext {
    pub fn installed() -> Result<Self, Error> {
        let helper = std::env::current_exe()
            .map_err(Error::Helper)?
            .with_file_name("mdcap-app.exe");
        Ok(Self::with_helper(helper))
    }

    /// Override the installed path with an absolute path to a trusted mdcap-app executable.
    pub fn with_helper(helper: PathBuf) -> Self {
        Self {
            helper,
            cancellation: Cancellation::default(),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.helper);
        command.args([mdcap_proto::args::CODEC, "--worker"]);
        command
    }
}

/// The same routing as [crate::encode], with an explicitly cancellable helper request.
/// JPEG and PNG check cancellation before and after their synchronous local encode.
pub fn encode_with(
    image: RgbaImage<'_>,
    options: ImageOptions,
    context: &EncodeContext,
) -> Result<Vec<u8>, Error> {
    context.cancellation.check()?;
    validate(image, options)?;
    if let Some(result) = local_encode(image, options) {
        context.cancellation.check()?;
        return result;
    }
    encode_remote(image, options, context)
}

pub(crate) fn encode_remote(
    image: RgbaImage<'_>,
    options: ImageOptions,
    context: &EncodeContext,
) -> Result<Vec<u8>, Error> {
    let codec = match options.format {
        ImageFormat::WebP => Codec::WebP,
        ImageFormat::Avif => Codec::Avif,
        ImageFormat::JpegXl => Codec::JpegXl,
        _ => unreachable!("caller routes local formats"),
    };
    let budget = Budget::new(&context.cancellation, WALL_LIMIT);
    budget.check()?;
    let request = Request {
        codec,
        quality: options.quality,
        lossless: options.lossless,
        width: image.width,
        height: image.height,
        frames: 1,
        max_output: output_limit(options),
        section: 1,
    };
    let mut section = Section::new(request.input_len().map_err(|_| Error::InvalidInput)?)?;
    section.view.bytes_mut()[4..].copy_from_slice(image.pixels);
    exchange(request, &section, &budget, || context.command())
}

/// Encode a looped animation from decoded frames. Each sampled frame fills the
/// fitted canvas. A file over the selected byte cap returns [Error::SizeLimit].
pub fn encode_animated_webp(
    frames: &[animation::DecodedFrame<'_>],
    options: &animation::AnimationOptions,
    context: &EncodeContext,
) -> Result<Vec<u8>, Error> {
    let budget = Budget::new(&context.cancellation, WALL_LIMIT);
    budget.check()?;
    let plan = animation::plan(frames, options)?;
    let request = Request {
        codec: Codec::AnimatedWebP,
        quality: options.quality,
        lossless: options.lossless,
        width: plan.width,
        height: plan.height,
        frames: plan.frames.len() as u32,
        max_output: options
            .max_size
            .unwrap_or(codec::MAX_OUTPUT_BYTES)
            .min(codec::MAX_OUTPUT_BYTES),
        section: 1,
    };
    let mut section = Section::new(request.input_len().map_err(|_| Error::InvalidInput)?)?;
    let stride = codec::rgba_len(plan.width, plan.height).unwrap() as usize + 4;
    for ((index, delay), frame) in plan
        .frames
        .into_iter()
        .zip(section.view.bytes_mut().chunks_exact_mut(stride))
    {
        budget.check()?;
        frame[..4].copy_from_slice(&delay.to_le_bytes());
        animation::scale(
            frames[index].image,
            plan.width,
            plan.height,
            &mut frame[4..],
            || budget.check(),
        )?;
    }
    exchange(request, &section, &budget, || context.command())
}

struct Budget<'a> {
    cancellation: &'a Cancellation,
    deadline: Instant,
}

impl<'a> Budget<'a> {
    fn new(cancellation: &'a Cancellation, time: Duration) -> Self {
        Self {
            cancellation,
            deadline: Instant::now() + time,
        }
    }

    fn check(&self) -> Result<(), Error> {
        self.cancellation.check()?;
        if Instant::now() >= self.deadline {
            Err(Error::TimedOut)
        } else {
            Ok(())
        }
    }
}

fn exchange(
    request: Request,
    section: &Section,
    budget: &Budget<'_>,
    mut command: impl FnMut() -> Command,
) -> Result<Vec<u8>, Error> {
    budget.check()?;
    match attempt(request, section, budget, command()) {
        Err(Error::Helper(_)) => {
            budget.check()?;
            attempt(request, section, budget, command())
        }
        result => result,
    }
}

fn attempt(
    mut request: Request,
    section: &Section,
    budget: &Budget<'_>,
    mut command: Command,
) -> Result<Vec<u8>, Error> {
    let job = job()?;
    let child = command
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(Error::Helper)?;
    let mut running = Running { child, job };
    let process = HANDLE(running.child.as_raw_handle());
    // SAFETY: both handles live through this call. The child waits for the request
    // on stdin, so no encoder runs until the process has been placed in its job.
    unsafe { AssignProcessToJobObject(running.job.0, process) }.map_err(os_error)?;
    request.section = section.duplicate_into(process)?;
    let stdin = running.child.stdin.take().unwrap();
    // One header fits in an empty pipe, even if the child has not started reading.
    request.write(stdin).map_err(Error::Helper)?;
    let mut stdout = running.child.stdout.take().unwrap();
    let (send, receive) = mpsc::sync_channel(1);
    let reader = thread::Builder::new()
        .name("codec reply".into())
        .spawn(move || {
            let reply = codec::read_reply(&mut stdout, request.max_output).and_then(|reply| {
                if stdout.read(&mut [0; 1])? == 0 {
                    Ok(reply)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "extra bytes after codec reply",
                    ))
                }
            });
            let _ = send.send(reply);
        })
        .map_err(Error::Helper)?;

    let reply = loop {
        if let Err(error) = budget.check() {
            break Err(error);
        }
        let wait = POLL_INTERVAL.min(budget.deadline.saturating_duration_since(Instant::now()));
        match receive.recv_timeout(wait) {
            Ok(reply) => break budget.check().and_then(|()| reply.map_err(Error::Helper)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err(Error::Helper(io::Error::other("codec reply reader exited")));
            }
        }
    };

    // A verified reply includes EOF. Check the worker's status under the same deadline.
    let result = reply.and_then(|result| {
        loop {
            budget.check()?;
            if let Some(status) = running.child.try_wait().map_err(Error::Helper)? {
                return if status.success() {
                    result.map_err(Error::from)
                } else {
                    Err(Error::Helper(io::Error::other(format!(
                        "codec process exited with {status}"
                    ))))
                };
            }
            thread::sleep(
                POLL_INTERVAL.min(budget.deadline.saturating_duration_since(Instant::now())),
            );
        }
    });
    // Termination releases the inherited pipe on error before joining the reader.
    drop(running);
    let _ = reader.join();
    result
}

fn os_error(error: windows::core::Error) -> Error {
    Error::Helper(io::Error::from(error))
}

fn job() -> Result<Handle, Error> {
    // SAFETY: unnamed, noninheritable job and an initialized limits structure.
    unsafe {
        let job = Handle(CreateJobObjectW(None, PCWSTR::null()).map_err(os_error)?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_PROCESS_TIME
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.BasicLimitInformation.PerProcessUserTimeLimit = PROCESS_CPU_100NS;
        limits.ProcessMemoryLimit = PROCESS_COMMIT_LIMIT;
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&limits) as u32,
        )
        .map_err(os_error)?;
        Ok(job)
    }
}

struct Running {
    child: Child,
    job: Handle,
}

impl Drop for Running {
    fn drop(&mut self) {
        // Also covers a child whose job assignment failed.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: we own this handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Section {
    view: View,
    handle: Handle,
}

impl Section {
    fn new(len: usize) -> Result<Self, Error> {
        // SAFETY: pagefile-backed, unnamed section. Its initial contents are zero.
        let handle = Handle(
            unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    len as u32,
                    PCWSTR::null(),
                )
            }
            .map_err(os_error)?,
        );
        let view = View::map(&handle, len, FILE_MAP_WRITE)?;
        Ok(Self { view, handle })
    }

    fn duplicate_into(&self, process: HANDLE) -> Result<u64, Error> {
        let mut remote = HANDLE::default();
        // SAFETY: the caller owns a live child and this section. The duplicate is
        // a read-only handle in the child, where it will be closed.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.handle.0,
                process,
                &mut remote,
                FILE_MAP_READ.0,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
        }
        .map_err(os_error)?;
        Ok(remote.0 as usize as u64)
    }
}

pub(crate) struct View {
    address: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl View {
    fn map(handle: &Handle, len: usize, access: FILE_MAP) -> Result<Self, Error> {
        // SAFETY: the kernel validates the requested size and access against the section.
        let address = unsafe { MapViewOfFile(handle.0, access, 0, 0, len) };
        if address.Value.is_null() {
            return Err(Error::Helper(io::Error::last_os_error()));
        }
        Ok(Self { address, len })
    }

    #[cfg(feature = "worker")]
    pub(crate) fn from_request(request: Request) -> Result<Self, Error> {
        let len = request.input_len().map_err(|_| Error::InvalidInput)?;
        let value = usize::try_from(request.section).map_err(|_| Error::InvalidInput)?;
        // Map before taking ownership so malformed request values referring to
        // other handles cannot cause them to be closed by this operation.
        let handle = std::mem::ManuallyDrop::new(Handle(HANDLE(value as *mut _)));
        let view = Self::map(&handle, len, FILE_MAP_READ)?;
        drop(std::mem::ManuallyDrop::into_inner(handle));
        Ok(view)
    }

    #[cfg(feature = "worker")]
    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: mapped read-only for the complete slice length. The client
        // stops writing before transmitting the section handle.
        unsafe { std::slice::from_raw_parts(self.address.Value.cast(), self.len) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: only the client calls this on its writable view during preparation.
        unsafe { std::slice::from_raw_parts_mut(self.address.Value.cast(), self.len) }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: this is the address returned by MapViewOfFile, owned by us.
        unsafe {
            let _ = UnmapViewOfFile(self.address);
        }
    }
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
