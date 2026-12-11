//! The recorder's system edge (plan step R14a): the per-user singleton object and the control
//! pipe that speaks `mdcap-proto::recording`.
//!
//! The singleton is a named mutex in the session's `Local\` namespace; it says only "a recorder
//! is alive" and lets the tray find it. It is not the recovery lease: recovery honours the lock
//! on the recording's marker file (`mdcap-library::recording`).
//!
//! Every pipe instance carries an explicit security descriptor: full access for the current
//! user's SID and SYSTEM only, protected from inheritance, with a medium mandatory label (no
//! write up). Remote clients are rejected, and each accepted client's process token must carry
//! the current user's SID or the connection is dropped. The client side connects with
//! identification-level impersonation only and checks the serving process's token SID the same
//! way before it sends anything.
//!
//! Pipe handles are overlapped so one thread can wait in a read while another writes.

#![cfg(windows)]

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, FILETIME, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HLOCAL,
    LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::JobObjects::{
    IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CreateEventW, CreateMutexW, CreateProcessW,
    GetCurrentProcess, GetProcessTimes, INFINITE, MUTEX_MODIFY_STATE, OpenMutexW, OpenProcess,
    OpenProcessToken, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    STARTUPINFOW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn os_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0 & 0xFFFF)
}

struct Handle(HANDLE);

/// A recorder launched without inherited handles, normally outside the picker's job.
pub struct RecorderProcess {
    handle: Handle,
    fallback: bool,
}

impl RecorderProcess {
    pub fn has_exited(&self) -> bool {
        // SAFETY: the owned process handle remains open during the wait.
        unsafe { WaitForSingleObject(self.handle.0, 0) == WAIT_OBJECT_0 }
    }
    pub fn used_breakaway_fallback(&self) -> bool {
        self.fallback
    }
}

fn quote_arg(arg: &OsStr) -> Vec<u16> {
    let mut out = vec![b'"' as u16];
    let mut slashes = 0;
    for c in arg.encode_wide() {
        if c == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        if c == b'"' as u16 {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
        slashes = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    out.push(b'"' as u16);
    out
}

/// Whose the recorder being started is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecorderOwner {
    /// A user's recording. It must outlive the picker and the tray, so it is never started
    /// inside a job that would end it with them.
    User,
    /// A self-test's recorder. It belongs to the test harness and is meant to end with it,
    /// so it may stay in the harness's job when that job forbids breaking away.
    Test,
}

fn may_retry_without_breakaway(kill_on_close: bool, denied: bool, owner: RecorderOwner) -> bool {
    denied && (!kill_on_close || owner == RecorderOwner::Test)
}

/// Start a process without inherited handles, breaking away unless a job forbids it.
///
/// When breaking away is denied, a user's recorder is started inside the job only if that
/// job does not kill its processes on close: a recording must not die with whoever started
/// the picker. A test's recorder may stay in any job (a test harness runs its commands in a
/// kill-on-close job without breakaway, and wants the recorder gone with the test).
pub fn start_recorder_process(
    executable: &Path,
    args: &[OsString],
    owner: RecorderOwner,
) -> io::Result<RecorderProcess> {
    let app: Vec<u16> = executable
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut command = quote_arg(executable.as_os_str());
    for arg in args {
        command.push(b' ' as u16);
        command.extend(quote_arg(arg));
    }
    command.push(0);
    let mut in_job = windows::core::BOOL::default();
    // SAFETY: the pseudo process handle is valid and the output points to a BOOL.
    unsafe { IsProcessInJob(GetCurrentProcess(), None, &mut in_job) }.map_err(os_error)?;
    let flags = if in_job.as_bool() {
        CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB
    } else {
        CREATE_NO_WINDOW
    };
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let cwd: Vec<u16> = executable
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "executable has no directory"))?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: strings and startup structures remain live; no handles are inherited.
    let created = unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            PCWSTR(cwd.as_ptr()),
            &startup,
            &mut info,
        )
    };
    let mut fallback = false;
    if let Err(error) = created {
        let error = os_error(error);
        if !in_job.as_bool() || error.kind() != io::ErrorKind::PermissionDenied {
            return Err(error);
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: null asks for this process's job; limits is a valid output buffer.
        unsafe {
            QueryInformationJobObject(
                None,
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
        }
        .map_err(os_error)?;
        if !may_retry_without_breakaway(
            limits
                .BasicLimitInformation
                .LimitFlags
                .contains(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE),
            error.kind() == io::ErrorKind::PermissionDenied,
            owner,
        ) {
            return Err(error);
        }
        command = quote_arg(executable.as_os_str());
        for arg in args {
            command.push(b' ' as u16);
            command.extend(quote_arg(arg));
        }
        command.push(0);
        // SAFETY: as above; retry only outside a kill-on-close job, with no handle inheritance.
        unsafe {
            CreateProcessW(
                PCWSTR(app.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                PCWSTR(cwd.as_ptr()),
                &startup,
                &mut info,
            )
        }
        .map_err(os_error)?;
        fallback = true;
    }
    drop(Handle(info.hThread));
    Ok(RecorderProcess {
        handle: Handle(info.hProcess),
        fallback,
    })
}

// SAFETY: a kernel handle may be used from any thread; overlapped I/O on it is thread-safe.
unsafe impl Send for Handle {}
// SAFETY: as above; every operation takes its own OVERLAPPED and event.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The SID string in a token.
fn token_sid(token: HANDLE) -> io::Result<String> {
    let mut len = 0u32;
    // SAFETY: a size query; the expected failure is ignored and `len` checked below.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 storage keeps TOKEN_USER's pointer aligned.
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer holds `len` bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            len,
            &mut len,
        )
    }
    .map_err(os_error)?;
    // SAFETY: GetTokenInformation filled a TOKEN_USER at the buffer's start.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut text = PWSTR::null();
    // SAFETY: the SID points into `buffer`, alive here; the string is freed below.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) }.map_err(os_error)?;
    // SAFETY: a NUL-terminated string from the call above.
    let sid = unsafe { text.to_string() }.map_err(|_| io::Error::from(io::ErrorKind::InvalidData));
    // SAFETY: allocated by ConvertSidToStringSidW with LocalAlloc.
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    sid
}

fn open_process(pid: u32) -> io::Result<Handle> {
    // SAFETY: opens a handle owned by the returned wrapper.
    let handle =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(os_error)?;
    Ok(Handle(handle))
}

