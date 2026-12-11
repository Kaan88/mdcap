//! Starting the capture child and talking to it without a thread.
//!
//! The child is `mdcap-app.exe shot --standby`, created suspended with no window inside the
//! resident's kill-on-close job, then resumed.
//!
//! Its standard input is an anonymous pipe: the resident writes one short line to it, which fits
//! the pipe's buffer, so the write never waits. Its standard output is a named pipe whose
//! resident end is opened for overlapped reads. One read is always outstanding on it; its event
//! and the child's process handle are what the resident's loop waits on, beside its message
//! queue, in `MsgWaitForMultipleObjectsEx`. So the child's lines are read by the one resident
//! thread with no reader thread and no polling: the thread sleeps until a line arrives, the child
//! exits, or a message comes. This was chosen over a blocked reader thread per child because it
//! keeps the resident at one thread while idle, which the idle requirement asks for, and makes
//! the order of events (a line before the exit that followed it) one thread's order.
//!
//! Deliberately not here: what the lines mean (that is `mdcap-proto` and the standby machine).

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT,
    SetHandleInformation, WAIT_OBJECT_0,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject,
};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, CreatePipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_BREAKAWAY_FROM_JOB, CREATE_SUSPENDED, CreateEventW,
    CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcess, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use super::{Owned, wide};

/// The job object every child is put into.
pub struct Job(Owned);

// SAFETY: Windows job handles can be used and closed from any thread. The handle
// stays owned while a launch borrows it, and assignment only changes kernel state.
unsafe impl Send for Job {}
// SAFETY: Sharing a job only permits reading its handle and assigning processes to it.
unsafe impl Sync for Job {}

impl Job {
    /// Give exited helpers a moment to leave the job's process list. The one
    /// idle standby is allowed throughout.
    pub(super) fn wait_until_only(&self, standby_pid: Option<u32>, timeout_ms: u64) -> bool {
        let deadline = super::now_ms() + timeout_ms;
        loop {
            if self.has_only(standby_pid) {
                return true;
            }
            if super::now_ms() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn has_only(&self, standby_pid: Option<u32>) -> bool {
        // JOBOBJECT_BASIC_PROCESS_ID_LIST with room for several IDs, including
        // terminated processes that can remain associated while handles exist.
        #[repr(C)]
        #[derive(Default)]
        struct ProcessIds {
            assigned: u32,
            listed: u32,
            ids: [usize; 8],
        }
        let mut processes = ProcessIds::default();
        // SAFETY: the buffer has the documented layout and the full size is supplied.
        let result = unsafe {
            QueryInformationJobObject(
                Some(self.0.raw()),
                JobObjectBasicProcessIdList,
                (&mut processes as *mut ProcessIds).cast(),
                size_of::<ProcessIds>() as u32,
                None,
            )
        };
        // A truncated or unreadable list is busy. Check others by process
        // handle, because a signalled process can still appear in the list.
        if result.is_err() || processes.assigned != processes.listed {
            return false;
        }
        processes
            .ids
            .get(..processes.listed as usize)
            .is_some_and(|ids| {
                ids.iter().all(|&pid| {
                    u32::try_from(pid)
                        .is_ok_and(|pid| Some(pid) == standby_pid || process_exited(pid))
                })
            })
    }

    fn set_limits(&self, flags: JOB_OBJECT_LIMIT) -> windows::core::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: the buffer and its size describe the job's limits.
        unsafe {
            SetInformationJobObject(
                self.0.raw(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
    }

    /// A job that kills its processes when its last handle closes.
    pub fn new() -> windows::core::Result<Job> {
        Self::with_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)
    }

    fn with_limits(limits: JOB_OBJECT_LIMIT) -> windows::core::Result<Job> {
        // SAFETY: no security attributes or name are supplied.
        let job = Self(Owned(unsafe { CreateJobObjectW(None, PCWSTR::null())? }));
        job.set_limits(limits)?;
        Ok(job)
    }

    /// Keeps a fixture's detached descendants in the job until they exit.
    #[cfg(feature = "test-hooks")]
    pub fn new_fixture() -> windows::core::Result<Job> {
        Self::with_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)
    }

    /// Waits for all fixture processes using one deadline and the kernel's live count.
    #[cfg(feature = "test-hooks")]
    pub fn wait_for_fixture_exit(
        &self,
        deadline: std::time::Instant,
    ) -> windows::core::Result<bool> {
        use std::time::{Duration, Instant};
        use windows::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
        };
        loop {
            let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: the live job handle and correctly sized output buffer stay valid.
            unsafe {
                QueryInformationJobObject(
                    Some(self.0.raw()),
                    JobObjectBasicAccountingInformation,
                    (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )?;
            }
            if accounting.ActiveProcesses == 0 {
                return Ok(true);
            }
            let delay = deadline.saturating_duration_since(Instant::now());
            if delay.is_zero() {
                return Ok(false);
            }
            std::thread::sleep(delay.min(Duration::from_millis(10)));
        }
    }
}

fn process_exited(pid: u32) -> bool {
    // SAFETY: only asks for permission to wait on the process.
    match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(process) => {
            let process = Owned(process);
            // SAFETY: this handle remains owned through the zero-time wait.
            (unsafe { WaitForSingleObject(process.raw(), 0) }) == WAIT_OBJECT_0
        }
        // A PID from the snapshot may have disappeared before it could be opened.
        Err(error) => error.code() == ERROR_INVALID_PARAMETER.to_hresult(),
    }
}

/// A running capture child.
pub struct Child {
    /// The child's process id.
    pub pid: u32,
    process: Owned,
    stdin: Option<Owned>,
    stdout: Owned,
    event: Owned,
    // Boxed so their addresses stay put while a read is outstanding.
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u8; 4096]>,
    partial: Vec<u8>,
    reading: bool,
    /// The child closed its output.
    pub ended: bool,
    /// The process has exited (its handle was signalled).
    pub exited: bool,
}

