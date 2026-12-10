//! One resident per session, and passing a request from a second start to the first.
//!
//! The first resident holds a named mutex (`Local\mdcap-resident`, or with `--instance` a name of
//! its own). A second start finds the mutex taken, finds the first one's hidden window by its
//! class and title, and sends it the request as a `WM_COPYDATA` message, waiting up to five
//! seconds for the answer (so `--status` has written its file when the second start exits).

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_COPYDATA,
};
use windows::core::PCWSTR;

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
    loop {
        // SAFETY: two strings that outlive the call.
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr())) } {
            return Some(hwnd);
        }
        if super::now_ms() >= until {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Send `request` to the resident window `hwnd`; whether it answered that it did it.
pub fn send(hwnd: HWND, request: &Request) -> bool {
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
            5_000,
            Some(&mut result),
        );
        sent.0 != 0 && result == 1
    }
}

/// Give a newly launched editor the foreground right when Windows permits it.
pub fn allow_foreground(pid: u32) {
    // SAFETY: This API takes only a process ID.
    let _ = unsafe { AllowSetForegroundWindow(pid) };
}
