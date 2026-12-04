use std::{
    io::Write,
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WAIT_FAILED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::{Performance::*, Threading::*};
use windows::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
use windows::core::{Error, PCWSTR};

use crate::tray_probe;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CAPTURE: i32 = 1;

#[derive(Clone, Copy)]
struct Qpc(i64);
impl Qpc {
    unsafe fn new() -> Result<Self> {
        let mut frequency = 0;
        QueryPerformanceFrequency(&mut frequency)?;
        Ok(Self(frequency))
    }
    fn now(self) -> i64 {
        let mut value = 0;
        unsafe {
            QueryPerformanceCounter(&mut value).expect("QueryPerformanceCounter");
        }
        value
    }
    fn since(self, start: i64) -> i64 {
        self.now() - start
    }
    fn ms(self, delta: i64) -> f64 {
        delta as f64 * 1000.0 / self.0 as f64
    }
}

struct ThreadHotkey;
impl ThreadHotkey {
    unsafe fn register() -> Result<Self> {
        RegisterHotKey(
            None,
            CAPTURE,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
            u32::from(VK_F9.0),
        )?;
        Ok(Self)
    }
}
impl Drop for ThreadHotkey {
    fn drop(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(None, CAPTURE);
        }
    }
}

unsafe fn post_hotkey(clock: Qpc) -> Result<i64> {
    PostThreadMessageW(
        GetCurrentThreadId(),
        WM_HOTKEY,
        WPARAM(CAPTURE as usize),
        LPARAM(0),
    )?;
    wait_hotkey(clock)?.ok_or_else(|| "resident message loop stopped during benchmark".into())
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Standby {
    child: Child,
    ready: Event,
}

fn child_handle(child: &Child) -> HANDLE {
    HANDLE(child.as_raw_handle())
}

fn command(exe: &Path, cfg: &str, automatic: bool) -> Command {
    let mut command = Command::new(exe);
    command
        .arg("--r3-capture-child")
        .arg(cfg)
        .arg(if automatic { "auto" } else { "interactive" })
        .creation_flags(CREATE_NO_WINDOW.0);
    command
}

unsafe fn spawn(clock: Qpc, exe: &Path, cfg: &str, automatic: bool) -> Result<Standby> {
    let name = format!(
        r"Local\mdcap-s1-ready-{}-{}",
        std::process::id(),
        clock.now()
    );
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    let ready = Event(CreateEventW(None, true, false, PCWSTR(wide.as_ptr()))?);
    let child = command(exe, cfg, automatic)
        .arg("pipe")
        .arg(name)
        .stdin(Stdio::piped())
        .spawn()?;
    Ok(Standby { child, ready })
}

unsafe fn ready(slot: &Standby, timeout: u32) -> Result<bool> {
    let handles = [slot.ready.0, child_handle(&slot.child)];
    let result = WaitForMultipleObjects(&handles, false, timeout);
    if result == WAIT_FAILED {
        return Err(Error::from_thread().into());
    }
    Ok(result == WAIT_OBJECT_0)
}

unsafe fn dispatch(
    exe: &Path,
    cfg: &str,
    automatic: bool,
    stamp: i64,
    slot: Option<Standby>,
) -> Result<Child> {
    if let Some(mut slot) = slot {
        if ready(&slot, 0)? {
            let mut pipe = slot.child.stdin.take().ok_or("standby pipe missing")?;
            match pipe.write_all(&stamp.to_le_bytes()) {
                Ok(()) => return Ok(slot.child),
                Err(error) => eprintln!("standby pipe write failed: {error}"),
            }
        }
        // Closing the pipe tells an unclaimed or failed standby to exit as soon as it starts.
        drop(slot.child.stdin.take());
    }
    println!("STANDBY route=fallback");
    Ok(command(exe, cfg, automatic)
        .arg("start")
        .arg(stamp.to_string())
        .spawn()?)
}

pub unsafe fn resident(exe: &Path, args: &[String], with_tray: bool) -> Result<()> {
    let clock = Qpc::new()?;
    let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
    let benchmark = args[0] == "--r3-standby";
    let n = if benchmark {
        args.get(1)
            .map(|n| n.parse::<usize>())
            .transpose()?
            .unwrap_or(10)
    } else {
        0
    };
    let cfg = args
        .get(if benchmark { 2 } else { 1 })
        .map_or("plane", String::as_str);
    let tray = if with_tray {
        Some(tray_probe::own()?)
    } else {
        None
    };
    let _hotkey = if tray.is_none() {
        Some(ThreadHotkey::register()?)
    } else {
        None
    };
    let mut slot = Some(spawn(clock, exe, cfg, benchmark)?);
    if benchmark {
        let standby = slot.as_ref().unwrap();
        if !ready(standby, 2000)? {
            return Err("first standby failed to start".into());
        }
        if !args.iter().any(|arg| arg == "--skip-idle") {
            let own = GetCurrentProcess();
            let child = child_handle(&standby.child);
            let timeline = Instant::now();
            let before_own = tray_probe::cpu(own)?;
            let before_child = tray_probe::cpu(child)?;
            thread::sleep(Duration::from_secs(30));
            for (label, handle) in [("resident", own), ("standby", child)] {
                let (private, working) = tray_probe::memory(handle)?;
                println!("STANDBY_IDLE {label} private={private} ws={working}");
            }
            thread::sleep(Duration::from_secs(60).saturating_sub(timeline.elapsed()));
            println!(
                "STANDBY_CPU wall_s={:.3} resident_ms={:.4} standby_ms={:.4}",
                timeline.elapsed().as_secs_f64(),
                (tray_probe::cpu(own)? - before_own) as f64 / 10000.0,
                (tray_probe::cpu(child)? - before_child) as f64 / 10000.0
            );
        }
        for _ in 0..n {
            let stamp = post_hotkey(clock)?;
            let mut active = dispatch(exe, cfg, true, stamp, slot.take())?;
            wait_child(&mut active)?;
            let closed = clock.now();
            let next = spawn(clock, exe, cfg, true)?;
            if !ready(&next, 2000)? {
                return Err("replacement standby failed to start".into());
            }
            println!("STANDBY_GAP ms={:.2}", clock.ms(clock.since(closed)));
            slot = Some(next);
            thread::sleep(Duration::from_millis(70));
        }
        // Deliver three hotkeys at the start of the replacement gap and exercise the normal branch.
        drop(slot.take());
        let fallbacks = if args.iter().any(|arg| arg == "--skip-idle") {
            1
        } else {
            3
        };
        for _ in 0..fallbacks {
            let stamp = post_hotkey(clock)?;
            let mut active = dispatch(exe, cfg, true, stamp, None)?;
            wait_child(&mut active)?;
            thread::sleep(Duration::from_millis(70));
        }
        return Ok(());
    }
    while let Some(stamp) = wait_hotkey(clock)? {
        let mut active = dispatch(exe, cfg, false, stamp, slot.take())?;
        if let Err(error) = wait_child(&mut active) {
            eprintln!("capture child: {error}");
        }
        slot = Some(spawn(clock, exe, cfg, false)?);
    }
    Ok(())
}

unsafe fn wait_child(child: &mut Child) -> Result<()> {
    let handles = [child_handle(child)];
    loop {
        let wait =
            MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        if wait == WAIT_FAILED {
            return Err(Error::from_thread().into());
        }
        if wait == WAIT_OBJECT_0 {
            break;
        }
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message != WM_HOTKEY {
                DispatchMessageW(&msg);
            }
        }
    }
    if !child.wait()?.success() {
        return Err("capture child exited with an error".into());
    }
    Ok(())
}

unsafe fn wait_hotkey(clock: Qpc) -> Result<Option<i64>> {
    let mut msg = MSG::default();
    loop {
        let status = GetMessageW(&mut msg, None, 0, 0).0;
        let stamp = clock.now();
        if status < 0 {
            return Err(Error::from_thread().into());
        }
        if status == 0 {
            return Ok(None);
        }
        if msg.message == WM_HOTKEY && msg.wParam.0 == CAPTURE as usize {
            return Ok(Some(stamp));
        }
        DispatchMessageW(&msg);
    }
}