// SAFETY: The kernel uses the boxed buffer and OVERLAPPED at stable addresses. Moving
// the sole owner between threads preserves these addresses and the cancellation on drop.
unsafe impl Send for Child {}

static PIPE_COUNTER: AtomicU32 = AtomicU32::new(0);

struct ProcessAttributes {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
}

impl ProcessAttributes {
    fn new() -> windows::core::Result<Self> {
        let mut bytes = 0;
        // SAFETY: the first call obtains the required allocation size, and the second
        // initializes it in storage that stays live until DeleteProcThreadAttributeList.
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, 2, None, &mut bytes);
            let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(list), 2, None, &mut bytes)?;
            Ok(Self {
                list,
                _storage: storage,
            })
        }
    }
}

impl Drop for ProcessAttributes {
    fn drop(&mut self) {
        // SAFETY: the list was initialized in the owned allocation and is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

impl Child {
    /// Start `app shot --standby` in `job`, with its output read by overlapped reads.
    pub fn start(app: &Path, job: &Job) -> Result<Child, String> {
        Self::start_with_isolation(app, job, None)
    }

    pub(crate) fn start_with_isolation(
        app: &Path,
        job: &Job,
        isolation: Option<(&str, &Path)>,
    ) -> Result<Child, String> {
        let mut args = vec![mdcap_proto::args::SHOT, mdcap_proto::args::STANDBY];
        let folder;
        if let Some((instance, library)) = isolation {
            folder = library.join("exports");
            let (library, folder) = library
                .to_str()
                .zip(folder.to_str())
                .ok_or("The standby library or export path is not Unicode")?;
            args.extend([
                "--library",
                library,
                "--folder",
                folder,
                "--recorder-instance",
                instance,
                "--no-clipboard",
            ]);
        }
        let mut child = Self::start_with_args(app, job, &args, PROCESS_CREATION_FLAGS(0))?;
        child.read();
        Ok(child)
    }

    /// Start the recovery process on the launch thread. Its first read is armed on the
    /// resident thread because Windows cancels I/O still pending when the issuer exits.
    pub fn start_recovery(app: &Path, job: &Job, args: &[&str]) -> Result<Child, String> {
        Self::start_with_args(app, job, args, BELOW_NORMAL_PRIORITY_CLASS)
    }

    /// Starts a recovery fixture and arms its overlapped stdout read on the calling thread.
    #[cfg(feature = "test-hooks")]
    pub fn start_recovery_fixture(
        app: &Path,
        job: &Job,
        args: &[&str],
        input_open: bool,
    ) -> Result<Child, String> {
        let mut child = Self::start_recovery(app, job, args)?;
        if !input_open {
            child.close_input();
        }
        child.read();
        Ok(child)
    }

    fn start_with_args(
        app: &Path,
        job: &Job,
        args: &[&str],
        flags: PROCESS_CREATION_FLAGS,
    ) -> Result<Child, String> {
        // SAFETY: every handle made here is owned by an `Owned` or passed to the child and then
        // closed; the strings outlive the calls that read them.
        unsafe {
            Self::start_inner(
                app,
                job,
                args,
                flags,
                #[cfg(test)]
                |_| Ok(()),
            )
        }
        .map_err(|e| e.message().to_string())
    }

    unsafe fn start_inner(
        app: &Path,
        job: &Job,
        args: &[&str],
        flags: PROCESS_CREATION_FLAGS,
        #[cfg(test)] after_create: impl FnOnce(HANDLE) -> windows::core::Result<()>,
    ) -> windows::core::Result<Child> {
        let inherit = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        // Standard input: an anonymous pipe; the resident's end is not inherited.
        let (mut child_in, mut our_in) = (HANDLE::default(), HANDLE::default());
        unsafe { CreatePipe(&mut child_in, &mut our_in, Some(&inherit), 0)? };
        let (child_in, our_in) = (Owned(child_in), Owned(our_in));
        unsafe { SetHandleInformation(our_in.raw(), HANDLE_FLAG_INHERIT.0, Default::default())? };

        // Standard output: a named pipe, overlapped on the resident's end.
        let name = format!(
            r"\\.\pipe\mdcap-{}-{}",
            std::process::id(),
            PIPE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let wname = wide(&name);
        let server = unsafe {
            CreateNamedPipeW(
                PCWSTR(wname.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(
                    PIPE_ACCESS_INBOUND.0
                        | FILE_FLAG_OVERLAPPED.0
                        | FILE_FLAG_FIRST_PIPE_INSTANCE.0,
                ),
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                4096,
                0,
                None,
            )
        };
        if server.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        let our_out = Owned(server);
        let child_out = Owned(unsafe {
            CreateFileW(
                PCWSTR(wname.as_ptr()),
                GENERIC_WRITE.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&inherit),
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )?
        });
        let nul = wide("NUL");
        let child_err = Owned(unsafe {
            CreateFileW(
                PCWSTR(nul.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&inherit),
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )?
        });

        let inherited = [child_in.raw(), child_out.raw(), child_err.raw()];
        let jobs = [job.0.raw()];
        let attributes = ProcessAttributes::new()?;
        // Explicitly allow only this child's pipes, even while another child is starting.
        unsafe {
            UpdateProcThreadAttribute(
                attributes.list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(inherited.as_ptr().cast()),
                size_of_val(&inherited),
                None,
                None,
            )?;
            UpdateProcThreadAttribute(
                attributes.list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                Some(jobs.as_ptr().cast()),
                size_of_val(&jobs),
                None,
                None,
            )?;
        };
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: child_in.raw(),
                hStdOutput: child_out.raw(),
                hStdError: child_err.raw(),
                ..Default::default()
            },
            lpAttributeList: attributes.list,
        };
        let app_text = app.to_string_lossy();
        let args = args
            .iter()
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(" ");
        let mut command = wide(&format!("\"{app_text}\" {args}"));
        let wapp = wide(&app_text);
        // Everything that can fail is made before the process exists, so a failure leaves no child.
        let event = Owned(unsafe { CreateEventW(None, true, false, PCWSTR::null())? });
        let mut info = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR(wapp.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                // The standard streams are redirected. Detach so Windows does not
                // add a hidden console host to the job for an idle standby.
                DETACHED_PROCESS | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | flags,
                None,
                PCWSTR::null(),
                &startup.StartupInfo,
                &mut info,
            )?
        };
        let process = Owned(info.hProcess);
        let thread = Owned(info.hThread);
        // From here on, any failure ends the (still suspended) child before the error returns.
        let started = (|| {
            #[cfg(test)]
            after_create(process.raw())?;
            if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
                return Err(windows::core::Error::from_thread());
            }
            Ok(())
        })();
        if let Err(e) = started {
            let _ = unsafe { TerminateProcess(process.raw(), 1) };
            return Err(e);
        }
        drop(thread);
        // The child's ends now belong to the child.
        drop((child_in, child_out, child_err));
        Ok(Child {
            pid: info.dwProcessId,
            process,
            stdin: Some(our_in),
            stdout: our_out,
            event,
            overlapped: Box::default(),
            buffer: Box::new([0; 4096]),
            partial: Vec::new(),
            reading: false,
            ended: false,
            exited: false,
        })
    }

    /// Start the next overlapped read, unless the output has ended.
    pub(super) fn read(&mut self) {
        if self.ended || self.reading {
            return;
        }
        *self.overlapped = OVERLAPPED {
            hEvent: self.event.raw(),
            ..Default::default()
        };
        // SAFETY: the buffer and the OVERLAPPED are boxed and live until the read completes or
        // is cancelled and waited for in `drop`.
        let result = unsafe {
            ReadFile(
                self.stdout.raw(),
                Some(&mut self.buffer[..]),
                None,
                Some(&mut *self.overlapped),
            )
        };
        match result {
            // Done at once: the event is set and the result is collected in `collect`.
            Ok(()) => self.reading = true,
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => self.reading = true,
            Err(_) => self.ended = true,
        }
    }

    /// The handles the loop should wait on for this child: the read's event while output is
    /// open, and the process while it has not exited.
    pub fn wait_handles(&self) -> Vec<(HANDLE, bool)> {
        let mut out = Vec::new();
        if !self.ended {
            out.push((self.event.raw(), true));
        }
        if !self.exited {
            out.push((self.process.raw(), false));
        }
        out
    }

    /// Collect the read whose event was signalled, start the next one, and return the whole
    /// lines that arrived. When the output has ended, [`Child::ended`] is set; the lines that
    /// came before the end are still returned.
    pub fn collect(&mut self) -> Vec<String> {
        let mut got = 0u32;
        // SAFETY: the OVERLAPPED belongs to the outstanding read on this handle.
        let result =
            unsafe { GetOverlappedResult(self.stdout.raw(), &*self.overlapped, &mut got, false) };
        self.reading = false;
        match result {
            Ok(()) => {
                self.partial.extend_from_slice(&self.buffer[..got as usize]);
                let lines = self.take_lines();
                self.read();
                lines
            }
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                self.reading = true;
                Vec::new()
            }
            // ERROR_BROKEN_PIPE when the child closed its end, or any other failure: either way
            // nothing more will come, and a last line without its newline is still a line.
            Err(_) => {
                self.ended = true;
                split_lines(&mut self.partial, true)
            }
        }
    }

    /// The whole lines in the buffer so far, leaving a partial line for the next read.
    fn take_lines(&mut self) -> Vec<String> {
        split_lines(&mut self.partial, false)
    }

    /// The process has exited: read what is already in the pipe without waiting (a grandchild
    /// may hold the pipe's write end open, so its end may never come), including a last line
    /// with no newline. After this the child is finished with.
    pub fn drain_now(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        for _ in 0..256 {
            if self.ended || !self.reading {
                break;
            }
            // SAFETY: a zero-time wait on our own event.
            if unsafe { WaitForSingleObject(self.event.raw(), 0) } != WAIT_OBJECT_0 {
                break;
            }
            lines.extend(self.collect());
        }
        lines.extend(split_lines(&mut self.partial, true));
        lines
    }

    /// Write one line to the child's standard input.
    pub fn write(&mut self, line: &str) -> Result<(), String> {
        let Some(stdin) = &self.stdin else {
            return Err(String::from("the child's input is closed"));
        };
        let mut written = 0u32;
        // SAFETY: a synchronous write of bytes we own to a handle we own.
        unsafe { WriteFile(stdin.raw(), Some(line.as_bytes()), Some(&mut written), None) }
            .map_err(|e| e.message().to_string())?;
        if written as usize != line.len() {
            return Err(format!("wrote {written} of {} bytes", line.len()));
        }
        Ok(())
    }

    /// Whether the outstanding read has finished (its event is set), checked without waiting.
    pub fn read_ready(&self) -> bool {
        // SAFETY: a zero-time wait on our own event.
        self.reading && unsafe { WaitForSingleObject(self.event.raw(), 0) } == WAIT_OBJECT_0
    }

    /// Whether the process has exited, checked without waiting.
    pub fn has_exited(&self) -> bool {
        // SAFETY: a zero-time wait on our own process handle.
        self.exited || unsafe { WaitForSingleObject(self.process.raw(), 0) } == WAIT_OBJECT_0
    }

    /// The process handle, for measurements.
    pub fn process(&self) -> HANDLE {
        self.process.raw()
    }

    /// Mark the process as exited and read its exit code.
    pub fn exit_code(&mut self) -> u32 {
        self.exited = true;
        let mut code = 0u32;
        // SAFETY: reads the exit code of a process handle we own.
        unsafe {
            let _ = GetExitCodeProcess(self.process.raw(), &mut code);
        }
        code
    }

    /// End the child now.
    pub fn kill(&mut self) {
        // SAFETY: a process handle we own; failure means it has already gone.
        unsafe {
            let _ = TerminateProcess(self.process.raw(), 1);
        }
    }

    /// Close the child's input (so a child blocked reading it sees the end) and wait up to
    /// `ms` milliseconds for it to exit; whether it did.
    pub fn close_and_wait(&mut self, ms: u32) -> bool {
        self.close_input();
        // SAFETY: waits on a process handle we own.
        unsafe { WaitForSingleObject(self.process.raw(), ms) == WAIT_OBJECT_0 }
    }

    pub(super) fn close_input(&mut self) {
        self.stdin = None;
    }
}

