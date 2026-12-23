//! Windows process and shared-memory edge of the codec protocol.

use std::{
    fs::File,
    io::{self, Read},
    os::windows::{ffi::OsStrExt, io::FromRawHandle},
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use mdcap_model::image_export::{ImageFormat, ImageOptions};
use mdcap_proto::codec::{self, Codec, Request};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, ERROR_BROKEN_PIPE,
            ERROR_NO_DATA, GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
            SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::SECURITY_ATTRIBUTES,
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile,
        },
        System::{
            JobObjects::{
                CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
                JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, SetInformationJobObject,
            },
            Memory::{
                CreateFileMappingW, FILE_MAP, FILE_MAP_READ, FILE_MAP_WRITE,
                MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            },
            Pipes::{CreateNamedPipeW, CreatePipe, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS},
            Threading::{
                CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
                EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
                PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
                UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    },
    core::{PCWSTR, PWSTR},
};

use crate::{Error, RgbaImage, animation, local_encode, output_limit, validate};

const WALL_LIMIT: Duration = Duration::from_secs(45);
const PROCESS_CPU_100NS: i64 = 30 * 10_000_000;
// Wide AVIF encodes colour and alpha in parallel, so CPU seconds can greatly
// exceed elapsed seconds. The same wall deadline applies to every codec.
const AVIF_CPU_100NS: i64 = 120 * 10_000_000;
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

    fn poll_interval(&self) -> Duration {
        POLL_INTERVAL.min(self.deadline.saturating_duration_since(Instant::now()))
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
    request: Request,
    section: &Section,
    budget: &Budget<'_>,
    command: Command,
) -> Result<Vec<u8>, Error> {
    let bytes = converse(
        &command,
        job(request.codec)?,
        section,
        budget,
        |stdin, handle| {
            Request {
                section: handle,
                ..request
            }
            .write(stdin)
        },
        |reader| codec::read_reply(reader, request.max_output),
    )?
    .map_err(Error::from)?;
    super::validate_output::check(request, &bytes).map_err(Error::Helper)?;
    budget.check()?;
    Ok(bytes)
}

/// Starts one worker in its job, gives it the section and the request, reads its whole reply
/// and waits for it to end well.
fn converse<T>(
    command: &Command,
    job: Handle,
    section: &Section,
    budget: &Budget<'_>,
    ask: impl FnOnce(File, u64) -> io::Result<()>,
    read: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> Result<T, Error> {
    let (process, stdin, stdout) = launch(command, &job)?;
    budget.check()?;
    let handle = section.duplicate_into(process.0)?;
    // The request is far smaller than an empty pipe. The write owns and closes stdin.
    ask(stdin, handle).map_err(Error::Helper)?;
    let mut reader = ReplyPipe {
        pipe: &stdout,
        producer: process.0,
        budget,
    };
    let reply = reader.receive_with(read);
    // The nonblocking reader may have returned because the shared budget expired.
    budget.check()?;
    if let Err(error) = &reply
        && error.kind() != io::ErrorKind::UnexpectedEof
    {
        return Err(Error::Helper(reply.err().unwrap()));
    }
    loop {
        budget.check()?;
        // SAFETY: the process handle is owned and remains open.
        match unsafe { WaitForSingleObject(process.0, 0) } {
            WAIT_OBJECT_0 => break,
            WAIT_TIMEOUT => thread::sleep(budget.poll_interval()),
            _ => return Err(Error::Helper(io::Error::last_os_error())),
        }
    }
    let mut code = 0;
    // SAFETY: this process has exited, and the output pointer remains valid.
    unsafe { GetExitCodeProcess(process.0, &mut code) }.map_err(os_error)?;
    if code != 0 {
        return Err(Error::Helper(io::Error::other(format!(
            "helper process exited with {code:#010x}"
        ))));
    }
    reply.map_err(Error::Helper)
}

/// One request to another worker mode of the helper executable, under the same boundary as an
/// encode: a hidden process in a job with commit, processor-time and process-count limits that
/// dies with its parent, bounded pipes, and pixels in a section it can only read.
pub struct Errand<'a> {
    /// An absolute path to a trusted mdcap-app executable.
    pub helper: &'a std::path::Path,
    pub args: &'a [&'a str],
    /// What the section holds.
    pub input: &'a [u8],
    /// The deadline for everything, a second process after a crash included.
    pub wall: Duration,
    /// Processor time for one process.
    pub cpu: Duration,
}

