//! The system's edge: everything that calls Windows.
//!
//! The pure modules decide; these carry it out. [`resident`] is the program itself (the hidden
//! window, the tray icon, the hotkeys, the notifications and the wait loop), [`child`] starts and
//! talks to the capture child, [`log`] writes the log file, [`single`] keeps one resident per
//! session and forwards requests to it, [`registry`] applies and undoes the key takeover, and
//! [`selftest`] drives a resident with the fake child. This module has the small helpers they
//! share: owned handles, wide strings, the paths, the clocks, and the process measurements.

pub mod child;
pub mod cleanup;
pub mod log;
pub mod maintenance;
pub mod pins;
pub mod recording;
pub mod recovery;
pub mod registry;
pub mod resident;
pub mod selftest;
mod settings;
mod shutdown;
pub mod single;
pub mod update;

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::System::Threading::GetProcessTimes;

use crate::logline::Stamp;

/// A kernel handle closed when dropped.
#[derive(Debug)]
pub struct Owned(pub HANDLE);

impl Owned {
    /// The raw handle, still owned by `self`.
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: the handle was returned by the system to this owner and is closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// `text` as a zero-terminated UTF-16 string.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub use settings::{
    Profile, STUCK as WINDOWS_STUCK, SetReport, Which, apply as apply_windows_setting,
    inspect_profile,
};

/// Whether this profile shows any trace of earlier mdcap use, looked for before this process
/// creates anything. Only a profile with none gets the choices of a new installation
/// ([`mdcap_settings::Store::initialize_fresh_install`]); when the question cannot be
/// answered the answer is yes.
///
/// Earlier use is: anything in `%LOCALAPPDATA%\mdcap` but the installer's own lock file (a
/// library, a log, a takeover backup), anything in `%APPDATA%\mdcap` (a key table), or a
/// `Run` value named mdcap (the old installer's).
pub fn prior_state() -> bool {
    let holds_more = |dir: PathBuf, allowed: &[&str]| match std::fs::read_dir(&dir) {
        Ok(mut entries) => entries.any(|entry| {
            entry.map_or(true, |entry| {
                !allowed.iter().any(|name| entry.file_name() == *name)
            })
        }),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    holds_more(env_dir("LOCALAPPDATA").join("mdcap"), &["setup.lock"])
        || holds_more(env_dir("APPDATA").join("mdcap"), &[])
        || !matches!(
            registry::read(crate::startup::KEY, crate::startup::NAME),
            Ok(crate::takeover::Val::Absent)
        )
}

/// A folder from an environment variable, or the current folder when it is not set.
fn env_dir(name: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `%APPDATA%\mdcap\keys.txt`.
pub fn default_keys() -> PathBuf {
    env_dir("APPDATA").join("mdcap").join("keys.txt")
}

/// Start a settings load on a worker so the message thread never waits on a writer's mutex.
pub fn reload_settings_for_resident(
    store: &mdcap_settings::Store,
) -> std::io::Result<mdcap_settings::Reload> {
    store.begin_reload()
}

/// `%LOCALAPPDATA%\mdcap\log\resident.log`.
pub fn default_log() -> PathBuf {
    env_dir("LOCALAPPDATA")
        .join("mdcap")
        .join("log")
        .join("resident.log")
}

/// `%LOCALAPPDATA%\mdcap\takeover-backup.txt`.
pub fn backup_path() -> PathBuf {
    env_dir("LOCALAPPDATA")
        .join("mdcap")
        .join("takeover-backup.txt")
}

/// `mdcap-app.exe` beside this executable.
pub fn default_app() -> PathBuf {
    std::env::current_exe()
        .map(|p| p.with_file_name("mdcap-app.exe"))
        .unwrap_or_else(|_| PathBuf::from("mdcap-app.exe"))
}

/// Milliseconds since the system started; only goes forward.
pub fn now_ms() -> u64 {
    // SAFETY: no arguments; reads a counter.
    unsafe { GetTickCount64() }
}

/// The performance counter now.
pub fn qpc() -> u64 {
    let mut value = 0i64;
    // SAFETY: writes one i64 we own; cannot fail on Windows XP and later.
    unsafe {
        let _ = QueryPerformanceCounter(&mut value);
    }
    value.max(0) as u64
}

/// The performance counter's ticks per second.
pub fn qpc_frequency() -> u64 {
    let mut value = 0i64;
    // SAFETY: writes one i64 we own.
    unsafe {
        let _ = QueryPerformanceFrequency(&mut value);
    }
    value.max(1) as u64
}

/// The local time now, for the log.
pub fn local_stamp() -> Stamp {
    // SAFETY: no arguments; returns a value.
    let t = unsafe { GetLocalTime() };
    Stamp {
        year: t.wYear,
        month: t.wMonth,
        day: t.wDay,
        hour: t.wHour,
        minute: t.wMinute,
        second: t.wSecond,
        milli: t.wMilliseconds,
    }
}

/// A process's private bytes and working set, or zeros when they cannot be read.
pub fn memory(process: HANDLE) -> (u64, u64) {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
    let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the structure is ours and its size is passed; the EX form extends the plain one.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            process,
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            cb,
        )
    };
    if ok.as_bool() {
        (pmc.PrivateUsage as u64, pmc.WorkingSetSize as u64)
    } else {
        (0, 0)
    }
}

/// A process's processor time, kernel plus user, in 100-nanosecond units; `None` when it cannot
/// be read.
pub fn cpu_100ns(process: HANDLE) -> Option<u64> {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: four FILETIMEs we own.
    unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u) }.ok()?;
    let f = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Some(f(k) + f(u))
}

