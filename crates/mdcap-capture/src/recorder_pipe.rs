//! The recorder's system edge (plan step R14a): the per-user singleton object and the control
//! pipe that speaks `mdcap-proto::recording`.
//!
//! The singleton is a named mutex in the session's `Local\` namespace; it says only "a recorder
//! is alive" and lets the tray find it. It is not the recovery lease: recovery honours the lock
//! on the recording's marker file (`mdcap-library::recording`).
//!
//! Pipe handles are overlapped so one thread can wait in a read while another writes.

use std::io;
use std::sync::Arc;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    FILETIME, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, GetProcessTimes,
};
use windows::core::PCWSTR;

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

/// This process's identity: its id and creation time (100 ns since 1601).
pub fn process_identity() -> (u32, u64) {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the pseudo handle needs no closing; four out-parameters.
    let _ = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    (
        std::process::id(),
        (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
    )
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

    /// For a client end: the process id of the recorder serving the pipe.
    pub fn server_process_id(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: one out-parameter.
        unsafe { GetNamedPipeServerProcessId(self.0.0, &mut pid) }.map_err(os_error)?;
        Ok(pid)
    }
}

/// The server side: creates instances and waits for clients.
pub struct PipeServer {
    name: Vec<u16>,
    first: Option<Handle>,
}

impl PipeServer {
    /// Create the first instance. Fails if another process already serves `pipe_name`.
    pub fn bind(pipe_name: &str) -> io::Result<Self> {
        let name = wide(pipe_name);
        let first = Self::instance(&name, true)?;
        Ok(Self {
            name,
            first: Some(first),
        })
    }

    fn instance(name: &[u16], first: bool) -> io::Result<Handle> {
        let mut mode = PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE.0;
        }
        // SAFETY: the name outlives the call; default security (this user, SYSTEM, admins).
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(mode),
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                16 * 1024,
                16 * 1024,
                0,
                None,
            )
        };
        if handle.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(Handle(handle))
    }

    /// Wait for the next client.
    pub fn accept(&mut self) -> io::Result<PipeConn> {
        let handle = match self.first.take() {
            Some(handle) => handle,
            None => Self::instance(&self.name, false)?,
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
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                let mut done = 0u32;
                // SAFETY: waits for the connect started above.
                unsafe { GetOverlappedResult(handle.0, &overlapped, &mut done, true) }
                    .map_err(os_error)?;
            }
            Err(error) => return Err(os_error(error)),
        }
        Ok(PipeConn(Arc::new(handle)))
    }
}

/// Connect to a running recorder's pipe, waiting up to `ms` while all instances are busy.
pub fn connect_recorder(pipe_name: &str, ms: u32) -> io::Result<PipeConn> {
    let name = wide(pipe_name);
    loop {
        // SAFETY: the name outlives the call.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        match opened {
            Ok(handle) => return Ok(PipeConn(Arc::new(Handle(handle)))),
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