impl Errand<'_> {
    /// Runs it. `ask` writes the request, which names the section by the handle it is given;
    /// `read` reads and checks the reply. A worker that crashes, or whose reply `read`
    /// refuses, is replaced by a fresh one once. A deadline or a cancellation ends the
    /// worker and is not tried again.
    pub fn run<T>(
        &self,
        cancellation: &Cancellation,
        ask: impl Fn(File, u64) -> io::Result<()>,
        read: impl Fn(&mut dyn Read) -> io::Result<T>,
    ) -> Result<T, Error> {
        let budget = Budget::new(cancellation, self.wall);
        budget.check()?;
        let mut section = Section::new(self.input.len())?;
        section.view.bytes_mut().copy_from_slice(self.input);
        let attempt = || {
            let mut command = Command::new(self.helper);
            command.args(self.args);
            let cpu = i64::try_from(self.cpu.as_nanos() / 100).unwrap_or(i64::MAX);
            converse(&command, limited_job(cpu)?, &section, &budget, &ask, &read)
        };
        match attempt() {
            Err(Error::Helper(_)) => {
                budget.check()?;
                attempt()
            }
            result => result,
        }
    }
}

/// The worker's side of an [`Errand`]'s section.
#[cfg(feature = "worker")]
pub struct SectionView(View);

#[cfg(feature = "worker")]
impl SectionView {
    /// Maps the section a request names, read-only, and closes the handle.
    pub fn open(handle: u64, len: usize) -> Result<Self, Error> {
        View::open(handle, len).map(Self)
    }

    pub fn bytes(&self) -> &[u8] {
        self.0.bytes()
    }
}

/// PIPE_NOWAIT guarantees that a read cannot keep us waiting on a stray writer.
struct ReplyPipe<'a> {
    pipe: &'a Handle,
    producer: HANDLE,
    budget: &'a Budget<'a>,
}

impl ReplyPipe<'_> {
    #[cfg(test)]
    fn receive(&mut self, max: u32) -> io::Result<Result<Vec<u8>, codec::Failure>> {
        self.receive_with(|reader| codec::read_reply(reader, max))
    }

    fn receive_with<T>(
        &mut self,
        read: impl FnOnce(&mut dyn Read) -> io::Result<T>,
    ) -> io::Result<T> {
        let reply = read(self)?;
        if self.read(&mut [0; 1])? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "extra bytes after the helper's reply",
            ));
        }
        Ok(reply)
    }
}

impl Read for ReplyPipe<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            self.budget.check().map_err(io::Error::other)?;
            // Check before reading so even the producer's last write is visible to
            // this read. An empty pipe after exit is final for this producer.
            // SAFETY: the intended producer's process handle remains live.
            let exited = match unsafe { WaitForSingleObject(self.producer, 0) } {
                WAIT_OBJECT_0 => true,
                WAIT_TIMEOUT => false,
                _ => return Err(io::Error::last_os_error()),
            };
            let mut received = 0;
            // SAFETY: a synchronous read into a live slice from our nonblocking pipe.
            match unsafe { ReadFile(self.pipe.0, Some(buffer), Some(&mut received), None) } {
                Ok(()) => return Ok(received as usize),
                Err(err) if err.code() == ERROR_BROKEN_PIPE.to_hresult() => return Ok(0),
                Err(err) if err.code() == ERROR_NO_DATA.to_hresult() => {
                    if exited {
                        return Ok(0);
                    }
                    thread::sleep(self.budget.poll_interval());
                }
                Err(err) => return Err(io::Error::from(err)),
            }
        }
    }
}

static PIPE_COUNTER: AtomicU32 = AtomicU32::new(0);

fn reply_pipe(inherit: &SECURITY_ATTRIBUTES) -> Result<(Handle, Handle), Error> {
    let name: Vec<u16> = format!(
        r"\\.\pipe\mdcap-codec-{}-{}",
        std::process::id(),
        PIPE_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    // SAFETY: name and attributes live through both calls, and each successful handle is owned.
    unsafe {
        let server = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(PIPE_ACCESS_INBOUND.0 | FILE_FLAG_FIRST_PIPE_INSTANCE.0),
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            64 * 1024,
            0,
            None,
        );
        if server.is_invalid() {
            return Err(Error::Helper(io::Error::last_os_error()));
        }
        let server = Handle(server);
        let writer = open_output(PCWSTR(name.as_ptr()), inherit)?;
        Ok((server, writer))
    }
}

