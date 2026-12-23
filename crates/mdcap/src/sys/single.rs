//! One resident per session, and passing a request from a second start to the first.
//!
//! The first resident holds a named mutex (`Local\mdcap-resident`, or with `--instance` a name of
//! its own). A second start finds the mutex taken, finds the first one's hidden window by its
//! class and title, and sends it the request as a `WM_COPYDATA` message, waiting up to five
//! seconds for the answer (so `--status` has written its file when the second start exits).

use std::{os::windows::ffi::OsStrExt, path::Path};

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, WPARAM};
use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{
    CreateMutexW, OpenMutexW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowExW, GetWindowTextW, GetWindowThreadProcessId,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA,
};
use windows::core::{PCWSTR, PWSTR};

use super::{Owned, wide};
use crate::args::Request;

/// The window class of the resident's hidden window.
pub const CLASS: &str = "mdcap-resident";

/// The `dwData` of a request's `WM_COPYDATA`, so a stray message is not taken for one.
pub const MAGIC: usize = 0x6D64_6370;

/// Take the mutex `name`. `Ok(Some)` when this process is the first (keep the handle for the
/// whole run), `Ok(None)` when another holds it.
pub fn claim(name: &str) -> Result<Option<Owned>, String> {
    let w = wide(name);
    // SAFETY: creates or opens a named mutex; the name outlives the call.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(w.as_ptr())) }
        .map_err(|e| e.message().to_string())?;
    // SAFETY: reads this thread's last error, set by CreateMutexW.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let handle = Owned(handle);
    Ok(if existed { None } else { Some(handle) })
}

/// Whether a resident holds the mutex `name`, found by opening it, never by creating it.
pub fn running(name: &str) -> bool {
    let w = wide(name);
    // SAFETY: opens an existing named mutex; the handle is owned and closed.
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) }
        .map(Owned)
        .is_ok()
}

/// The running resident's window with this title, waiting up to `ms` for it to appear (the
/// first resident may still be starting).
pub fn find(title: &str, ms: u64) -> Option<HWND> {
    let class = wide(CLASS);
    let title = wide(title);
    let until = super::now_ms() + ms;
    let mut text = vec![0; title.len()];
    loop {
        let mut previous = None;
        // SAFETY: both strings are terminated. FindWindowEx filters titles without case;
        // the kernel mutex keeps case, so confirm the exact title before using a window.
        while let Ok(hwnd) = unsafe {
            FindWindowExW(
                None,
                previous,
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
            )
        } {
            let length = unsafe { GetWindowTextW(hwnd, &mut text) };
            if length as usize == title.len() - 1 && text == title {
                return Some(hwnd);
            }
            previous = Some(hwnd);
        }
        if super::now_ms() >= until {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Send `request` to the resident window `hwnd`; whether it answered that it did it.
pub fn send(hwnd: HWND, request: &Request) -> bool {
    send_result(hwnd, request) == Some(1)
}
/// Process owning a resident window.
pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

/// What the resident says about showing or activating a main window right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// No capture or recording is in the way, or no resident runs.
    Admit,
    /// It may open, but a delayed capture is counting down: the window would be in the picture.
    /// That is the user's choice for a window they ask for, and wrong for one that stepped aside
    /// for this capture.
    Counting,
    /// The resident said a capture or recording is in the way. Ask again.
    Busy,
    /// A resident exists but did not answer in time (starting, quitting or hung). Ask again,
    /// for a bounded time: a resident that never answers must not hide the window forever.
    Unanswered,
    /// The resident is a different build. Show the window with
    /// [`mdcap_proto::RESTART_NOTICE`]; waiting would never end.
    VersionMismatch,
}

/// Ask the resident of `instance` whether a main window may be shown or activated.
pub fn editor_admission(instance: Option<&str>, timeout_ms: u32) -> Admission {
    let (mutex, title) = crate::args::names(instance);
    match find(&title, 0) {
        Some(window) => admission_of(send_result_with_timeout(
            window,
            &Request::EditorAdmission,
            timeout_ms,
        )),
        None if running(&mutex) => Admission::Unanswered,
        None => Admission::Admit,
    }
}

/// The meaning of the resident's raw answer to [`Request::EditorAdmission`].
///
/// Only the answers this build defines are trusted. Anything else, including the zero an
/// older resident gives a request it does not know, is a different build.
pub fn admission_of(answer: Option<usize>) -> Admission {
    use crate::args::reply;
    match answer {
        Some(reply::YES) => Admission::Admit,
        Some(reply::BUSY) => Admission::Busy,
        Some(reply::COUNTING) => Admission::Counting,
        None => Admission::Unanswered,
        Some(_) => Admission::VersionMismatch,
    }
}

/// Raw answer, for requests that distinguish a busy resident from an old or absent one.
pub fn send_result(hwnd: HWND, request: &Request) -> Option<usize> {
    send_result_with_timeout(hwnd, request, 5_000)
}

/// Sends a bounded query to the resident.
pub fn send_result_with_timeout(hwnd: HWND, request: &Request, timeout: u32) -> Option<usize> {
    let text = request.encode();
    let data = COPYDATASTRUCT {
        dwData: MAGIC,
        cbData: text.len() as u32,
        lpData: text.as_ptr() as *mut _,
    };
    // SAFETY: the menu needs the first resident to come to the foreground; this process was
    // started by the user and may hand that right on. The data outlives the synchronous send.
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if matches!(request, Request::Menu) {
            let _ = AllowSetForegroundWindow(pid);
        }
        let mut result = 0usize;
        let sent = SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            timeout,
            Some(&mut result),
        );
        (sent.0 != 0).then_some(result)
    }
}