/// Attach to the console of the program that started us, when we have no standard output, so
/// the commands that print can be read in a terminal.
fn console() {
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    // SAFETY: reads a standard handle and, without one, attaches to the parent's console.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or_default();
        if out.is_invalid() || out.0.is_null() {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// The whole program: read the arguments and do what they ask; the exit code.
pub fn entry<I: IntoIterator<Item = String>>(args: I) -> i32 {
    use crate::args::{Command, Request, names, parse};
    let (command, options) = match parse(args) {
        Ok(p) => p,
        Err(e) => {
            console();
            eprintln!("mdcap: {e}");
            return 2;
        }
    };
    let (mutex, title) = names(options.instance.as_deref());
    if options.wait {
        return shutdown::for_setup(&title, options.setup_exe.as_deref().map(Path::new));
    }
    match command {
        Command::ConfigureStartup(enabled) => {
            console();
            // The installer runs this before anything else of mdcap has run. On a profile
            // never used it writes the new installation's choices with this answer among
            // them; on any other it records this one answer and decides nothing else.
            let prior = prior_state();
            if let Err(error) = mdcap_settings::Store::per_user()
                .and_then(|store| store.initialize_fresh_install(prior, Some(enabled)))
            {
                eprintln!("Could not save the startup choice: {error}");
                return 1;
            }
            match settings::decide(Which::Startup, enabled)
                .and_then(|report| settings::console_lines(Which::Startup, report))
            {
                Ok(_) => 0,
                Err(error) => {
                    eprintln!("Could not apply the startup choice: {error}");
                    1
                }
            }
        }
        Command::Selftest => {
            console();
            selftest::run()
        }
        Command::Takeover | Command::Restore => {
            console();
            let gate = match options.setup_gate {
                Some((pid, handle)) => maintenance::restore_gate(pid, handle),
                None => maintenance::launch(),
            };
            let _gate = match gate {
                Ok(gate) => gate,
                Err(error) => {
                    eprintln!(
                        "mdcap could not lock the Windows key settings for maintenance: {error}"
                    );
                    return 1;
                }
            };
            let enabled = command == Command::Takeover;
            let result = if options.setup_gate.is_some() {
                settings::uninstall_windows_settings()
            } else if options.instance.is_none() {
                settings::decide(Which::Takeover, enabled)
                    .and_then(|report| settings::console_lines(Which::Takeover, report))
            } else {
                settings::explicit(Which::Takeover, enabled)
                    .and_then(|report| settings::console_lines(Which::Takeover, report))
            };
            print_result(
                result,
                "Restart Explorer (or sign out and in) for this to take effect.",
            )
        }
        Command::Send(request) => {
            // A command only opens the mutex; it never creates it, so it cannot keep a resident
            // that is starting at this moment from becoming the one.
            if !single::running(&mutex) {
                console();
                eprintln!("mdcap: not running");
                return 1;
            }
            let request = match request {
                Request::Status(path) => Request::Status(absolute(&path)),
                other => other,
            };
            if let Request::Status(path) = &request {
                let _ = std::fs::remove_file(path);
            }
            let answered =
                single::find(&title, 2_000).is_some_and(|hwnd| single::send(hwnd, &request));
            // The resident accepts a request at once and serves it from its loop; a status file
            // is waited for so that it exists when this command returns.
            let served = match &request {
                Request::Status(path) => answered && wait_for_file(Path::new(path), 5_000),
                _ => answered,
            };
            if served {
                0
            } else {
                console();
                if matches!(request, Request::Quit) {
                    eprintln!(
                        "mdcap: could not quit safely; finish any capture, recording or recovery and retry"
                    );
                } else {
                    eprintln!("mdcap: the running mdcap did not answer");
                }
                1
            }
        }
        Command::Run => match single::claim(&mutex) {
            Ok(Some(_held)) => {
                let _launch = match maintenance::launch() {
                    Ok(lock) => lock,
                    Err(error) => {
                        console();
                        eprintln!(
                            "mdcap cannot start during setup or while its launch gate is unavailable: {error}"
                        );
                        return 1;
                    }
                };
                if options.instance.is_none() {
                    maintenance::clear_current_restart();
                }
                resident::Resident::run(resident::Config {
                    keys_given: options.keys.is_some(),
                    keys: options
                        .keys
                        .map(|p| PathBuf::from(absolute(&p)))
                        .unwrap_or_else(default_keys),
                    app: options
                        .app
                        .map(|p| PathBuf::from(absolute(&p)))
                        .unwrap_or_else(default_app),
                    log: options
                        .log
                        .map(|p| PathBuf::from(absolute(&p)))
                        .unwrap_or_else(default_log),
                    title,
                    instance: options.instance,
                    recovery_library: options.library.map(|path| PathBuf::from(absolute(&path))),
                })
            }
            Ok(None) => match single::find(&title, 2_000) {
                Some(hwnd) if single::send(hwnd, &Request::Menu) => 0,
                _ => 1,
            },
            Err(_) => 1,
        },
    }
}

/// `path` made absolute against this process's current folder, so the resident (whose current
/// folder may differ) reads and writes the file the user meant.
pub fn absolute(path: &str) -> String {
    std::path::absolute(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| String::from(path))
}

/// Wait up to `ms` for a file to exist.
fn wait_for_file(path: &Path, ms: u64) -> bool {
    let until = now_ms() + ms;
    while !path.exists() {
        if now_ms() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

fn print_result(result: Result<Vec<String>, String>, after: &str) -> i32 {
    match result {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            println!("{after}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_status_path_is_made_absolute_in_the_sender() {
        let p = absolute("status.txt");
        assert!(Path::new(&p).is_absolute(), "{p}");
        assert!(p.ends_with("status.txt"));
        assert_eq!(absolute(r"C:\x\s.txt"), r"C:\x\s.txt");
    }
}
