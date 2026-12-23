//! Opening an inspected link in the user's own programs.

use std::{
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        },
        UI::{
            Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

/// How long a closing process waits for the shell to take a link.
const LEAVE: Duration = Duration::from_secs(3);
static UNDER_WAY: Mutex<Vec<mpsc::Receiver<()>>> = Mutex::new(Vec::new());

/// Hands a link to the shell on its own thread. `done` is told whether the shell took it.
///
/// Only a target that link inspection gives back unchanged is opened: a web address, a mail
/// address or a telephone number in its canonical form, never a path, a program or another
/// scheme, whatever the caller holds.
pub(crate) fn launch(target: String, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    if mdcap_recognize::inspect_link(&target).is_none_or(|link| link.target != target) {
        done(Err("This link cannot be opened.".into()));
        return;
    }
    let (finished, wait) = mpsc::channel();
    let started = std::thread::Builder::new()
        .name("open link".into())
        .spawn(move || {
            let _finished = finished;
            done(shell_open(&target));
        });
    if started.is_ok() {
        UNDER_WAY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(wait);
    }
}

/// Waits a little for links that were just handed over, before the process ends and takes
/// their threads with it.
pub(crate) fn finish() {
    let waits = std::mem::take(&mut *UNDER_WAY.lock().unwrap_or_else(|e| e.into_inner()));
    let end = Instant::now() + LEAVE;
    for wait in waits {
        let _ = wait.recv_timeout(end.saturating_duration_since(Instant::now()));
    }
}

fn shell_open(target: &str) -> Result<(), String> {
    let file = HSTRING::from(target);
    // SAFETY: the apartment belongs to this thread, and the strings and the structure outlive
    // the synchronous call. No shell window of ours is involved.
    unsafe {
        let apartment = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let result = ShellExecuteExW(&mut info);
        if apartment.is_ok() {
            CoUninitialize();
        }
        // The link is not in the message: a note must not hold what was read.
        result.map_err(|error| format!("The link could not be opened: {}", error.message()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing but a canonical web, mail or telephone link gets as far as the shell.
    #[test]
    fn only_an_inspected_target_reaches_the_shell() {
        for target in [
            "",
            "C:\\Windows\\System32\\calc.exe",
            "file:///C:/Windows/System32/calc.exe",
            "ms-settings:display",
            "javascript:alert(1)",
            "HTTPS://Example.TEST",
            "https://example.test/a b",
            "https://example.test/ --flag",
        ] {
            let (send, told) = mpsc::channel();
            launch(target.into(), move |result| send.send(result).unwrap());
            assert!(told.try_recv().unwrap().is_err(), "{target}");
        }
    }
}