/// Give a child we just started the foreground right when Windows permits it.
pub fn allow_foreground(pid: u32) -> bool {
    // SAFETY: This API takes only a process ID.
    unsafe { AllowSetForegroundWindow(pid) }.is_ok()
}

/// Resolve the configured executable before opening the resident window. Use the same path
/// form as QueryFullProcessImageNameW, including for an app installed on a UNC share.
pub(super) fn app_image_path(app: &Path) -> Option<Vec<u16>> {
    let absolute = app
        .canonicalize()
        .or_else(|_| std::path::absolute(app))
        .ok()?;
    let path: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    Some(if let Some(tail) = path.strip_prefix(unc.as_slice()) {
        r"\\".encode_utf16().chain(tail.iter().copied()).collect()
    } else {
        path.strip_prefix(verbatim.as_slice())
            .unwrap_or(&path)
            .to_vec()
    })
}

/// A foreground request is accepted only for a process running our configured executable.
pub(super) fn allow_app_foreground(pid: u32, expected: &[u16]) -> bool {
    let Some(_process) = app_process(pid, expected) else {
        return false;
    };
    allow_foreground(pid)
}

/// End the process with exactly this identity, and no other.
///
/// The process is opened once and everything is checked on that handle, which also keeps the
/// id from being reused meanwhile: its creation time must equal `created_at`, and when
/// `image` is given its executable must be that file. Only then is that handle terminated.
/// A process that has already exited is success.
pub fn terminate_identified(
    pid: u32,
    created_at: u64,
    image: Option<&[u16]>,
) -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME};
    use windows::Win32::System::Threading::{GetProcessTimes, PROCESS_TERMINATE, TerminateProcess};
    // SAFETY: a successful open returns a handle this function owns.
    let process = match unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            false,
            pid,
        )
    } {
        Ok(handle) => Owned(handle),
        Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(()),
        Err(error) => return Err(format!("cannot open process {pid}: {}", error.message())),
    };
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: four out-parameters on a handle with query access.
    unsafe { GetProcessTimes(process.raw(), created, exited, kernel, user) }
        .map_err(|error| format!("cannot read process {pid}: {}", error.message()))?;
    let actual = (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime);
    if actual != created_at {
        return Err(format!(
            "process {pid} is not the recorder that was identified"
        ));
    }
    if let Some(expected) = image {
        let mut path = vec![0; 32_768];
        let mut length = path.len() as u32;
        // SAFETY: the buffer is writable for `length` units.
        unsafe {
            QueryFullProcessImageNameW(
                process.raw(),
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut length,
            )
        }
        .map_err(|error| format!("cannot read process {pid}: {}", error.message()))?;
        // SAFETY: both slices are valid UTF-16 buffers.
        if unsafe { CompareStringOrdinal(expected, &path[..length as usize], true) } != CSTR_EQUAL {
            return Err(format!("process {pid} is not mdcap's recorder executable"));
        }
    }
    // SAFETY: terminates the verified process through the handle that was verified.
    unsafe { TerminateProcess(process.raw(), 1) }
        .map_err(|error| format!("cannot end process {pid}: {}", error.message()))
}