/// Take the complete lines out of `buffer`, leaving a trailing partial line, unless `at_end`, when
/// a non-empty rest is a line too. A rest longer than 64 KiB with no newline is thrown away, so a
/// child that writes without line breaks cannot make the resident grow.
pub fn split_lines(buffer: &mut Vec<u8>, at_end: bool) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(at) = buffer.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buffer.drain(..=at).collect();
        lines.push(String::from_utf8_lossy(&line).into_owned());
    }
    if at_end && !buffer.is_empty() {
        lines.push(String::from_utf8_lossy(buffer).into_owned());
        buffer.clear();
    }
    if buffer.len() > 64 * 1024 {
        buffer.clear();
    }
    lines
}

/// Start a long-lived role of `app` with these arguments: outside the job (it must survive the
/// resident quitting or crashing), breaking away from any job the resident itself runs in where
/// that is allowed, and with no inherited handles.
pub fn start_role(app: &Path, args: &[String]) -> Result<u32, String> {
    if args
        .first()
        .is_some_and(|role| role == mdcap_proto::args::UI)
    {
        let mut child =
            Process::start(app, args, Priority::Normal, true).map_err(|error| error.to_string())?;
        super::single::allow_foreground(child.pid);
        child.resume().map_err(|error| error.to_string())?;
        return Ok(child.pid);
    }
    let app_text = app.to_string_lossy();
    let mut line = format!("\"{app_text}\"");
    for a in args {
        line.push(' ');
        line.push_str(&quote(a));
    }
    let wapp = wide(&app_text);
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    for flags in [CREATE_BREAKAWAY_FROM_JOB, PROCESS_CREATION_FLAGS(0)] {
        let mut command = wide(&line);
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: plain creation with no inherited handles; both returned handles are closed.
        let r = unsafe {
            CreateProcessW(
                PCWSTR(wapp.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                None,
                PCWSTR::null(),
                &startup,
                &mut info,
            )
        };
        if r.is_ok() {
            drop((Owned(info.hProcess), Owned(info.hThread)));
            return Ok(info.dwProcessId);
        }
    }
    Err(windows::core::Error::from_thread().message().to_string())
}

/// How [`Process::start`] runs a background role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Below normal: work that must never slow a recording.
    Background,
    /// Normal, whatever the starting process runs at: a window the user is waiting for.
    Normal,
}