fn process_handle_sid(process: HANDLE) -> io::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: one out-parameter, closed by the wrapper.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(os_error)?;
    let token = Handle(token);
    token_sid(token.0)
}

/// The SID string of the user running this process.
pub fn current_user_sid() -> io::Result<String> {
    // SAFETY: the pseudo handle needs no closing.
    process_handle_sid(unsafe { GetCurrentProcess() })
}

/// The SID string of the user running process `pid`.
pub fn process_user_sid(pid: u32) -> io::Result<String> {
    let process = open_process(pid)?;
    process_handle_sid(process.0)
}

/// The Windows session this process runs in.
pub fn current_session_id() -> io::Result<u32> {
    let mut session = 0u32;
    // SAFETY: one out-parameter.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.map_err(os_error)?;
    Ok(session)
}

/// The recorder's mutex and pipe names for this user, session and instance.
pub fn recorder_names(instance: Option<&str>) -> io::Result<(String, String)> {
    let sid = current_user_sid()?;
    let session = current_session_id()?;
    Ok(mdcap_proto::recording::recorder_names(
        &sid, session, instance,
    ))
}

/// Per-user, per-session recorder start event, including the optional isolated instance.
pub fn recorder_signal_name(instance: Option<&str>) -> io::Result<String> {
    let (mutex, _) = recorder_names(instance)?;
    Ok(format!(
        "{}-{}",
        mutex.replacen("mdcap-recorder-", "mdcap-recorder-up-", 1),
        current_session_id()?
    ))
}

/// Verify the owner of an existing named event before trusting it.
fn verify_event_owner(handle: HANDLE, expected_user: &str) -> io::Result<()> {
    let mut owner = PSID::default();
    let mut raw = PSECURITY_DESCRIPTOR::default();
    // SAFETY: open event handle and valid out-parameters; returned descriptor owns the SID.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut raw),
        )
    };
    status.ok().map_err(os_error)?;
    let _descriptor = Descriptor(raw);
    let mut text = PWSTR::null();
    // SAFETY: the SID belongs to the live descriptor.
    unsafe { ConvertSidToStringSidW(owner, &mut text) }.map_err(os_error)?;
    // SAFETY: a NUL-terminated LocalAlloc string, freed after copying.
    let actual =
        unsafe { text.to_string() }.map_err(|_| io::Error::from(io::ErrorKind::InvalidData));
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    if actual? != expected_user {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

/// Auto-reset event shared across threads or processes.
#[derive(Clone)]
pub struct Signal(Arc<Handle>);

impl Signal {
    /// Create a private command event.
    pub fn new() -> io::Result<Self> {
        // SAFETY: creates a fresh auto-reset event owned by the returned wrapper.
        Ok(Self(Arc::new(Handle(
            unsafe { CreateEventW(None, false, false, None) }.map_err(os_error)?,
        ))))
    }
    /// Create/open a user-only named event using the same DACL and label as the control pipe.
    pub fn named(name: &str) -> io::Result<Self> {
        let user = current_user_sid()?;
        let sddl = wide(&format!(
            "O:{user}D:P(A;;GA;;;{user})(A;;GA;;;SY)S:(ML;;NW;;;ME)"
        ));
        let mut raw = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid SDDL, descriptor released by wrapper.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut raw,
                None,
            )
        }
        .map_err(os_error)?;
        let descriptor = Descriptor(raw);
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: false.into(),
        };
        let name = wide(name);
        // SAFETY: attributes and name remain live during creation.
        let event = unsafe { CreateEventW(Some(&attrs), false, false, PCWSTR(name.as_ptr())) }
            .map_err(os_error)?;
        // SAFETY: read immediately after CreateEventW, before any other Windows call.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let event = Handle(event);
        if existed {
            verify_event_owner(event.0, &user)?;
        }
        Ok(Self(Arc::new(event)))
    }
    pub fn set(&self) -> io::Result<()> {
        // SAFETY: event handle remains open through the call.
        unsafe { SetEvent(self.0.0) }.map_err(os_error)
    }
    pub fn take(&self) -> bool {
        // SAFETY: zero-time wait on an open auto-reset event.
        unsafe { WaitForSingleObject(self.0.0, 0) == WAIT_OBJECT_0 }
    }
    /// Wait once for this event, with a bounded deadline.
    pub fn wait_timeout(&self, ms: u32) -> io::Result<bool> {
        let result = unsafe { WaitForSingleObject(self.0.0, ms) };
        if result == WAIT_OBJECT_0 {
            Ok(true)
        } else if result == WAIT_TIMEOUT {
            Ok(false)
        } else {
            Err(io::Error::last_os_error())
        }
    }
    /// Wait for this signal or for the indicated process to exit.
    pub fn wait_timeout_or_process_exit(&self, pid: u32, ms: u32) -> io::Result<Option<bool>> {
        let process = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(handle) => Handle(handle),
            Err(_) => return Ok(None),
        };
        let handles = [self.0.0, process.0];
        let result = unsafe { WaitForMultipleObjects(&handles, false, ms) };
        if result == WAIT_TIMEOUT {
            Ok(Some(false))
        } else if result == WAIT_OBJECT_0 {
            Ok(Some(true))
        } else if result.0 == WAIT_OBJECT_0.0 + 1 {
            Ok(None)
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Sleep until the first or second signal arrives; no polling or timeout.
pub fn wait_signals(first: &Signal, second: &Signal) -> io::Result<usize> {
    wait_signals_timeout(first, second, INFINITE)?.ok_or_else(|| io::ErrorKind::TimedOut.into())
}

/// Wait for a signal during an explicitly bounded retry backoff.
pub fn wait_signals_timeout(first: &Signal, second: &Signal, ms: u32) -> io::Result<Option<usize>> {
    let handles = [first.0.0, second.0.0];
    // SAFETY: both event handles remain open for the whole wait.
    let result = unsafe { WaitForMultipleObjects(&handles, false, ms) };
    if result == WAIT_TIMEOUT {
        return Ok(None);
    }
    match result.0.checked_sub(WAIT_OBJECT_0.0) {
        Some(index @ 0..=1) => Ok(Some(index as usize)),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The held singleton. Dropping it (or exiting) frees the name.
pub struct RecorderSingleton(#[allow(dead_code)] Handle);

/// Whether a recorder singleton currently exists, without creating one.
pub fn recorder_exists(mutex_name: &str) -> io::Result<bool> {
    let name = wide(mutex_name);
    // SAFETY: the string is terminated and the returned handle is owned locally.
    match unsafe { OpenMutexW(MUTEX_MODIFY_STATE, false, PCWSTR(name.as_ptr())) } {
        Ok(handle) => {
            drop(Handle(handle));
            Ok(true)
        }
        Err(error) => {
            let error = os_error(error);
            match error.kind() {
                io::ErrorKind::NotFound => Ok(false),
                io::ErrorKind::PermissionDenied => Ok(true),
                _ => Err(error),
            }
        }
    }
}

/// Take the recorder's named object. `Ok(None)` when another recorder holds it.
pub fn claim_recorder(mutex_name: &str) -> io::Result<Option<RecorderSingleton>> {
    let name = wide(mutex_name);
    // SAFETY: creates or opens a named mutex; the name outlives the call.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.map_err(os_error)?;
    // SAFETY: reads this thread's last error, set by CreateMutexW.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let handle = Handle(handle);
    Ok((!existed).then_some(RecorderSingleton(handle)))
}

fn creation_time(process: HANDLE) -> io::Result<u64> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: four out-parameters.
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
        .map_err(os_error)?;
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// The recorder's identity, published for as long as the recorder lives.
///
/// A named, read-only shared memory block beside the singleton (`<mutex name>-identity`)
/// holding the recorder's process id and creation time. It lets the tray learn which process
/// the recorder is when the recorder's pipe does not accept, without searching processes by
/// name. The block is a kernel object: it disappears with the recorder, so it can never be
/// stale. A reader must still verify the process (id, creation time, executable) before
/// acting on it.
pub struct RecorderIdentity(#[allow(dead_code)] Handle);

fn identity_name(mutex_name: &str) -> Vec<u16> {
    wide(&format!("{mutex_name}-identity"))
}

/// Publish this process as the recorder of `mutex_name`. Keep the value for the whole run.
pub fn publish_recorder_identity(mutex_name: &str) -> io::Result<RecorderIdentity> {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
    };
    let (pid, created) = process_identity()?;
    let name = identity_name(mutex_name);
    // Owned by this user, who alone (with the system) may open it, and only to read: no
    // other account can read or replace what the tray will take as the recorder's identity.
    let user = current_user_sid()?;
    let sddl = wide(&format!(
        "O:{user}D:P(A;;GR;;;{user})(A;;GA;;;SY)S:(ML;;NW;;;ME)"
    ));
    let mut raw = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid SDDL; the descriptor is released by the wrapper.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut raw,
            None,
        )
    }
    .map_err(os_error)?;
    let descriptor = Descriptor(raw);
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0.0,
        bInheritHandle: false.into(),
    };
    // SAFETY: a pagefile-backed mapping of 16 bytes; attributes and name outlive the call.
    // The creating handle keeps full access whatever the descriptor grants later openers.
    let mapping = Handle(
        unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&attrs),
                PAGE_READWRITE,
                0,
                16,
                PCWSTR(name.as_ptr()),
            )
        }
        .map_err(os_error)?,
    );
    // SAFETY: reads this thread's last error, set by CreateFileMappingW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "another process publishes the recorder identity",
        ));
    }
    // SAFETY: maps the 16 bytes just created; the view is unmapped before returning.
    let view = unsafe { MapViewOfFile(mapping.0, FILE_MAP_WRITE, 0, 0, 16) };
    if view.Value.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&pid.to_le_bytes());
    bytes[8..].copy_from_slice(&created.to_le_bytes());
    // SAFETY: the view is 16 writable bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), view.Value.cast::<u8>(), 16);
        let _ = UnmapViewOfFile(view);
    }
    Ok(RecorderIdentity(mapping))
}

