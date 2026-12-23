//! Per-user process check used by Setup and Uninstall. Only the resident in this
//! session can receive the request. Every mdcap process of this account must exit.
//!
//! Quitting closes the pins, and without "Bring pins back at start" they are gone for good. So
//! nobody is asked to quit while something else of mdcap would keep Setup from going on, such
//! as an open window: Setup hears that mdcap is busy, and everything stays as it is.

use std::{
    path::{Path, PathBuf},
    ptr, thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::HWND,
    Security::EqualSid,
    System::RemoteDesktop::{WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory},
    UI::WindowsAndMessaging::{FindWindowExW, IsWindowVisible},
};
use windows::core::{PCWSTR, w};

use super::{pins, single};
use crate::{args::Request, status::Status};

/// How long what is about to end may take, and after that how long the quit may.
const LIMIT: Duration = Duration::from_secs(12);
/// How long the resident may take to say which of the processes are its helpers.
const ANSWER_MS: u64 = 2_000;

struct ProcessList(*mut WTS_PROCESS_INFOW);

impl Drop for ProcessList {
    fn drop(&mut self) {
        // SAFETY: on a successful query WTS owns this buffer until WTSFreeMemory.
        unsafe { WTSFreeMemory(self.0.cast()) };
    }
}

/// The mdcap processes of this account, without this one.
#[derive(Default)]
struct Running {
    all: Vec<u32>,
    local_residents: Vec<u32>,
}

impl Running {
    /// What a quit does not end: all but the resident, the `helpers` it ends itself and the
    /// process that holds the pins.
    fn in_the_way(&self, resident: Option<u32>, helpers: &[u32], pins: Option<u32>) -> bool {
        self.all
            .iter()
            .any(|pid| Some(*pid) != resident && Some(*pid) != pins && !helpers.contains(pid))
    }
}

fn running() -> Result<Running, String> {
    let mut info = ptr::null_mut();
    let mut count = 0;
    // SAFETY: WTS populates two out parameters with the owned array and its length.
    unsafe { WTSEnumerateProcessesW(None, 0, 1, &mut info, &mut count) }
        .map_err(|error| error.to_string())?;
    if info.is_null() {
        return Err("Windows returned no process list".into());
    }
    let processes = ProcessList(info);
    // SAFETY: WTS returned count initialized entries that live with processes.
    let all = unsafe { std::slice::from_raw_parts(processes.0, count as usize) };
    let pid = std::process::id();
    let me = all
        .iter()
        .find(|entry| entry.ProcessId == pid && !entry.pUserSid.0.is_null())
        .ok_or("Windows did not report the installing user's SID")?;
    let mut running = Running::default();
    for entry in all {
        if entry.ProcessId == pid || entry.pProcessName.is_null() {
            continue;
        }
        // SAFETY: WTS returns a null-terminated process name in the live buffer.
        let Ok(name) = (unsafe { entry.pProcessName.to_string() }) else {
            continue;
        };
        let resident = name.eq_ignore_ascii_case("mdcap.exe");
        if !resident && !name.eq_ignore_ascii_case("mdcap-app.exe") {
            continue;
        }
        if entry.pUserSid.0.is_null() {
            return Err(format!(
                "Windows did not report the owner of {name} ({})",
                entry.ProcessId
            ));
        }
        // SAFETY: both SIDs are non-null and owned by the WTS buffer.
        if unsafe { EqualSid(me.pUserSid, entry.pUserSid) }.is_ok() {
            running.all.push(entry.ProcessId);
            if resident && entry.SessionId == me.SessionId {
                running.local_residents.push(entry.ProcessId);
            }
        }
    }
    Ok(running)
}

/// Exit codes for Setup: 0 closed, 1 still running, 2 unable to verify.
/// Add 10 for an installed resident's acknowledgement or 20 for a portable
/// resident, which takes precedence over an earlier attempt's restart intent.
pub(super) fn for_setup(title: &str, installed: Option<&Path>) -> i32 {
    match quit_and_wait(title, installed) {
        Ok((restart_code, still_running)) => restart_code + i32::from(still_running),
        Err((restart_code, error)) => {
            super::console();
            eprintln!("mdcap: {error}");
            2 + restart_code
        }
    }
}

/// The resident of this session that can be asked to quit.
fn resident(title: &str, wait_ms: u64, state: &Running) -> Option<(HWND, u32)> {
    if state.local_residents.is_empty() {
        return None;
    }
    let hwnd = single::find(title, wait_ms)?;
    let pid = single::window_pid(hwnd);
    state.local_residents.contains(&pid).then_some((hwnd, pid))
}