/// A process started detached: no console, outside the starter's job where that job allows it
/// (a kill-on-close job would otherwise end it with its starter), and with no inherited handle,
/// so a pipe the starter's own parent reads is never held open by it.
pub struct Process {
    /// The process id.
    pub pid: u32,
    process: Owned,
    thread: Option<Owned>,
}

impl Process {
    /// Starts `app` with `args`. A `suspended` process runs only after [`Process::resume`], so
    /// its id can be handed on (for example the right to come to the front) before it starts.
    pub fn start(
        app: &Path,
        args: &[String],
        priority: Priority,
        suspended: bool,
    ) -> std::io::Result<Process> {
        use windows::Win32::System::Threading::{DETACHED_PROCESS, NORMAL_PRIORITY_CLASS};
        let app_text = app.to_string_lossy();
        let mut line = quote(&app_text);
        for a in args {
            line.push(' ');
            line.push_str(&quote(a));
        }
        let wapp = wide(&app_text);
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut base = DETACHED_PROCESS
            | match priority {
                Priority::Background => BELOW_NORMAL_PRIORITY_CLASS,
                Priority::Normal => NORMAL_PRIORITY_CLASS,
            };
        if suspended {
            base |= CREATE_SUSPENDED;
        }
        let mut error = None;
        for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
            let mut command = wide(&line);
            let mut info = PROCESS_INFORMATION::default();
            // SAFETY: plain creation with no inherited handles; both returned handles are owned
            // by the result and closed once.
            let created = unsafe {
                CreateProcessW(
                    PCWSTR(wapp.as_ptr()),
                    Some(PWSTR(command.as_mut_ptr())),
                    None,
                    None,
                    false,
                    flags,
                    None,
                    PCWSTR::null(),
                    &startup,
                    &mut info,
                )
            };
            match created {
                Ok(()) => {
                    return Ok(Process {
                        pid: info.dwProcessId,
                        process: Owned(info.hProcess),
                        thread: suspended.then_some(Owned(info.hThread)),
                    });
                }
                Err(e) => error = Some(e),
            }
        }
        Err(std::io::Error::other(
            error.map_or_else(String::new, |e| e.message().to_string()),
        ))
    }

    /// Lets a suspended process run.
    pub fn resume(&mut self) -> std::io::Result<()> {
        if let Some(thread) = self.thread.take() {
            // SAFETY: the thread handle is the process's first thread, owned here.
            if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
                let error = std::io::Error::last_os_error();
                self.kill();
                return Err(error);
            }
        }
        Ok(())
    }

    /// Waits up to `limit` for the process to end: `true` when it has ended by then. One wait
    /// on the process handle, with no polling.
    pub fn wait(&self, limit: std::time::Duration) -> std::io::Result<bool> {
        use windows::Win32::Foundation::WAIT_TIMEOUT;
        let milliseconds = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: the process handle is owned by `self` for the whole wait.
        let result = unsafe { WaitForSingleObject(self.process.raw(), milliseconds) };
        if result == WAIT_OBJECT_0 {
            Ok(true)
        } else if result == WAIT_TIMEOUT {
            Ok(false)
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// The exit code, once the process has ended.
    pub fn exit_code(&self) -> std::io::Result<u32> {
        let mut code = 0;
        // SAFETY: the process handle is owned by `self`; `code` is a valid output.
        unsafe { GetExitCodeProcess(self.process.raw(), &mut code) }
            .map_err(std::io::Error::other)?;
        Ok(code)
    }

    /// Ends the process.
    pub fn kill(&self) {
        // SAFETY: the process handle is owned by `self`.
        let _ = unsafe { TerminateProcess(self.process.raw(), 1) };
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // A process never resumed would wait suspended for ever.
        if self.thread.is_some() {
            self.kill();
        }
    }
}

/// One argument quoted for a Windows command line when it needs it.
pub fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return String::from(arg);
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
                continue;
            }
            _ => {}
        }
        if c != '\\' {
            out.push_str(&"\\".repeat(slashes));
            slashes = 0;
            out.push(c);
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.reading {
            let mut got = 0u32;
            // SAFETY: cancels our own outstanding read and waits for it, so the buffer and the
            // OVERLAPPED are no longer used when they are freed.
            unsafe {
                let _ = CancelIoEx(self.stdout.raw(), Some(&*self.overlapped));
                let _ = GetOverlappedResult(self.stdout.raw(), &*self.overlapped, &mut got, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_child_is_in_the_job_at_creation() {
        use windows::{
            Win32::{Foundation::E_FAIL, System::JobObjects::IsProcessInJob},
            core::BOOL,
        };
        let app = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/cmd.exe");
        let job = Job::new().unwrap();
        // SAFETY: the callback uses the newly created process while its handle is owned.
        let child = unsafe {
            Child::start_inner(
                &app,
                &job,
                &["/D", "/Q"],
                BELOW_NORMAL_PRIORITY_CLASS,
                |process| {
                    let mut assigned = BOOL::default();
                    IsProcessInJob(process, Some(job.0.raw()), &mut assigned)?;
                    if !assigned.as_bool() {
                        return Err(windows::core::Error::new(
                            E_FAIL,
                            "child was created outside the job",
                        ));
                    }
                    Ok(())
                },
            )
        }
        .unwrap();
        drop(job);
        // SAFETY: the test still owns the process handle.
        assert_eq!(
            unsafe { WaitForSingleObject(child.process(), 2_000) },
            WAIT_OBJECT_0
        );
    }

    #[test]
    fn recovery_child_does_not_inherit_another_launchs_pipes() {
        use windows::Win32::{Foundation::ERROR_BROKEN_PIPE, System::Pipes::PeekNamedPipe};

        let mut read = HANDLE::default();
        let mut write = HANDLE::default();
        let inherit = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            bInheritHandle: true.into(),
            ..Default::default()
        };
        // SAFETY: the pipe outputs and attributes are live for this call.
        unsafe { CreatePipe(&mut read, &mut write, Some(&inherit), 0) }.unwrap();
        let (read, write) = (Owned(read), Owned(write));
        let app = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/cmd.exe");
        let job = Job::new().unwrap();
        let mut child = Child::start_recovery(&app, &job, &["/D", "/Q"]).unwrap();
        drop(write);
        // SAFETY: a zero-length peek on our pipe observes EOF without waiting.
        let result = unsafe { PeekNamedPipe(read.raw(), None, 0, None, None, None) };
        child.kill();
        assert_eq!(result.unwrap_err().code(), ERROR_BROKEN_PIPE.to_hresult());
    }

    #[test]
    fn recovery_child_starts_at_below_normal_priority() {
        use windows::Win32::System::Threading::GetPriorityClass;
        let app = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        let job = Job::new().unwrap();
        let child = Child::start_recovery(&app, &job, &["/D", "/Q"]).unwrap();
        // SAFETY: the test owns the child and keeps its process handle open.
        assert_eq!(
            unsafe { GetPriorityClass(child.process()) },
            BELOW_NORMAL_PRIORITY_CLASS.0
        );
    }

    #[test]
    fn capture_job_kills_children_but_permits_recorder_breakaway() {
        use windows::Win32::System::JobObjects::QueryInformationJobObject;
        let job = Job::new().unwrap();
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the job is owned and the output buffer has the required size.
        unsafe {
            QueryInformationJobObject(
                Some(job.0.raw()),
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
        }
        .unwrap();
        let flags = limits.BasicLimitInformation.LimitFlags;
        assert!(flags.contains(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE));
        assert!(flags.contains(JOB_OBJECT_LIMIT_BREAKAWAY_OK));
    }

    #[test]
    fn dropping_a_running_process_leaves_it_running() {
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SetEvent,
        };

        let token = format!("mdcap-process-fixture-{}", std::process::id());
        let event = |phase| {
            let name = wide(&format!(r"Local\{token}-{phase}"));
            // SAFETY: the event name is nul-terminated and the handle is owned here.
            Owned(unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())).unwrap() })
        };
        let ready = event("ready");
        let release = event("release");
        let mut args = [
            "--exact",
            "sys::child::tests::process_drop_fixture",
            "--skip",
            "",
        ]
        .map(String::from);
        args[3] = token;
        let process = Process::start(
            &std::env::current_exe().unwrap(),
            &args,
            Priority::Normal,
            false,
        )
        .unwrap();
        // SAFETY: the subprocess is ours and the returned observation handle is owned here.
        let watch = Owned(
            unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    process.pid,
                )
            }
            .unwrap(),
        );
        // SAFETY: the child signals ready immediately before waiting for release.
        assert_eq!(
            unsafe { WaitForSingleObject(ready.raw(), 30_000) },
            WAIT_OBJECT_0
        );
        drop(process);
        // SAFETY: the event stays owned until the child exits.
        unsafe { SetEvent(release.raw()) }.unwrap();
        // SAFETY: the observation handle stays open through the wait and exit code query.
        assert_eq!(
            unsafe { WaitForSingleObject(watch.raw(), 30_000) },
            WAIT_OBJECT_0
        );
        let mut code = 0;
        unsafe { GetExitCodeProcess(watch.raw(), &mut code) }.unwrap();
        assert_eq!(code, 0, "dropping Process terminated the child");
    }

    #[test]
    fn process_drop_fixture() {
        use windows::Win32::System::Threading::{
            EVENT_MODIFY_STATE, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
        };
        let Some(token) = std::env::args().find(|arg| arg.starts_with("mdcap-process-fixture-"))
        else {
            return;
        };
        let ready = wide(&format!(r"Local\{token}-ready"));
        let release = wide(&format!(r"Local\{token}-release"));
        // SAFETY: names are nul-terminated and both opened handles stay live through use.
        unsafe {
            let ready =
                Owned(OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ready.as_ptr())).unwrap());
            let release = Owned(
                OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(release.as_ptr())).unwrap(),
            );
            SetEvent(ready.raw()).unwrap();
            assert_eq!(WaitForSingleObject(release.raw(), 30_000), WAIT_OBJECT_0);
        }
    }

    #[test]
    fn a_failed_resume_terminates_the_suspended_process() {
        let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        let args = ["/D", "/Q", "/C", "exit", "0"].map(String::from);
        let mut process = Process::start(&shell, &args, Priority::Normal, true).unwrap();
        // SAFETY: This event is owned by the test. ResumeThread will reject its handle.
        process.thread = Some(Owned(
            unsafe { CreateEventW(None, true, false, None) }.unwrap(),
        ));
        assert!(process.resume().is_err());
        let terminated = process.wait(std::time::Duration::from_secs(1)).unwrap();
        if !terminated {
            process.kill();
        }
        assert!(terminated, "a failed resume left the child suspended");
    }

    #[test]
    fn a_detached_process_holds_none_of_its_starters_handles() {
        use std::time::Duration;
        // An inheritable pipe, as a caller's output pipe is in its child: the read end sees
        // its end only once no process holds the write end.
        let inherit = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
        // SAFETY: both outputs and the attributes are valid for the call.
        unsafe { CreatePipe(&mut read, &mut write, Some(&inherit), 0) }.unwrap();
        let read = Owned(read);
        let write = Owned(write);
        let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        let args: Vec<String> = ["/D", "/Q", "/C", "ping", "-n", "30", "127.0.0.1"]
            .iter()
            .map(|a| String::from(*a))
            .collect();
        let slow = Process::start(&shell, &args, Priority::Background, false).unwrap();
        drop(write);
        let raw = read.raw().0 as usize;
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut byte = [0u8; 1];
            let mut got = 0u32;
            // SAFETY: the handle stays open until the test ends; the buffer is ours.
            let result =
                unsafe { ReadFile(HANDLE(raw as *mut _), Some(&mut byte), Some(&mut got), None) };
            let _ = done.send((result.is_ok(), got));
        });
        let outcome = ended.recv_timeout(Duration::from_secs(5));
        slow.kill();
        assert!(slow.wait(Duration::from_secs(10)).unwrap());
        // A broken pipe (or an empty read): nobody else held the write end.
        assert_eq!(
            outcome.map(|(_, got)| got),
            Ok(0),
            "the child inherited the pipe"
        );
        drop(read);
    }

    #[test]
    fn a_detached_process_reports_whether_it_ended_in_time() {
        use std::time::Duration;
        let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        let args = |list: &[&str]| list.iter().map(|a| String::from(*a)).collect::<Vec<_>>();
        let quick = Process::start(
            &shell,
            &args(&["/D", "/Q", "/C", "exit", "3"]),
            Priority::Background,
            false,
        )
        .unwrap();
        assert!(quick.wait(Duration::from_secs(10)).unwrap());
        assert_eq!(quick.exit_code().unwrap(), 3);

        // A suspended process does nothing until it is resumed.
        let mut held = Process::start(
            &shell,
            &args(&["/D", "/Q", "/C", "exit", "0"]),
            Priority::Normal,
            true,
        )
        .unwrap();
        assert!(!held.wait(Duration::from_millis(200)).unwrap());
        held.resume().unwrap();
        assert!(held.wait(Duration::from_secs(10)).unwrap());
        assert_eq!(held.exit_code().unwrap(), 0);

        // Thirty pings take half a minute: the process runs until it is ended.
        let slow = Process::start(
            &shell,
            &args(&["/D", "/Q", "/C", "ping", "-n", "30", "127.0.0.1"]),
            Priority::Background,
            false,
        )
        .unwrap();
        assert!(!slow.wait(Duration::from_millis(100)).unwrap());
        slow.kill();
        assert!(slow.wait(Duration::from_secs(10)).unwrap());
    }

    #[test]
    fn split_lines_keeps_a_partial_line_until_the_end_and_then_returns_it() {
        let mut b = b"v1\tready\nv1\tdone\tx\tcop".to_vec();
        assert_eq!(split_lines(&mut b, false), vec!["v1\tready\n"]);
        assert_eq!(b, b"v1\tdone\tx\tcop");
        b.extend_from_slice(b"ied");
        assert_eq!(split_lines(&mut b, true), vec!["v1\tdone\tx\tcopied"]);
        assert!(b.is_empty());
        assert!(split_lines(&mut b, true).is_empty());
        let mut big = vec![b'a'; 70 * 1024];
        assert!(split_lines(&mut big, false).is_empty());
        assert!(big.is_empty());
    }

    #[test]
    fn arguments_are_quoted_only_when_needed() {
        assert_eq!(quote("abc"), "abc");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote("c:\\x y\\"), "\"c:\\x y\\\\\"");
    }
}