pub(super) fn app_process(pid: u32, expected: &[u16]) -> Option<Owned> {
    // SAFETY: A successful open returns a handle owned by this caller. The query's output
    // buffer is writable, and holding the handle keeps the PID from being reused.
    let process =
        Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut path = vec![0; 32_768];
    let mut length = path.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process.raw(),
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
        .ok()?;
        (CompareStringOrdinal(expected, &path[..length as usize], true) == CSTR_EQUAL)
            .then_some(process)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_ended_only_by_its_whole_identity() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::WaitForSingleObject;

        let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        let mut child = std::process::Command::new(&shell)
            .args(["/D", "/Q", "/C", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let (_, created_at) = mdcap_recorder_ipc::process_identity_of(pid).unwrap();
        let handle = HANDLE(child.as_raw_handle());
        // SAFETY: zero-time waits on the child's own handle.
        let running = || unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT;
        let image = app_image_path(&shell).unwrap();
        let other = app_image_path(&shell.with_file_name("notepad.exe")).unwrap();

        // The right id with another creation time is another process: refused, untouched.
        assert!(terminate_identified(pid, created_at + 1, None).is_err());
        assert!(terminate_identified(pid, created_at - 1, Some(&image)).is_err());
        assert!(running());
        // The right identity running another executable: refused, untouched.
        assert!(terminate_identified(pid, created_at, Some(&other)).is_err());
        assert!(running());
        // The whole identity: ended.
        terminate_identified(pid, created_at, Some(&image)).unwrap();
        // SAFETY: waits on the child's own handle.
        assert_eq!(unsafe { WaitForSingleObject(handle, 5_000) }, WAIT_OBJECT_0);
        let _ = child.wait();
    }

    #[test]
    fn only_defined_admission_answers_are_trusted() {
        assert_eq!(admission_of(Some(1)), Admission::Admit);
        assert_eq!(admission_of(Some(2)), Admission::Busy);
        assert_eq!(admission_of(Some(4)), Admission::Counting);
        assert_eq!(admission_of(None), Admission::Unanswered);
        // Zero is what an older resident answers to a request it does not know.
        for other in [0, 3, 5, usize::MAX] {
            assert_eq!(admission_of(Some(other)), Admission::VersionMismatch);
        }
    }

    #[test]
    fn foreground_requests_match_the_full_process_image() {
        let exe = std::env::current_exe().unwrap();
        let expected = app_image_path(&exe).unwrap();
        let same_name_elsewhere = exe
            .parent()
            .unwrap()
            .join("other")
            .join(exe.file_name().unwrap());
        let other = app_image_path(&same_name_elsewhere).unwrap();
        assert!(app_process(std::process::id(), &expected).is_some());
        assert!(app_process(std::process::id(), &other).is_none());
        assert!(app_process(0, &expected).is_none());
    }
}