/// The identity the recorder of `mutex_name` published; `None` when no recorder publishes
/// one. This is a claim, not a proof: verify the process before acting on it.
pub fn published_recorder_identity(mutex_name: &str) -> io::Result<Option<(u32, u64)>> {
    use windows::Win32::System::Memory::{
        FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
    };
    let name = identity_name(mutex_name);
    // SAFETY: opens an existing named mapping read-only; the handle is owned locally.
    let mapping = match unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) } {
        Ok(handle) => Handle(handle),
        Err(error) => {
            let error = os_error(error);
            return match error.kind() {
                io::ErrorKind::NotFound => Ok(None),
                _ => Err(error),
            };
        }
    };
    // SAFETY: maps 16 readable bytes of the mapping; unmapped before returning.
    let view = unsafe { MapViewOfFile(mapping.0, FILE_MAP_READ, 0, 0, 16) };
    if view.Value.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = [0u8; 16];
    // SAFETY: the view is at least 16 readable bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(view.Value.cast::<u8>(), bytes.as_mut_ptr(), 16);
        let _ = UnmapViewOfFile(view);
    }
    let pid = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    let created = u64::from_le_bytes(bytes[8..].try_into().unwrap());
    Ok((pid != 0).then_some((pid, created)))
}

/// This process's identity: its id and creation time (100 ns since 1601).
pub fn process_identity() -> io::Result<(u32, u64)> {
    // SAFETY: the pseudo handle needs no closing.
    Ok((
        std::process::id(),
        creation_time(unsafe { GetCurrentProcess() })?,
    ))
}

/// Another process's identity, as [`process_identity`] gives it there.
pub fn process_identity_of(pid: u32) -> io::Result<(u32, u64)> {
    let process = open_process(pid)?;
    Ok((pid, creation_time(process.0)?))
}

/// Whether the process may still be alive. Unavailable process information leaves the
/// decision to the caller's timeout.
pub fn process_identity_is_alive((pid, created): (u32, u64)) -> bool {
    // SAFETY: the handle is owned by the wrapper and has access for the zero-time wait.
    let process = match unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    } {
        Ok(handle) => Handle(handle),
        Err(error) => return error.code() != ERROR_INVALID_PARAMETER.to_hresult(),
    };
    if creation_time(process.0).is_ok_and(|actual| actual != created) {
        return false;
    }
    // SAFETY: a process handle becomes signaled on exit, including when a handle keeps it open.
    unsafe { WaitForSingleObject(process.0, 0) != WAIT_OBJECT_0 }
}

