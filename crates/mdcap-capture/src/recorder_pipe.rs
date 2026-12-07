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

use std::io;
use std::sync::Arc;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, FILETIME, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HLOCAL,
    LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::{PCWSTR, PWSTR};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn os_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0 & 0xFFFF)
}

struct Handle(HANDLE);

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

/// The held singleton. Dropping it (or exiting) frees the name.
pub struct RecorderSingleton(#[allow(dead_code)] Handle);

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

/// One end of a connected control pipe, server or client.
#[derive(Clone)]
pub struct PipeConn(Arc<Handle>);

impl PipeConn {
    fn io(&self, read: Option<&mut [u8]>, write: Option<&[u8]>) -> io::Result<usize> {
        // SAFETY: a fresh manual-reset event owned by this call.
        let event = Handle(unsafe { CreateEventW(None, true, false, None) }.map_err(os_error)?);
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        // SAFETY: the buffer and OVERLAPPED outlive the operation, which is waited for below.
        let started = unsafe {
            match (read, write) {
                (Some(buffer), _) => ReadFile(self.0.0, Some(buffer), None, Some(&mut overlapped)),
                (None, Some(buffer)) => {
                    WriteFile(self.0.0, Some(buffer), None, Some(&mut overlapped))
                }
                (None, None) => return Ok(0),
            }
        };
        if let Err(error) = started
            && error.code() != ERROR_IO_PENDING.to_hresult()
        {
            return Err(os_error(error));
        }
        let mut done = 0u32;
        // SAFETY: waits for the operation started above on the same handle and OVERLAPPED.
        unsafe { GetOverlappedResult(self.0.0, &overlapped, &mut done, true) }.map_err(os_error)?;
        Ok(done as usize)
    }

    /// Read some bytes; `Ok(0)` or an error when the other end has gone.
    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.io(Some(buffer), None)
    }

    /// Write all of `bytes`.
    pub fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = self.io(None, Some(bytes))?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }

    /// Cancel every pending read and write on this connection (from any thread), so the
    /// threads using it see an error and let go; the handle closes with the last clone.
    pub fn shutdown(&self) {
        // SAFETY: cancels I/O on an open handle; failure means nothing was pending.
        unsafe {
            let _ = CancelIoEx(self.0.0, None);
        }
    }

    /// For a client end: the process id of the recorder serving the pipe.
    pub fn server_process_id(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: one out-parameter.
        unsafe { GetNamedPipeServerProcessId(self.0.0, &mut pid) }.map_err(os_error)?;
        Ok(pid)
    }

    fn client_process_id(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: one out-parameter.
        unsafe { GetNamedPipeClientProcessId(self.0.0, &mut pid) }.map_err(os_error)?;
        Ok(pid)
    }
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
    first: Option<Handle>,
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
        let mut server = Self {
            name: wide(pipe_name),
            user,
            descriptor: Descriptor(descriptor),
            first: None,
        };
        server.first = Some(server.instance(true)?);
        Ok(server)
    }

    fn instance(&self, first: bool) -> io::Result<Handle> {
        let mut mode = PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE.0;
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0.0,
            bInheritHandle: false.into(),
        };
        // SAFETY: the name and descriptor outlive the call.
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(self.name.as_ptr()),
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

    /// Wait for the next client. An error drops only that instance; the caller may call again.
    /// A client of another user gets `PermissionDenied` and is disconnected.
    pub fn accept(&mut self) -> io::Result<PipeConn> {
        let handle = match self.first.take() {
            Some(handle) => handle,
            None => self.instance(false)?,
        };
        // SAFETY: a fresh manual-reset event owned by this call.
        let event = Handle(unsafe { CreateEventW(None, true, false, None) }.map_err(os_error)?);
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        // SAFETY: the OVERLAPPED outlives the wait below.
        match unsafe { ConnectNamedPipe(handle.0, Some(&mut overlapped)) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            // Connected and already closed: hand it on; its first read reports the end.
            Err(error) if error.code() == ERROR_NO_DATA.to_hresult() => {
                return Ok(PipeConn(Arc::new(handle)));
            }
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                let mut done = 0u32;
                // SAFETY: waits for the connect started above.
                match unsafe { GetOverlappedResult(handle.0, &overlapped, &mut done, true) } {
                    Ok(()) => {}
                    Err(error) if error.code() == ERROR_NO_DATA.to_hresult() => {
                        return Ok(PipeConn(Arc::new(handle)));
                    }
                    Err(error) => return Err(os_error(error)),
                }
            }
            Err(error) => return Err(os_error(error)),
        }
        let conn = PipeConn(Arc::new(handle));
        let pid = conn.client_process_id()?;
        if process_user_sid(pid)? != self.user {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(conn)
    }
}

/// Connect to a running recorder's pipe, waiting up to `ms` while all instances are busy.
/// Fails with `PermissionDenied` when the serving process does not run as the current user.
pub fn connect_recorder(pipe_name: &str, ms: u32) -> io::Result<PipeConn> {
    let name = wide(pipe_name);
    let user = current_user_sid()?;
    loop {
        // SAFETY: the name outlives the call.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        };
        match opened {
            Ok(handle) => {
                let conn = PipeConn(Arc::new(Handle(handle)));
                if process_user_sid(conn.server_process_id()?)? != user {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                return Ok(conn);
            }
            Err(error) if error.code() == ERROR_PIPE_BUSY.to_hresult() => {
                // SAFETY: the name outlives the call.
                if !unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), ms) }.as_bool() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            Err(error) => return Err(os_error(error)),
        }
    }
}