fn open_output(name: PCWSTR, inherit: &SECURITY_ATTRIBUTES) -> Result<Handle, Error> {
    // SAFETY: the callers supply a live nul-terminated name and inheritance descriptor.
    unsafe {
        CreateFileW(
            name,
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(inherit),
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map(Handle)
    .map_err(os_error)
}

fn launch(command: &Command, job: &Handle) -> Result<(Handle, File, Handle), Error> {
    let inherit = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: true.into(),
        ..Default::default()
    };
    let mut child_in = HANDLE::default();
    let mut parent_in = HANDLE::default();
    // SAFETY: both output pointers and the security attributes are valid.
    unsafe { CreatePipe(&mut child_in, &mut parent_in, Some(&inherit), 0) }.map_err(os_error)?;
    let child_in = Handle(child_in);
    // SAFETY: ownership of the successful write handle passes to File.
    let parent_in = unsafe { File::from_raw_handle(parent_in.0) };
    use std::os::windows::io::AsRawHandle;
    // SAFETY: this file remains open and must never be inherited by another process.
    unsafe {
        SetHandleInformation(
            HANDLE(parent_in.as_raw_handle()),
            HANDLE_FLAG_INHERIT.0,
            Default::default(),
        )
    }
    .map_err(os_error)?;

    let (parent_out, child_out) = reply_pipe(&inherit)?;
    let nul = windows::core::w!("NUL");
    let child_err = open_output(nul, &inherit)?;
    let handles = [child_in.0, child_out.0, child_err.0];
    let jobs = [job.0];
    let attributes = Attributes::new(&handles, &jobs)?;
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: handles[0],
            hStdOutput: handles[1],
            hStdError: handles[2],
            ..Default::default()
        },
        lpAttributeList: attributes.list,
    };
    let app: Vec<u16> = command.get_program().encode_wide().chain(Some(0)).collect();
    let mut line = Vec::new();
    for arg in std::iter::once(command.get_program()).chain(command.get_args()) {
        if !line.is_empty() {
            line.push(u16::from(b' '));
        }
        quote(arg, &mut line);
    }
    line.push(0);
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: valid argument buffers, explicit inherited handles, and job-at-creation.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            None,
            PCWSTR::null(),
            &startup.StartupInfo,
            &mut info,
        )
    }
    .map_err(os_error)?;
    drop(Handle(info.hThread));
    Ok((Handle(info.hProcess), parent_in, parent_out))
}

fn quote(arg: &std::ffi::OsStr, line: &mut Vec<u16>) {
    let slash = u16::from(b'\\');
    let quote = u16::from(b'"');
    let mut slashes = 0;
    line.push(quote);
    for c in arg.encode_wide() {
        if c == slash {
            slashes += 1;
            continue;
        }
        let count = if c == quote { slashes * 2 + 1 } else { slashes };
        line.extend(std::iter::repeat_n(slash, count));
        line.push(c);
        slashes = 0;
    }
    line.extend(std::iter::repeat_n(slash, slashes * 2));
    line.push(quote);
}

struct Attributes<'a> {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
    _handles: &'a [HANDLE],
    _jobs: &'a [HANDLE],
}

impl<'a> Attributes<'a> {
    fn new(handles: &'a [HANDLE], jobs: &'a [HANDLE]) -> Result<Self, Error> {
        let mut bytes = 0;
        // SAFETY: initialize suitably aligned memory. Attribute values remain borrowed
        // throughout the list's lifetime. Drop deletes the list before freeing its storage.
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, 2, None, &mut bytes);
            let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(list), 2, None, &mut bytes).map_err(os_error)?;
            let attributes = Self {
                list,
                _storage: storage,
                _handles: handles,
                _jobs: jobs,
            };
            for (key, value) in [
                (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles),
                (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs),
            ] {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    key as usize,
                    Some(value.as_ptr().cast()),
                    size_of_val(value),
                    None,
                    None,
                )
                .map_err(os_error)?;
            }
            Ok(attributes)
        }
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: the list was initialized once in the owned allocation.
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

fn os_error(error: windows::core::Error) -> Error {
    Error::Helper(io::Error::from(error))
}

fn job(codec: Codec) -> Result<Handle, Error> {
    limited_job(if codec == Codec::Avif {
        AVIF_CPU_100NS
    } else {
        PROCESS_CPU_100NS
    })
}

fn limited_job(cpu_100ns: i64) -> Result<Handle, Error> {
    // SAFETY: unnamed, noninheritable job and an initialized limits structure.
    unsafe {
        let job = Handle(CreateJobObjectW(None, PCWSTR::null()).map_err(os_error)?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_PROCESS_TIME
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.BasicLimitInformation.PerProcessUserTimeLimit = cpu_100ns;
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
        Self::open(request.section, len)
    }

    #[cfg(feature = "worker")]
    fn open(section: u64, len: usize) -> Result<Self, Error> {
        let value = usize::try_from(section).map_err(|_| Error::InvalidInput)?;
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
