//! Per-user process check used by Setup and Uninstall. Only the resident in this
//! session can receive the request. Every mdcap process of this account must exit.

use std::{
    path::Path,
    ptr, thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Security::EqualSid,
    System::RemoteDesktop::{WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory},
};

use super::single;
use crate::args::Request;

struct ProcessList(*mut WTS_PROCESS_INFOW);

impl Drop for ProcessList {
    fn drop(&mut self) {
        // SAFETY: on a successful query WTS owns this buffer until WTSFreeMemory.
        unsafe { WTSFreeMemory(self.0.cast()) };
    }
}

#[derive(Default)]
struct Running {
    any: bool,
    local_residents: Vec<u32>,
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
            running.any = true;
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

fn quit_and_wait(title: &str, installed: Option<&Path>) -> Result<(i32, bool), (i32, String)> {
    let until = Instant::now() + Duration::from_secs(12);
    let mut state = running().map_err(|error| (0, error))?;
    let restart_code = if !state.local_residents.is_empty()
        && let Some(hwnd) = single::find(title, 2_000)
        && let pid = single::window_pid(hwnd)
        && state.local_residents.contains(&pid)
    {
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
    while state.any {
        // The resident closes the pins as it ends. Without one (it was ended in Task Manager)
        // they would keep Setup waiting, so they are asked here.
        if state.local_residents.is_empty() {
            super::pins::close(None);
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
    fn only_an_installed_acknowledgement_requests_a_restart() {
        assert_eq!(restart_code(Some(true), true), 10);
        assert_eq!(restart_code(Some(true), false), 0);
        assert_eq!(restart_code(None, true), 0);
        assert_eq!(restart_code(Some(false), true), 20);
        assert_eq!(restart_code(Some(false), false), 20);
    }
}