/// The helpers that this resident ends when it quits, by its own word; none without an answer,
/// and then its standby child counts as in the way. The request is as old as `--status`, so
/// residents of earlier builds answer too.
fn helpers(hwnd: HWND, file: &Path) -> Vec<u32> {
    let _ = std::fs::remove_file(file);
    let asked = Request::Status(file.to_string_lossy().into_owned());
    let answered = single::send_result_with_timeout(hwnd, &asked, ANSWER_MS as u32) == Some(1)
        && super::wait_for_file(file, ANSWER_MS);
    let text = answered
        .then(|| std::fs::read_to_string(file).ok())
        .flatten()
        .unwrap_or_default();
    let _ = std::fs::remove_file(file);
    let status = Status::parse(&text);
    let mut helpers = status.helpers;
    helpers.push(status.standby_pid);
    helpers
}

/// The process that holds the pins, unless it is asking where to save one. It would not end
/// before that was answered.
fn pins_holder() -> Option<u32> {
    let pid = pins::window(None).map(single::window_pid)?;
    let mut previous = None;
    // SAFETY: walks the top-level dialogs; the calls accept handles of windows that have gone.
    unsafe {
        while let Ok(dialog) = FindWindowExW(None, previous, w!("#32770"), PCWSTR::null()) {
            if single::window_pid(dialog) == pid && IsWindowVisible(dialog).as_bool() {
                return None;
            }
            previous = Some(dialog);
        }
    }
    Some(pid)
}

/// Waits until nothing is left that a quit would not end. `None` when something is still there
/// after the time limit; nobody has been asked for anything then.
fn free_to_quit(title: &str) -> Result<Option<Running>, String> {
    let until = Instant::now() + LIMIT;
    let file: PathBuf =
        std::env::temp_dir().join(format!("mdcap-setup-{}.txt", std::process::id()));
    let mut wait_ms = 2_000;
    loop {
        let state = running()?;
        let resident = resident(title, wait_ms, &state);
        wait_ms = 0;
        let helpers = resident.map_or_else(Vec::new, |(hwnd, _)| helpers(hwnd, &file));
        if !state.in_the_way(resident.map(|(_, pid)| pid), &helpers, pins_holder()) {
            return Ok(Some(state));
        }
        if Instant::now() >= until {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn quit_and_wait(title: &str, installed: Option<&Path>) -> Result<(i32, bool), (i32, String)> {
    let Some(mut state) = free_to_quit(title).map_err(|error| (0, error))? else {
        return Ok((0, true));
    };
    let until = Instant::now() + LIMIT;
    let restart_code = if let Some((hwnd, pid)) = resident(title, 0, &state) {
        let installed_resident = installed
            .and_then(single::app_image_path)
            .and_then(|path| single::app_process(pid, &path));
        let acknowledged = single::window_pid(hwnd) == pid && single::send(hwnd, &Request::Quit);
        restart_code(
            installed.map(|_| installed_resident.is_some()),
            acknowledged,
        )
    } else {
        0
    };
    while !state.all.is_empty() {
        // The resident closes the pins as it ends. Without one (it was ended in Task Manager)
        // they would keep Setup waiting, so they are asked here.
        if state.local_residents.is_empty() {
            pins::close(None);
        }
        if Instant::now() >= until {
            return Ok((restart_code, true));
        }
        thread::sleep(Duration::from_millis(200));
        state = running().map_err(|error| (restart_code, error))?;
    }
    Ok((restart_code, false))
}

fn restart_code(installed: Option<bool>, acknowledged: bool) -> i32 {
    match installed {
        Some(true) if acknowledged => 10,
        Some(false) => 20,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_quit_ends_is_not_in_the_way() {
        let state = Running {
            all: vec![10, 11, 12, 13],
            local_residents: vec![10],
        };
        assert!(!state.in_the_way(Some(10), &[0, 11, 12], Some(13)));
        // A window, a recorder or another instance is; so are pins that are being saved.
        assert!(state.in_the_way(Some(10), &[0, 11], Some(13)));
        assert!(state.in_the_way(Some(10), &[0, 11, 12], None));
        // A resident that cannot be asked, or does not answer.
        assert!(state.in_the_way(None, &[11, 12], Some(13)));
        assert!(state.in_the_way(Some(10), &[], Some(13)));
        let pins_alone = Running {
            all: vec![13],
            ..Running::default()
        };
        assert!(!pins_alone.in_the_way(None, &[], Some(13)));
        assert!(!Running::default().in_the_way(None, &[], None));
    }

    #[test]
    fn only_an_installed_acknowledgement_requests_a_restart() {
        assert_eq!(restart_code(Some(true), true), 10);
        assert_eq!(restart_code(Some(true), false), 0);
        assert_eq!(restart_code(None, true), 0);
        assert_eq!(restart_code(Some(false), true), 20);
        assert_eq!(restart_code(Some(false), false), 20);
    }
}
