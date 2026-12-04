//! Spike S3: can PrtSc, Win+Shift+S and Win+Shift+R be taken with RegisterHotKey alone?
//!
//! Subcommands:
//!   probe          try each key once, report, unregister at once
//!   watch          hold the keys, log presses and resume / unlock / TaskbarCreated (no timers)
//!   measure [secs] start `watch` as a child, report its CPU time and private bytes over `secs`
//!   plan-takeover  print the registry changes of route (a) + the Print Screen setting
//!   apply-takeover make those changes (owner runs by hand), saving old values for undo
//!   undo-takeover  put the saved values back
//!   open-run       open the Run dialog the way mdcap would (Win+R replacement)
//!   open-search    open Search the way mdcap would (Win+S replacement)

use std::fs::OpenOptions;
use std::io::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Registry::*;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

struct Key {
    id: i32,
    name: &'static str,
    mods: HOT_KEY_MODIFIERS,
    vk: u32,
}

const KEYS: &[Key] = &[
    Key { id: 1, name: "PrtSc", mods: HOT_KEY_MODIFIERS(0), vk: VK_SNAPSHOT.0 as u32 },
    Key { id: 2, name: "Win+Shift+S", mods: HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_SHIFT.0), vk: b'S' as u32 },
    Key { id: 3, name: "Win+Shift+R", mods: HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_SHIFT.0), vk: b'R' as u32 },
    Key { id: 4, name: "Ctrl+Shift+PrtSc", mods: HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0), vk: VK_SNAPSHOT.0 as u32 },
    Key { id: 5, name: "Win+S", mods: MOD_WIN, vk: b'S' as u32 },
    Key { id: 6, name: "Win+R", mods: MOD_WIN, vk: b'R' as u32 },
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("probe") => probe(),
        Some("watch") => watch(),
        Some("measure") => measure(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(60)),
        Some("plan-takeover") => plan(),
        Some("apply-takeover") => apply(),
        Some("undo-takeover") => undo(),
        Some("open-run") => open_shell("shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}"),
        Some("open-search") => open_shell("shell:::{2559a1f8-21d7-11d4-bdaf-00c04f60b9f0}"),
        _ => {
            eprintln!("usage: s3-keys probe | watch | measure [secs] | plan-takeover | apply-takeover | undo-takeover | open-run | open-search");
            std::process::exit(2);
        }
    }
}

// ---------------------------------------------------------------- hotkeys

/// Register one key on `hwnd` (None = this thread). Ok, or the Win32 error text.
fn try_register(hwnd: Option<HWND>, k: &Key) -> Result<(), String> {
    unsafe { RegisterHotKey(hwnd, k.id, k.mods | MOD_NOREPEAT, k.vk) }
        .map_err(|e| format!("0x{:08X} {}", e.code().0 as u32, e.message()))
}

fn probe() {
    println!("probe: RegisterHotKey (MOD_NOREPEAT), unregistered at once");
    for k in KEYS {
        match try_register(None, k) {
            Ok(()) => {
                unsafe { UnregisterHotKey(None, k.id) }.ok();
                println!("  {:<18} OK (free)", k.name);
            }
            Err(e) => println!("  {:<18} REFUSED: {}", k.name, e),
        }
    }
}

// ---------------------------------------------------------------- watch

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

fn log(line: &str) {
    let t = unsafe { GetLocalTime() };
    let s = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}  {}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds, line
    );
    println!("{s}");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("s3-watch.log") {
        let _ = writeln!(f, "{s}");
    }
}

