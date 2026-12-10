//! Per-user process check used by Setup and Uninstall. Only the resident in this
//! session can receive the request. Every mdcap process of this account must exit.

use std::{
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
/// Add 10 if the local resident acknowledged quit.
pub(super) fn for_setup(title: &str) -> i32 {
    match quit_and_wait(title) {
        Ok((acknowledged, still_running)) => i32::from(acknowledged) * 10 + i32::from(still_running),
        Err((acknowledged, error)) => {
            super::console();
            eprintln!("mdcap: {error}");
            2 + i32::from(acknowledged) * 10
        }
    }
}

fn quit_and_wait(title: &str) -> Result<(bool, bool), (bool, String)> {
    let until = Instant::now() + Duration::from_secs(12);
    let mut state = running().map_err(|error| (false, error))?;
    let acknowledged = if !state.local_residents.is_empty()
        && let Some(hwnd) = single::find(title, 2_000)
        && state.local_residents.contains(&single::window_pid(hwnd))
    {
        single::send(hwnd, &Request::Quit)
    } else {
        false
    };
    while state.any {
        if Instant::now() >= until {
            return Ok((acknowledged, true));
        }
        thread::sleep(Duration::from_millis(200));
        state = running().map_err(|error| (acknowledged, error))?;
    }
    Ok((acknowledged, false))
}