/// One end of a connected control pipe, server or client.
#[derive(Clone)]
pub struct PipeConn(Arc<Connection>);

struct Connection {
    handle: Handle,
    // Serialize submission with shutdown; overlapped operations wait outside the lock.
    closed: Mutex<bool>,
}

impl PipeConn {
    fn new(handle: Handle) -> Self {
        Self(Arc::new(Connection {
            handle,
            closed: Mutex::new(false),
        }))
    }

    fn io(
        &self,
        read: Option<&mut [u8]>,
        write: Option<&[u8]>,
        timeout_ms: u32,
        signal: Option<&Signal>,
    ) -> io::Result<usize> {
        // SAFETY: a fresh manual-reset event owned by this call.
        let event = Handle(unsafe { CreateEventW(None, true, false, None) }.map_err(os_error)?);
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        let handle = self.0.handle.0;
        let started = {
            let closed = self.0.closed.lock().unwrap_or_else(|e| e.into_inner());
            if *closed {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            // SAFETY: the buffer and OVERLAPPED outlive the operation, waited for below.
            unsafe {
                match (read, write) {
                    (Some(buffer), _) => {
                        ReadFile(handle, Some(buffer), None, Some(&mut overlapped))
                    }
                    (None, Some(buffer)) => {
                        WriteFile(handle, Some(buffer), None, Some(&mut overlapped))
                    }
                    (None, None) => return Ok(0),
                }
            }
        };
        if let Err(error) = started
            && error.code() != ERROR_IO_PENDING.to_hresult()
        {
            return Err(os_error(error));
        }
        let mut done = 0u32;
        // SAFETY: the event and OVERLAPPED remain alive until the operation settles.
        let wait = if let Some(signal) = signal {
            // SAFETY: both event handles outlive the wait.
            unsafe { WaitForMultipleObjects(&[event.0, signal.0.0], false, timeout_ms) }
        } else {
            // SAFETY: the operation event remains open during the wait.
            unsafe { WaitForSingleObject(event.0, timeout_ms) }
        };
        if wait != WAIT_OBJECT_0 {
            // SAFETY: cancel and settle before the buffer and OVERLAPPED are dropped.
            let completed = unsafe {
                let _ = CancelIoEx(handle, Some(&overlapped));
                GetOverlappedResult(handle, &overlapped, &mut done, true).is_ok()
            };
            // Completion can win the race with cancellation. Preserve its bytes.
            if completed {
                return Ok(done as usize);
            }
            return Err(if signal.is_some() && wait.0 == WAIT_OBJECT_0.0 + 1 {
                io::ErrorKind::Interrupted.into()
            } else if wait == WAIT_TIMEOUT {
                io::ErrorKind::TimedOut.into()
            } else {
                io::Error::last_os_error()
            });
        }
        // SAFETY: the event signaled completion for this operation.
        unsafe { GetOverlappedResult(handle, &overlapped, &mut done, false) }.map_err(os_error)?;
        Ok(done as usize)
    }

    /// Read some bytes; `Ok(0)` or an error when the other end has gone.
    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.io(Some(buffer), None, INFINITE, None)
    }

    /// Block on a pipe read or a command event; cancellation settles before returning.
    pub fn read_or_signal(&self, buffer: &mut [u8], signal: &Signal) -> io::Result<usize> {
        self.io(Some(buffer), None, INFINITE, Some(signal))
    }

    /// Block on a pipe read, a command event, or a deadline.
    pub fn read_or_signal_timeout(
        &self,
        buffer: &mut [u8],
        signal: &Signal,
        timeout_ms: u32,
    ) -> io::Result<usize> {
        self.io(Some(buffer), None, timeout_ms, Some(signal))
    }

    /// Read with a bounded wait, cancelling and settling on timeout.
    pub fn read_timeout(&self, buffer: &mut [u8], timeout_ms: u32) -> io::Result<usize> {
        self.io(Some(buffer), None, timeout_ms, None)
    }
    /// Write with a bounded wait per operation.
    pub fn write_all_timeout(&self, mut bytes: &[u8], timeout_ms: u32) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = self.io(None, Some(bytes), timeout_ms, None)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }

    /// Write all of `bytes`.
    pub fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = self.io(None, Some(bytes), INFINITE, None)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }

    /// Prevent new I/O and cancel pending reads and writes. The last clone closes the handle.
    pub fn shutdown(&self) {
        let mut closed = self.0.closed.lock().unwrap_or_else(|e| e.into_inner());
        *closed = true;
        // SAFETY: cancels I/O on an open handle; failure means nothing was pending.
        unsafe {
            let _ = CancelIoEx(self.0.handle.0, None);
        }
    }

    /// For a client end: the process id of the recorder serving the pipe.
    pub fn server_process_id(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: one out-parameter.
        unsafe { GetNamedPipeServerProcessId(self.0.handle.0, &mut pid) }.map_err(os_error)?;
        Ok(pid)
    }

    /// For a server end: the process id of the connected client.
    pub fn client_process_id(&self) -> io::Result<u32> {
        client_process_id(&self.0.handle)
    }
}

fn client_process_id(handle: &Handle) -> io::Result<u32> {
    let mut pid = 0u32;
    // SAFETY: one out-parameter.
    unsafe { GetNamedPipeClientProcessId(handle.0, &mut pid) }.map_err(os_error)?;
    Ok(pid)
}

/// An SDDL-built security descriptor, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