/// Drop every key we hold and take them again, logging each result.
fn reregister(hwnd: HWND, why: &str) {
    log(&format!("re-check after {why}:"));
    for k in KEYS {
        unsafe { UnregisterHotKey(Some(hwnd), k.id) }.ok();
        match try_register(Some(hwnd), k) {
            Ok(()) => log(&format!("  {:<18} held", k.name)),
            Err(e) => log(&format!("  {:<18} REFUSED: {e}", k.name)),
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            let name = KEYS.iter().find(|k| k.id as usize == wp.0).map_or("?", |k| k.name);
            log(&format!("HOTKEY {name}"));
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            match wp.0 as u32 {
                PBT_APMSUSPEND => log("power: suspend"),
                PBT_APMRESUMEAUTOMATIC => {
                    log("power: resume (automatic)");
                    reregister(hwnd, "resume");
                }
                PBT_APMRESUMESUSPEND => log("power: resume (user present)"),
                PBT_POWERSETTINGCHANGE => {}
                other => log(&format!("power: event {other:#x}")),
            }
            LRESULT(1)
        }
        WM_WTSSESSION_CHANGE => {
            let what = match wp.0 as u32 {
                WTS_SESSION_LOCK => "lock",
                WTS_SESSION_UNLOCK => "unlock",
                WTS_SESSION_LOGON => "logon",
                WTS_SESSION_LOGOFF => "logoff",
                WTS_CONSOLE_CONNECT => "console connect",
                WTS_CONSOLE_DISCONNECT => "console disconnect",
                WTS_REMOTE_CONNECT => "remote connect",
                WTS_REMOTE_DISCONNECT => "remote disconnect",
                _ => "other",
            };
            log(&format!("session: {what}"));
            if wp.0 as u32 == WTS_SESSION_UNLOCK {
                reregister(hwnd, "unlock");
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            log("TaskbarCreated (Explorer started again)");
            reregister(hwnd, "TaskbarCreated");
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// Session-change codes (WtsApi32.h); defined here so we need no extra feature.
const WTS_CONSOLE_CONNECT: u32 = 1;
const WTS_CONSOLE_DISCONNECT: u32 = 2;
const WTS_REMOTE_CONNECT: u32 = 3;
const WTS_REMOTE_DISCONNECT: u32 = 4;
const WTS_SESSION_LOGON: u32 = 5;
const WTS_SESSION_LOGOFF: u32 = 6;
const WTS_SESSION_LOCK: u32 = 7;
const WTS_SESSION_UNLOCK: u32 = 8;

fn watch() {
    unsafe {
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let hinst: HINSTANCE = GetModuleHandleW(None).expect("module").into();
        let class = w!("mdcap-s3-watch");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        // A top-level window that is never shown: message-only windows (HWND_MESSAGE) get no
        // broadcasts, and TaskbarCreated and WM_POWERBROADCAST are broadcasts.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), class, w!("mdcap S3 watch"), WS_OVERLAPPED,
            0, 0, 0, 0, None, None, Some(hinst), None,
        )
        .expect("CreateWindowExW");
        if let Err(e) = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) {
            log(&format!("WTSRegisterSessionNotification failed: {e}"));
        }
        log(&format!("watch started, pid {}; log also in s3-watch.log", std::process::id()));
        reregister(hwnd, "start");
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---------------------------------------------------------------- measure

fn measure(secs: u64) {
    let exe = std::env::current_exe().expect("exe");
    let mut child = std::process::Command::new(exe).arg("watch").spawn().expect("spawn watch");
    // Let it start and register before the first sample.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, child.id()) }.expect("OpenProcess");
    let (k0, u0) = cpu(h);
    let p0 = private_bytes(h);
    std::thread::sleep(std::time::Duration::from_secs(secs));
    let (k1, u1) = cpu(h);
    let p1 = private_bytes(h);
    let _ = child.kill();
    let _ = child.wait();
    unsafe { CloseHandle(h) }.ok();
    println!("measure over {secs} s idle (watch pid {}):", child.id());
    println!("  kernel time: {} -> {} (100 ns units), delta {}", k0, k1, k1 - k0);
    println!("  user time:   {} -> {} (100 ns units), delta {}", u0, u1, u1 - u0);
    println!("  private bytes: {} KiB -> {} KiB", p0.0 / 1024, p1.0 / 1024);
    println!("  working set:   {} KiB -> {} KiB", p0.1 / 1024, p1.1 / 1024);
}

fn cpu(h: HANDLE) -> (u64, u64) {
    let (mut c, mut e, mut k, mut u) = Default::default();
    unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) }.expect("GetProcessTimes");
    let f = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    (f(k), f(u))
}

fn private_bytes(h: HANDLE) -> (usize, usize) {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
    let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    unsafe { GetProcessMemoryInfo(h, &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, cb) }.expect("GetProcessMemoryInfo");
    (pmc.PrivateUsage, pmc.WorkingSetSize)
}

// ---------------------------------------------------------------- takeover (registry)

struct Change {
    key: &'static str,
    value: &'static str,
    new: Val,
    what: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
enum Val {
    Absent,
    Dword(u32),
    Sz(String),
}

const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
const KEYBOARD: &str = r"Control Panel\Keyboard";
const BACKUP: &str = "s3-takeover-backup.txt";

fn changes() -> Vec<Change> {
    vec![
        Change {
            key: ADVANCED,
            value: "DisabledHotkeys",
            new: Val::Sz("SR".into()),
            what: "Explorer stops handling Win+S and Win+R shortcuts (route a); takes effect when Explorer next starts",
        },
        Change {
            key: KEYBOARD,
            value: "PrintScreenKeyForSnippingEnabled",
            new: Val::Dword(0),
            what: "Print Screen no longer opens Snipping Tool (Settings > Accessibility > Keyboard); may need sign-out to take effect",
        },
    ]
}

fn read(key: &str, value: &str) -> Val {
    let (k, v) = (HSTRING::from(key), HSTRING::from(value));
    let mut ty = REG_VALUE_TYPE(0);
    let mut buf = [0u8; 1024];
    let mut cb = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_DWORD | RRF_RT_REG_SZ,
            Some(&mut ty), Some(buf.as_mut_ptr().cast()), Some(&mut cb))
    };
    if r != ERROR_SUCCESS {
        return Val::Absent;
    }
    if ty == REG_DWORD {
        Val::Dword(u32::from_le_bytes(buf[..4].try_into().unwrap()))
    } else {
        let w: Vec<u16> = buf[..cb as usize].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Val::Sz(String::from_utf16_lossy(&w).trim_end_matches('\0').to_string())
    }
}

fn write(key: &str, value: &str, v: &Val) -> Result<(), String> {
    let (k, n) = (HSTRING::from(key), HSTRING::from(value));
    let r = unsafe {
        match v {
            Val::Absent => {
                let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()));
                if r == ERROR_FILE_NOT_FOUND { ERROR_SUCCESS } else { r }
            }
            Val::Dword(d) => RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()),
                REG_DWORD.0, Some((d as *const u32).cast()), 4),
            Val::Sz(s) => {
                let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
                RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()),
                    REG_SZ.0, Some(w.as_ptr().cast()), (w.len() * 2) as u32)
            }
        }
    };
    if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("error {}", r.0)) }
}

fn show(v: &Val) -> String {
    match v {
        Val::Absent => "absent".into(),
        Val::Dword(d) => format!("REG_DWORD {d}"),
        Val::Sz(s) => format!("REG_SZ \"{s}\""),
    }
}

fn plan() {
    println!("plan-takeover: nothing is changed by this command.\n");
    println!("apply-takeover would change, under HKEY_CURRENT_USER only:");
    for c in changes() {
        println!("  {}\\{}", c.key, c.value);
        println!("    now: {}   ->   new: {}", show(&read(c.key, c.value)), show(&c.new));
        println!("    effect: {}", c.what);
    }
    println!("\nThe current values are saved first to .\\{BACKUP}; `undo-takeover` restores them");
    println!("(deleting a value that was absent before). Restart Explorer after apply and after undo:");
    println!("  Task Manager > Windows Explorer > Restart, or sign out and in.");
    println!("Undo by hand, if the backup file is lost (these are the Windows defaults):");
    println!("  reg delete \"HKCU\\{ADVANCED}\" /v DisabledHotkeys /f");
    println!("  reg delete \"HKCU\\{KEYBOARD}\" /v PrintScreenKeyForSnippingEnabled /f");
}

fn apply() {
    if std::path::Path::new(BACKUP).exists() {
        eprintln!("{BACKUP} already exists: run undo-takeover first (refusing to overwrite the saved values).");
        std::process::exit(1);
    }
    let mut saved = String::new();
    for c in changes() {
        let old = read(c.key, c.value);
        saved += &format!("{}\t{}\t{}\n", c.key, c.value, match &old {
            Val::Absent => "absent".to_string(),
            Val::Dword(d) => format!("dword:{d}"),
            Val::Sz(s) => format!("sz:{s}"),
        });
    }
    std::fs::write(BACKUP, &saved).expect("write backup");
    println!("saved previous values to {BACKUP}:\n{saved}");
    for c in changes() {
        match write(c.key, c.value, &c.new) {
            Ok(()) => println!("set HKCU\\{}\\{} = {}", c.key, c.value, show(&c.new)),
            Err(e) => println!("FAILED HKCU\\{}\\{}: {e}", c.key, c.value),
        }
    }
    println!("\nNow restart Explorer (Task Manager > Windows Explorer > Restart), then run `probe`.");
}

fn undo() {
    let text = match std::fs::read_to_string(BACKUP) {
        Ok(t) => t,
        Err(_) => {
            eprintln!("no {BACKUP} here; see plan-takeover for the manual undo.");
            std::process::exit(1);
        }
    };
    let mut all_ok = true;
    for line in text.lines() {
        let mut p = line.splitn(3, '\t');
        let (Some(key), Some(value), Some(v)) = (p.next(), p.next(), p.next()) else { continue };
        let val = if v == "absent" {
            Val::Absent
        } else if let Some(d) = v.strip_prefix("dword:") {
            Val::Dword(d.parse().expect("dword"))
        } else {
            Val::Sz(v.strip_prefix("sz:").unwrap_or(v).to_string())
        };
        match write(key, value, &val) {
            Ok(()) => println!("restored HKCU\\{key}\\{value} = {}", show(&val)),
            Err(e) => {
                all_ok = false;
                println!("FAILED HKCU\\{key}\\{value}: {e}")
            }
        }
    }
    if all_ok {
        let _ = std::fs::remove_file(BACKUP);
        println!("\nRestored. Restart Explorer (or sign out and in) for it to take effect.");
    }
}

// ---------------------------------------------------------------- give back Win+R / Win+S

fn open_shell(target: &str) {
    let t = HSTRING::from(target);
    let r = unsafe { ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(t.as_ptr()), None, SW_SHOWNORMAL) };
    println!("ShellExecute explorer.exe {target} -> {}", r.0 as isize);
}