// SAFETY: an immutable allocation only read by CreateNamedPipeW.
unsafe impl Send for Descriptor {}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated with LocalAlloc by the SDDL conversion, freed once.
        unsafe {
            LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// The server side: creates instances and waits for clients.
pub struct PipeServer {
    name: Vec<u16>,
    user: String,
    descriptor: Descriptor,
    listener: Handle,
    stop: PipeStop,
}

/// Signals the server to interrupt its current accept and stop accepting.
#[derive(Clone)]
pub struct PipeStop(Arc<Handle>);

impl PipeStop {
    pub fn stop(&self) -> io::Result<()> {
        // SAFETY: the shared manual-reset event stays open across the call.
        unsafe { SetEvent(self.0.0) }.map_err(os_error)
    }
}

impl PipeServer {
    /// Create the first instance. Fails if another process already serves `pipe_name`.
    pub fn bind(pipe_name: &str) -> io::Result<Self> {
        let user = current_user_sid()?;
        // Protected DACL: the user and SYSTEM only; medium label, no write up.
        let sddl = wide(&format!("D:P(A;;GA;;;{user})(A;;GA;;;SY)S:(ML;;NW;;;ME)"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the string outlives the call; the result is freed by `Descriptor`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(os_error)?;
        let name = wide(pipe_name);
        let descriptor = Descriptor(descriptor);
        let listener = Self::instance(&name, &descriptor, true)?;
        // SAFETY: a manual-reset event shared by the thread accepting and the control loop.
        let stop = Handle(unsafe { CreateEventW(None, true, false, None) }.map_err(os_error)?);
        Ok(Self {
            name,
            user,
            descriptor,
            listener,
            stop: PipeStop(Arc::new(stop)),
        })
    }

    pub fn stop_handle(&self) -> PipeStop {
        self.stop.clone()
    }

    fn instance(name: &[u16], descriptor: &Descriptor, first: bool) -> io::Result<Handle> {
        let mut mode = PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE.0;
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: false.into(),
        };
        // SAFETY: the name and descriptor outlive the call.
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(mode),
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                16 * 1024,
                16 * 1024,
                0,
                Some(&attributes),
            )
        };
        if handle.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(Handle(handle))
    }

    /// Wait for the next client. Keep the pipe name bound across failures and accepted clients.
    pub fn accept(&mut self) -> io::Result<PipeConn> {
        if let Err(error) = connect_instance(&self.listener, &self.stop.0) {
            if error.kind() == io::ErrorKind::Interrupted {
                return Err(error);
            }
            if let Ok(next) = Self::instance(&self.name, &self.descriptor, false) {
                self.listener = next;
            } else {
                disconnect_instance(&self.listener);
            }
            return Err(error);
        }
        let allowed = client_process_id(&self.listener).and_then(process_user_sid);
        match allowed {
            Ok(sid) if sid == self.user => {}
            result => {
                disconnect_instance(&self.listener);
                return Err(result
                    .err()
                    .unwrap_or_else(|| io::ErrorKind::PermissionDenied.into()));
            }
        }
        let next = match Self::instance(&self.name, &self.descriptor, false) {
            Ok(next) => next,
            Err(error) => {
                disconnect_instance(&self.listener);
                return Err(error);
            }
        };
        Ok(PipeConn::new(std::mem::replace(&mut self.listener, next)))
    }
}

fn disconnect_instance(handle: &Handle) {
    // SAFETY: disconnects this open server instance. If already disconnected it can be reused.
    unsafe {
        let _ = DisconnectNamedPipe(handle.0);
    }
}

fn connect_instance(handle: &Handle, stop: &Handle) -> io::Result<()> {
    // SAFETY: the zero-time wait reads an open event.
    if unsafe { WaitForSingleObject(stop.0, 0) } == WAIT_OBJECT_0 {
        return Err(io::ErrorKind::Interrupted.into());
    }
    // SAFETY: a fresh manual-reset event owned by this call.
    let event = Handle(unsafe { CreateEventW(None, true, false, None) }.map_err(os_error)?);
    let mut overlapped = OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    // SAFETY: the OVERLAPPED outlives the wait below.
    match unsafe { ConnectNamedPipe(handle.0, Some(&mut overlapped)) } {
        Ok(()) => Ok(()),
        Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(()),
        Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
            let events = [stop.0, event.0];
            // SAFETY: both event handles are open throughout the wait.
            let signaled = unsafe { WaitForMultipleObjects(&events, false, INFINITE) };
            let mut done = 0u32;
            if signaled.0 != WAIT_OBJECT_0.0 + 1 {
                let error = if signaled == WAIT_OBJECT_0 {
                    io::ErrorKind::Interrupted.into()
                } else {
                    io::Error::last_os_error()
                };
                // SAFETY: cancel this connect and settle it before dropping its OVERLAPPED.
                unsafe {
                    let _ = CancelIoEx(handle.0, Some(&overlapped));
                    let _ = GetOverlappedResult(handle.0, &overlapped, &mut done, true);
                }
                return Err(error);
            }
            // SAFETY: waits for the connect started above.
            unsafe { GetOverlappedResult(handle.0, &overlapped, &mut done, true) }.map_err(os_error)
        }
        Err(error) => Err(os_error(error)),
    }
}

/// Connect to a running recorder's pipe, waiting up to `ms` while all instances are busy.
/// Fails with `PermissionDenied` when the serving process does not run as the current user.
pub fn connect_recorder(pipe_name: &str, ms: u32) -> io::Result<PipeConn> {
    let name = wide(pipe_name);
    let user = current_user_sid()?;
    let handle = connect_with_timeout(
        ms,
        || {
            // SAFETY: the name outlives the call.
            unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            }
            .map_err(os_error)
        },
        |remaining| {
            // SAFETY: the name outlives the call.
            if unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), remaining) }.as_bool() {
                Ok(())
            } else {
                Err(io::ErrorKind::TimedOut.into())
            }
        },
        Instant::now,
    )?;
    let conn = PipeConn::new(Handle(handle));
    if process_user_sid(conn.server_process_id()?)? != user {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(conn)
}

fn connect_with_timeout<T>(
    ms: u32,
    mut open: impl FnMut() -> io::Result<T>,
    mut wait: impl FnMut(u32) -> io::Result<()>,
    now: impl Fn() -> Instant,
) -> io::Result<T> {
    let deadline = now() + Duration::from_millis(u64::from(ms));
    loop {
        match open() {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {}
            result => return result,
        }
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // Round up to avoid the special Windows wait values for zero and infinity.
        let wait_ms = remaining.as_nanos().div_ceil(1_000_000);
        wait(wait_ms.min(u128::from(u32::MAX - 1)) as u32)?;
        if now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::{sync::mpsc, thread};

    #[test]
    fn pipe_name_rebinds_with_old_client_handle_open() {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let (_, name) = recorder_names(Some(&format!(
            "old-client-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
        .unwrap();
        let mut server = PipeServer::bind(&name).unwrap();
        let client = connect_recorder(&name, 0).unwrap();
        let server_conn = server.accept().unwrap();
        server_conn.shutdown();
        drop(server_conn);
        drop(server);
        let new_server = PipeServer::bind(&name);
        drop(client);
        assert!(
            new_server.is_ok(),
            "old client handle prevented pipe rebind"
        );
    }

    #[test]
    fn fallback_only_for_denied_breakaway_outside_kill_on_close_job() {
        assert!(may_retry_without_breakaway(
            false,
            true,
            RecorderOwner::User
        ));
        assert!(!may_retry_without_breakaway(
            true,
            true,
            RecorderOwner::User
        ));
        assert!(!may_retry_without_breakaway(
            false,
            false,
            RecorderOwner::User
        ));
    }

    #[test]
    fn recorder_breaks_out_of_picker_job_without_inheriting_handles() {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let prefix = std::env::temp_dir().join(format!("mdcap-launch-test-{}", std::process::id()));
        let gate = prefix.with_extension("gate");
        let result = prefix.with_extension("result");
        let job_name = format!("Local\\mdcap-launch-test-{}", std::process::id());
        let job_wide = wide(&job_name);
        // SAFETY: returned job handle is owned, and the structure and size are valid.
        let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR(job_wide.as_ptr())) }.unwrap());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "tests::launcher_probe_parent"])
            .env("MDCAP_LAUNCH_PREFIX", &prefix)
            .env("MDCAP_LAUNCH_JOB", &job_name)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // SAFETY: the child process handle stays owned by std until after this assignment.
        unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) }.unwrap();
        std::fs::write(&gate, b"go").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "launcher probe timed out");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "launcher probe failed");
        assert_eq!(std::fs::read_to_string(&result).unwrap(), "outside");
        std::fs::remove_file(gate).unwrap();
        std::fs::remove_file(result).unwrap();
    }

    #[test]
    fn recorder_survives_closing_the_kill_on_close_picker_job() {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            SetInformationJobObject,
        };
        let prefix = std::env::temp_dir().join(format!("mdcap-survival-{}", std::process::id()));
        let gate = prefix.with_extension("gate");
        let ready = prefix.with_extension("ready");
        let release = prefix.with_extension("release");
        let result = prefix.with_extension("result");
        for path in [&gate, &ready, &release, &result] {
            let _ = std::fs::remove_file(path);
        }
        let name = wide(&format!("Local\\mdcap-survival-{}", std::process::id()));
        let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR(name.as_ptr())) }.unwrap());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .unwrap();
        let mut picker = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "tests::survival_probe_picker"])
            .env("MDCAP_LAUNCH_PREFIX", &prefix)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        unsafe { AssignProcessToJobObject(job.0, HANDLE(picker.as_raw_handle())) }.unwrap();
        std::fs::write(&gate, b"go").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let started = ready.exists();
        drop(job);
        let _ = picker.wait();
        std::fs::write(&release, b"go").unwrap();
        while !result.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let survived = result.exists();
        for path in [&gate, &ready, &release, &result] {
            let _ = std::fs::remove_file(path);
        }
        assert!(
            started && survived,
            "recorder did not survive the picker job closing"
        );
    }

    #[test]
    #[ignore = "launched by process survival test"]
    fn survival_probe_picker() {
        let prefix = std::path::PathBuf::from(std::env::var_os("MDCAP_LAUNCH_PREFIX").unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !prefix.with_extension("gate").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let args = [
            "--ignored".into(),
            "--exact".into(),
            "tests::survival_probe_recorder".into(),
        ];
        let _recorder = start_recorder_process(
            &std::env::current_exe().unwrap(),
            &args,
            RecorderOwner::User,
        )
        .unwrap();
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "launched by process survival test"]
    fn survival_probe_recorder() {
        let prefix = std::path::PathBuf::from(std::env::var_os("MDCAP_LAUNCH_PREFIX").unwrap());
        std::fs::write(prefix.with_extension("ready"), b"ready").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !prefix.with_extension("release").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if prefix.with_extension("release").exists() {
            std::fs::write(prefix.with_extension("result"), b"alive").unwrap();
        }
    }

    #[test]
    fn recorder_falls_back_in_an_external_non_killing_job() {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        use windows::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        let prefix =
            std::env::temp_dir().join(format!("mdcap-launch-fallback-{}", std::process::id()));
        let gate = prefix.with_extension("gate");
        let result = prefix.with_extension("result");
        let name = format!("Local\\mdcap-launch-fallback-{}", std::process::id());
        let wide_name = wide(&name);
        // SAFETY: the named test job's handle is owned and closed locally.
        let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR(wide_name.as_ptr())) }.unwrap());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "tests::launcher_probe_parent"])
            .env("MDCAP_LAUNCH_PREFIX", &prefix)
            .env("MDCAP_LAUNCH_JOB", &name)
            .env("MDCAP_LAUNCH_FALLBACK", "yes")
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // SAFETY: std owns the child handle until after the assignment.
        unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) }.unwrap();
        std::fs::write(&gate, b"go").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "fallback probe timed out");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "fallback probe failed");
        assert_eq!(std::fs::read_to_string(&result).unwrap(), "inside");
        std::fs::remove_file(gate).unwrap();
        std::fs::remove_file(result).unwrap();
    }

    #[test]
    fn recorder_never_falls_back_inside_a_kill_on_close_job() {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
        };
        let prefix =
            std::env::temp_dir().join(format!("mdcap-launch-denied-{}", std::process::id()));
        let gate = prefix.with_extension("gate");
        let result = prefix.with_extension("result");
        let name = format!("Local\\mdcap-launch-denied-{}", std::process::id());
        let wide_name = wide(&name);
        // SAFETY: the named job and limits are test-owned.
        let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR(wide_name.as_ptr())) }.unwrap());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "tests::launcher_probe_parent"])
            .env("MDCAP_LAUNCH_PREFIX", &prefix)
            .env("MDCAP_LAUNCH_JOB", &name)
            .env("MDCAP_LAUNCH_DENIED", "yes")
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // SAFETY: std owns the child handle through the assignment.
        unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) }.unwrap();
        std::fs::write(&gate, b"go").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "denied probe timed out");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "denied probe failed");
        assert_eq!(std::fs::read_to_string(&result).unwrap(), "denied");
        std::fs::remove_file(gate).unwrap();
        std::fs::remove_file(result).unwrap();
    }

    #[test]
    #[ignore = "launched by the recorder process isolation test"]
    fn launcher_probe_parent() {
        use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_TIMEOUT};
        let prefix = std::path::PathBuf::from(std::env::var_os("MDCAP_LAUNCH_PREFIX").unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !prefix.with_extension("gate").exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: event handle is owned; its inherit flag deliberately probes inheritance.
        let event = Handle(unsafe { CreateEventW(None, true, false, None) }.unwrap());
        unsafe { SetHandleInformation(event.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }
            .unwrap();
        // SAFETY: this isolated helper runs only one test and launches its child immediately.
        unsafe {
            std::env::set_var("MDCAP_LAUNCH_HANDLE", (event.0.0 as usize).to_string());
        }
        let args = [
            "--ignored".into(),
            "--exact".into(),
            "tests::launcher_probe_child".into(),
        ];
        let process = start_recorder_process(
            &std::env::current_exe().unwrap(),
            &args,
            RecorderOwner::User,
        );
        if std::env::var_os("MDCAP_LAUNCH_DENIED").is_some() {
            assert!(process.is_err());
            std::fs::write(prefix.with_extension("result"), "denied").unwrap();
            return;
        }
        let process = process.unwrap();
        assert_eq!(
            process.used_breakaway_fallback(),
            std::env::var_os("MDCAP_LAUNCH_FALLBACK").is_some()
        );
        while !process.has_exited() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: event is live; it stays unsignaled if the grandchild did not inherit it.
        assert_eq!(unsafe { WaitForSingleObject(event.0, 0) }, WAIT_TIMEOUT);
    }

    #[test]
    #[ignore = "launched by the recorder process isolation test"]
    fn launcher_probe_child() {
        use windows::Win32::System::{
            JobObjects::OpenJobObjectW, SystemServices::JOB_OBJECT_QUERY,
        };
        let name = wide(&std::env::var("MDCAP_LAUNCH_JOB").unwrap());
        // SAFETY: named job belongs to this test; handles are owned below.
        let job = Handle(
            unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, false, PCWSTR(name.as_ptr())) }.unwrap(),
        );
        let mut inside = windows::core::BOOL::default();
        unsafe { IsProcessInJob(GetCurrentProcess(), Some(job.0), &mut inside) }.unwrap();
        let inherited = std::env::var("MDCAP_LAUNCH_HANDLE")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        // SAFETY: probing an integer handle is valid; failure means it was not inherited.
        let _ = unsafe { SetEvent(HANDLE(inherited as *mut std::ffi::c_void)) };
        let prefix = std::path::PathBuf::from(std::env::var_os("MDCAP_LAUNCH_PREFIX").unwrap());
        std::fs::write(
            prefix.with_extension("result"),
            if std::env::current_dir().unwrap()
                != std::env::current_exe().unwrap().parent().unwrap()
            {
                "wrong directory"
            } else if inside.as_bool() {
                "inside"
            } else {
                "outside"
            },
        )
        .unwrap();
    }

    fn pipe_name() -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let instance = format!(
            "pipe-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        recorder_names(Some(&instance)).unwrap().1
    }

    #[test]
    fn existing_named_event_owner_must_match_the_current_user() {
        let name = format!(
            "Local\\mdcap-owner-test-{}-{}",
            std::process::id(),
            current_session_id().unwrap()
        );
        let first = Signal::named(&name).unwrap();
        let user = current_user_sid().unwrap();
        verify_event_owner(first.0.0, &user).unwrap();
        let foreign = if user == "S-1-5-18" {
            "S-1-5-19"
        } else {
            "S-1-5-18"
        };
        assert_eq!(
            verify_event_owner(first.0.0, foreign).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        Signal::named(&name).unwrap();
    }

    #[test]
    fn named_signal_wakes_an_interruptible_read_without_losing_later_bytes() {
        let name = pipe_name();
        let signal_name = format!(
            "Local\\mdcap-test-event-{}-{}",
            std::process::id(),
            current_session_id().unwrap()
        );
        let signal = Signal::named(&signal_name).unwrap();
        let sender = Signal::named(&signal_name).unwrap();
        let mut server = PipeServer::bind(&name).unwrap();
        let client = connect_recorder(&name, 0).unwrap();
        let peer = server.accept().unwrap();
        let reader = thread::spawn(move || {
            let mut bytes = [0; 8];
            (client.read_or_signal(&mut bytes, &signal), client, bytes)
        });
        sender.set().unwrap();
        let (result, client, _) = reader.join().unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        peer.write_all_timeout(b"next", 200).unwrap();
        let mut bytes = [0; 8];
        let n = client.read_timeout(&mut bytes, 200).unwrap();
        assert_eq!(&bytes[..n], b"next");
    }

    #[test]
    fn timed_read_cancels_cleanly_and_later_bytes_are_preserved() {
        let name = pipe_name();
        let mut server = PipeServer::bind(&name).unwrap();
        let client = connect_recorder(&name, 0).unwrap();
        let peer = server.accept().unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(
            client.read_timeout(&mut buf, 20).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        peer.write_all_timeout(b"ready", 200).unwrap();
        let count = client.read_timeout(&mut buf, 200).unwrap();
        assert_eq!(&buf[..count], b"ready");
    }

    #[test]
    fn singleton_probe_does_not_create_a_mutex() {
        let name = recorder_names(Some(&format!("probe-{}", std::process::id())))
            .unwrap()
            .0;
        assert!(!recorder_exists(&name).unwrap());
        let singleton = claim_recorder(&name).unwrap().unwrap();
        assert!(recorder_exists(&name).unwrap());
        drop(singleton);
        assert!(!recorder_exists(&name).unwrap());
    }

    #[test]
    fn shutdown_rejects_io_submitted_after_cancellation() {
        let name = pipe_name();
        let mut server = PipeServer::bind(&name).unwrap();
        let client = connect_recorder(&name, 0).unwrap();
        let conn = server.accept().unwrap();
        client.write_all(b"x").unwrap();
        conn.clone().shutdown();
        assert_eq!(
            conn.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            conn.write_all(b"x").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn peer_that_closed_before_accept_is_rejected() {
        let name = pipe_name();
        let mut server = PipeServer::bind(&name).unwrap();
        drop(connect_recorder(&name, 0).unwrap());
        assert!(
            server.accept().is_err(),
            "a closed peer must never be delivered"
        );
    }

    #[test]
    fn connect_error_keeps_the_pipe_name_bound() {
        let name = pipe_name();
        let mut server = PipeServer::bind(&name).unwrap();
        drop(connect_recorder(&name, 0).unwrap());
        assert!(server.accept().is_err());
        assert!(
            PipeServer::bind(&name).is_err(),
            "the first instance is still claimed"
        );
        let _client = connect_recorder(&name, 0).unwrap();
        assert!(server.accept().is_ok());
    }

    #[test]
    fn successful_accept_leaves_a_listener_after_the_client_leaves() {
        let name = pipe_name();
        let mut server = PipeServer::bind(&name).unwrap();
        let client = connect_recorder(&name, 0).unwrap();
        let conn = server.accept().unwrap();
        drop(client);
        drop(conn);
        assert!(
            PipeServer::bind(&name).is_err(),
            "the listener keeps the name bound"
        );
        let _next = connect_recorder(&name, 0).unwrap();
        assert!(server.accept().is_ok());
    }

    #[test]
    fn sid_rejection_disconnects_and_reuses_the_listener() {
        let name = pipe_name();
        let mut server = PipeServer::bind(&name).unwrap();
        let listener = server.listener.0;
        let sid = std::mem::take(&mut server.user);
        let _rejected = connect_recorder(&name, 0).unwrap();
        let error = server.accept().err().expect("the SID must be checked");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(server.listener.0, listener);
        assert!(
            PipeServer::bind(&name).is_err(),
            "the first instance is still claimed"
        );
        server.user = sid;
        let accept = thread::spawn(move || server.accept());
        let _client = connect_recorder(&name, 5_000).unwrap();
        assert!(accept.join().unwrap().is_ok());
    }

    #[test]
    fn stopping_a_listener_interrupts_accept_and_releases_the_name() {
        let name = pipe_name();
        let mut server = PipeServer::bind(&name).unwrap();
        let stop = server.stop_handle();
        let (sent, received) = mpsc::channel();
        let accept = thread::spawn(move || {
            let error = server.accept().err().expect("accept was interrupted");
            drop(server);
            sent.send(error.kind()).unwrap();
        });
        stop.stop().unwrap();
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap(),
            io::ErrorKind::Interrupted
        );
        accept.join().unwrap();
        assert!(PipeServer::bind(&name).is_ok());
    }

    #[test]
    fn busy_retries_share_one_timeout() {
        let clock = Cell::new(Instant::now());
        let mut waits = Vec::new();
        let mut attempts = 0;
        let result = connect_with_timeout(
            100,
            || {
                attempts += 1;
                Err::<(), _>(io::Error::from_raw_os_error(ERROR_PIPE_BUSY.0 as i32))
            },
            |remaining| {
                waits.push(remaining);
                // The first wait wakes early, but another client gets the instance.
                clock.set(
                    clock.get()
                        + Duration::from_millis(if waits.len() == 1 {
                            65
                        } else {
                            u64::from(remaining)
                        }),
                );
                Ok(())
            },
            || clock.get(),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(attempts, 2);
        assert_eq!(waits, [100, 35]);
    }

    #[test]
    fn zero_timeout_allows_one_open_without_waiting() {
        let busy = connect_with_timeout(
            0,
            || Err::<(), _>(io::Error::from_raw_os_error(ERROR_PIPE_BUSY.0 as i32)),
            |_| panic!("zero timeout must never call WaitNamedPipe"),
            Instant::now,
        );
        assert_eq!(busy.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(connect_with_timeout(0, || Ok(()), |_| unreachable!(), Instant::now).is_ok());
    }

    #[test]
    fn identity_liveness_distinguishes_a_live_process_from_a_reused_pid() {
        let (pid, created) = process_identity().unwrap();
        assert!(process_identity_is_alive((pid, created)));
        assert!(!process_identity_is_alive((pid, created - 1)));
    }

    #[test]
    fn a_terminated_process_is_dead_even_while_its_handle_is_open() {
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "exit", "0"])
            .spawn()
            .unwrap();
        let identity = process_identity_of(child.id()).unwrap();
        assert!(child.wait().unwrap().success());
        assert!(!process_identity_is_alive(identity));
    }
}

#[cfg(all(test, windows))]
mod identity_tests {
    use super::*;

    #[test]
    fn the_published_identity_is_this_process_and_goes_with_its_owner() {
        let name = format!(r"Local\mdcap-identity-test-{}", std::process::id());
        assert_eq!(published_recorder_identity(&name).unwrap(), None);
        let published = publish_recorder_identity(&name).unwrap();
        assert_eq!(
            published_recorder_identity(&name).unwrap(),
            Some(process_identity().unwrap())
        );
        // A second publisher under the same name is refused: the first one stays the truth.
        assert!(publish_recorder_identity(&name).is_err());
        assert_eq!(
            published_recorder_identity(&name).unwrap(),
            Some(process_identity().unwrap())
        );
        // Other openers get it read-only: the published identity cannot be rewritten.
        {
            use windows::Win32::System::Memory::{FILE_MAP_WRITE, OpenFileMappingW};
            let wide_name = identity_name(&name);
            // SAFETY: opens the named mapping; a returned handle is owned and closed.
            let writable =
                unsafe { OpenFileMappingW(FILE_MAP_WRITE.0, false, PCWSTR(wide_name.as_ptr())) };
            assert!(
                writable.map(Handle).is_err(),
                "the identity block opened for writing"
            );
        }
        // It is a kernel object: gone with its owner, never stale.
        drop(published);
        assert_eq!(published_recorder_identity(&name).unwrap(), None);
    }
}

#[cfg(test)]
mod owner_tests {
    use super::*;

    #[test]
    fn only_a_tests_recorder_may_stay_in_a_kill_on_close_job() {
        // Breakaway denied inside a kill-on-close job: a user's recording is refused, a
        // self-test's recorder is started in the job.
        assert!(!may_retry_without_breakaway(
            true,
            true,
            RecorderOwner::User
        ));
        assert!(may_retry_without_breakaway(true, true, RecorderOwner::Test));
        // A job that does not kill on close may keep either.
        assert!(may_retry_without_breakaway(
            false,
            true,
            RecorderOwner::User
        ));
        // Any other failure is never retried.
        for owner in [RecorderOwner::User, RecorderOwner::Test] {
            assert!(!may_retry_without_breakaway(true, false, owner));
            assert!(!may_retry_without_breakaway(false, false, owner));
        }
    }
}
