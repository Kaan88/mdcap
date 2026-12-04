use std::{
    collections::{BTreeMap, BTreeSet},
    mem::size_of,
    os::windows::process::CommandExt,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::RECT;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HMODULE};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::Graphics::{Direct3D::*, Direct3D11::*, Dwm::DwmFlush};
use windows::Win32::System::{
    LibraryLoader::LoadLibraryW, Memory::*, Performance::*, ProcessStatus::*, Threading::*,
};
use windows::Win32::UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
use windows::core::PCWSTR;

use crate::{
    App, CAPTURE, CAPTURE_MODS, Clock, ENTER, ESC, FULL, Hotkey, LIVE, Result, Selection, Timings,
    capture::{Capture, half_to_float, srgb},
    gdi::{self, Dib, Method, View},
    height,
    overlay::{self, Overlay},
    post_capture, save_png, width,
};

pub unsafe fn entry(args: Vec<String>) -> Result<()> {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
    overlay::register_class()?;
    let mut msg = MSG::default();
    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    let clock = Clock::new()?;
    match args[0].as_str() {
        "--r2-memory" | "--r2-memory-fixed" => {
            let _hotkey = Hotkey::register(CAPTURE, CAPTURE_MODS, "Ctrl+Alt+F9", VK_F9)?;
            let trimmed = args[0] == "--r2-memory-fixed";
            memory_trial(
                clock,
                if trimmed {
                    None
                } else {
                    dwm_handle(args.get(1))
                },
                trimmed,
            )
        }
        "--r2-state" => {
            let _hotkey = Hotkey::register(CAPTURE, CAPTURE_MODS, "Ctrl+Alt+F9", VK_F9)?;
            state_trial(
                clock,
                args.get(1).ok_or("missing state")?,
                dwm_handle(args.get(2)),
            )
        }
        "--r2-device" => device_trial(
            clock,
            args.get(1).ok_or("missing device variant")?,
            args.get(2),
        ),
        "--r2-isolate" => isolate(clock, args.get(1).ok_or("missing isolate stage")?),
        "--r2-dwm" => dwm_trial(
            clock,
            args.get(1).ok_or("missing DWM variant")?,
            args.get(2).ok_or("missing DWM process ID")?.parse()?,
        ),
        "--r2-gdi" => {
            gdi::register()?;
            gdi_trial(clock, args.get(1).ok_or("missing GDI method")?)
        }
        "--gdi" => {
            gdi::register()?;
            let method = Method::parse(args.get(1).map_or("paint", String::as_str))?;
            let _hotkey = Hotkey::register(CAPTURE, CAPTURE_MODS, "Ctrl+Alt+F9", VK_F9)?;
            loop {
                let start = wait_capture(clock)?;
                if let Err(error) = gdi_session(clock, start, method, false, false) {
                    eprintln!("GDI capture: {error}");
                }
            }
        }
        "--r2-colour" => {
            gdi::register()?;
            colour_trial(clock, args.get(1).map_or("paint", String::as_str))
        }
        "--r2-mask" => {
            gdi::register()?;
            mask_trial(clock)
        }
        "--r2-child-bench" | "--resident-child" => {
            let hybrid = parse_child_kind(args.get(1))?;
            resident(clock, hybrid, args[0] == "--r2-child-bench")
        }
        "--r2-child-idle" => {
            let _hotkey = Hotkey::register(CAPTURE, CAPTURE_MODS, "Ctrl+Alt+F9", VK_F9)?;
            idle("resident-without-child", None)
        }
        "--child" => {
            let hybrid = args.iter().any(|arg| arg == "--gdi-first");
            let automatic = args.iter().any(|arg| arg == "--automatic");
            let start = args
                .iter()
                .find_map(|arg| arg.strip_prefix("--started="))
                .map(str::parse)
                .transpose()?
                .unwrap_or_else(|| clock.now());
            if hybrid {
                gdi::register()?;
                gdi_session(clock, start, Method::Paint, automatic, true)
            } else {
                d3d_child(clock, start, automatic)
            }
        }
        _ => Err("unknown round-two mode".into()),
    }
}

pub unsafe fn memory(label: &str) -> Result<(usize, usize)> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb).ok()?;
    println!(
        "MEM {label} private={} ws={}",
        counters.PrivateUsage, counters.WorkingSetSize
    );
    Ok((counters.PrivateUsage, counters.WorkingSetSize))
}

struct Process(HANDLE);
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

unsafe fn dwm_handle(pid: Option<&String>) -> Option<Process> {
    let pid = pid.and_then(|pid| pid.parse().ok());
    match pid.map(|pid| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)) {
        Some(Ok(handle)) => Some(Process(handle)),
        Some(Err(error)) => {
            eprintln!("DWM CPU unavailable: {error}");
            None
        }
        None => {
            eprintln!("DWM CPU unavailable: no PID in this session");
            None
        }
    }
}

unsafe fn cpu(process: HANDLE) -> Result<u64> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user)?;
    let filetime = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    Ok(filetime(kernel) + filetime(user))
}

struct DwmCounters {
    query: PDH_HQUERY,
    cpu: PDH_HCOUNTER,
    pid: PDH_HCOUNTER,
}

impl Drop for DwmCounters {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

impl DwmCounters {
    unsafe fn new(pid: i64) -> Result<Self> {
        let mut query = PDH_HQUERY::default();
        pdh(PdhOpenQueryW(None, 0, &mut query))?;
        let mut counters = Self {
            query,
            cpu: PDH_HCOUNTER::default(),
            pid: PDH_HCOUNTER::default(),
        };
        for index in 0..8 {
            let instance = if index == 0 {
                String::from("dwm")
            } else {
                format!("dwm#{index}")
            };
            let path: Vec<u16> = format!(r"\Process({instance})\ID Process")
                .encode_utf16()
                .chain([0])
                .collect();
            if PdhAddEnglishCounterW(query, PCWSTR(path.as_ptr()), 0, &mut counters.pid) != 0 {
                continue;
            }
            pdh(PdhCollectQueryData(query))?;
            if Self::read(counters.pid).ok() != Some(pid) {
                continue;
            }
            let path: Vec<u16> = format!(r"\Process({instance})\% Processor Time")
                .encode_utf16()
                .chain([0])
                .collect();
            pdh(PdhAddEnglishCounterW(
                query,
                PCWSTR(path.as_ptr()),
                0,
                &mut counters.cpu,
            ))?;
            return Ok(counters);
        }
        Err(format!("PDH could not match DWM session PID {pid}").into())
    }

    unsafe fn read(counter: PDH_HCOUNTER) -> Result<i64> {
        let mut raw = PDH_RAW_COUNTER::default();
        pdh(PdhGetRawCounterValue(counter, None, &mut raw))?;
        if raw.CStatus > 1 {
            pdh(raw.CStatus)?;
        }
        Ok(raw.FirstValue)
    }

    unsafe fn sample(&self, pid: i64) -> Result<i64> {
        pdh(PdhCollectQueryData(self.query))?;
        if Self::read(self.pid)? != pid {
            return Err("DWM PID changed during PDH sampling".into());
        }
        Self::read(self.cpu)
    }
}

fn pdh(code: u32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("PDH status 0x{code:08x}").into())
    }
}

unsafe fn dwm_trial(clock: Clock, variant: &str, pid: i64) -> Result<()> {
    let capture = match variant {
        "none" => None,
        "duplicate" => Some(Capture::open(clock, &mut Timings::default())?),
        _ => return Err("expected none or duplicate".into()),
    };
    let counters = DwmCounters::new(pid)?;
    let start = Instant::now();
    let before = counters.sample(pid)?;
    wait_until(start, 60);
    let after = counters.sample(pid)?;
    println!(
        "DWM {variant} pid={pid} wall_s={:.3} cpu_ms={:.4}",
        start.elapsed().as_secs_f64(),
        (after - before) as f64 / 10000.0
    );
    if let Some(capture) = capture {
        capture.release();
    }
    Ok(())
}

unsafe fn idle(label: &str, dwm: Option<&Process>) -> Result<()> {
    let own = GetCurrentProcess();
    let dwm_cpu = || {
        dwm.and_then(|dwm| match cpu(dwm.0) {
            Ok(ticks) => Some(ticks),
            Err(error) => {
                eprintln!("DWM GetProcessTimes: {error}");
                None
            }
        })
    };
    let start = Instant::now();
    let own_start = cpu(own)?;
    let dwm_start = dwm_cpu();
    wait_until(start, 30);
    memory(&format!("{label}-idle30"))?;
    wait_until(start, 60);
    let own_end = cpu(own)?;
    let dwm_end = dwm_cpu();
    println!(
        "CPU {label} wall_s={:.3} own_ms={:.4} dwm_ms={}",
        start.elapsed().as_secs_f64(),
        (own_end - own_start) as f64 / 10000.0,
        dwm_start
            .zip(dwm_end)
            .map(|(a, b)| format!("{:.4}", (b - a) as f64 / 10000.0))
            .unwrap_or_else(|| "unavailable".into())
    );
    Ok(())
}

fn wait_until(start: Instant, seconds: u64) {
    thread::sleep(Duration::from_secs(seconds).saturating_sub(start.elapsed()));
}

pub unsafe fn hotkey_stamp(clock: Clock) -> Result<i64> {
    post_capture()?;
    let mut msg = MSG::default();
    loop {
        let status = GetMessageW(&mut msg, None, 0, 0).0;
        let received = clock.now();
        if status <= 0 {
            return Err("message loop exited during benchmark".into());
        }
        if msg.message == WM_HOTKEY && msg.wParam.0 == CAPTURE as usize {
            return Ok(received);
        }
        DispatchMessageW(&msg);
    }
}

fn dwell(clock: Clock, shown: i64, duration_ms: i64) {
    let left = (shown + clock.ticks(duration_ms) - clock.now()).max(0);
    thread::sleep(Duration::from_secs_f64(clock.ms(left) / 1000.0));
}

unsafe fn sample(
    clock: Clock,
    state: &mut Option<Capture>,
    hidden: &mut Option<Overlay>,
    label: &str,
) -> Result<()> {
    let start = hotkey_stamp(clock)?;
    let foreground = GetForegroundWindow();
    let events = overlay::activations();
    let mut timing = Timings {
        start,
        ..Default::default()
    };
    let mut fresh;
    let capture = if let Some(state) = state {
        state
    } else {
        fresh = Capture::devices(
            clock,
            &mut timing,
            D3D_FEATURE_LEVEL_11_0,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        )?;
        &mut fresh
    };
    capture.duplicate(clock, &mut timing)?;
    let frames = capture.freeze(clock, &mut timing, false, 0)?;
    let mut temporary;
    let overlay = if let Some(hidden) = hidden {
        hidden
    } else {
        temporary = Overlay::prepare(capture, clock, &mut timing)?;
        &mut temporary
    };
    overlay.present(capture, clock, &mut timing)?;
    let shown = GetForegroundWindow();
    dwell(clock, overlay.shown, 170);
    overlay.hide();
    let duration = clock.ms(clock.since(overlay.shown));
    if label != "windows" {
        overlay.detach()?;
    }
    capture.discard(label == "device");
    timing.print(clock, label);
    println!(
        "FRAME {label} flags={:?} dwell_ms={duration:.2} same_foreground={} activate_events={}",
        frames
            .iter()
            .map(|frame| frame.protected)
            .collect::<Vec<_>>(),
        !foreground.0.is_null() && foreground == shown && foreground == GetForegroundWindow(),
        overlay::activations() - events
    );
    Ok(())
}

unsafe fn state_trial(clock: Clock, state: &str, dwm: Option<Process>) -> Result<()> {
    if !matches!(state, "device" | "duplicate" | "windows") {
        return Err("invalid warm state".into());
    }
    memory("process-start")?;
    let mut setup = Timings::default();
    let mut capture = Capture::devices(
        clock,
        &mut setup,
        D3D_FEATURE_LEVEL_11_0,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    )?;
    if state != "device" {
        capture.duplicate(clock, &mut setup)?;
    }
    let mut hidden = if state == "windows" {
        Some(Overlay::prepare(&capture, clock, &mut setup)?)
    } else {
        None
    };
    let mut capture = Some(capture);
    memory(&format!("{state}-before-first-capture"))?;
    idle(state, dwm.as_ref())?;
    for _ in 0..3 {
        if let Err(error) = sample(clock, &mut capture, &mut hidden, state) {
            eprintln!("FAIL {state}: {error}");
        }
        memory(&format!("{state}-after-capture"))?;
        thread::sleep(Duration::from_millis(250));
    }
    thread::sleep(Duration::from_secs(30));
    memory(&format!("{state}-after-captures-idle30"))?;
    if let Some(hidden) = hidden {
        hidden.detach()?;
    }
    capture.unwrap().release();
    Ok(())
}

unsafe fn memory_trial(clock: Clock, dwm: Option<Process>, trimmed: bool) -> Result<()> {
    let take_sample = || {
        if !trimmed {
            return sample(clock, &mut None, &mut None, "cold");
        }
        let mut app = App {
            clock,
            warm: false,
            capture: None,
            active: None,
            last_hide: 0,
        };
        app.open(hotkey_stamp(clock)?, false)?;
        dwell(clock, app.active.as_ref().unwrap().overlay.shown, 170);
        app.close(false)?;
        Ok(())
    };
    let before = modules()?;
    memory("cold-before-first-hotkey")?;
    print_modules("cold-before", &before);
    if !trimmed {
        idle("cold", dwm.as_ref())?;
    }
    take_sample()?;
    let closed = Instant::now();
    memory("cold-immediate")?;
    wait_until(closed, 5);
    memory("cold-5s")?;
    wait_until(closed, 30);
    memory("cold-30s")?;
    let after = modules()?;
    print_modules("cold-after", &after);
    print_modules("cold-added", &after.difference(&before).cloned().collect());
    K32EmptyWorkingSet(GetCurrentProcess()).ok()?;
    memory("cold-trimmed")?;
    for iteration in 2..=10 {
        if let Err(error) = take_sample() {
            eprintln!("FAIL cold {iteration}: {error}");
        }
        memory(&format!("cold-after-{iteration}"))?;
        thread::sleep(Duration::from_millis(250));
    }
    allocations("cold-after-10");
    DwmFlush()?;
    K32EmptyWorkingSet(GetCurrentProcess()).ok()?;
    memory("cold-after-10-trimmed")?;
    if trimmed {
        thread::sleep(Duration::from_secs(30));
        memory("cold-after-10-idle30")?;
        allocations("cold-after-10-idle30");
    }
    Ok(())
}

unsafe fn modules() -> Result<BTreeSet<String>> {
    let process = GetCurrentProcess();
    let mut handles = [HMODULE::default(); 512];
    let mut needed = 0;
    K32EnumProcessModules(
        process,
        handles.as_mut_ptr(),
        size_of::<[HMODULE; 512]>() as u32,
        &mut needed,
    )
    .ok()?;
    let count = needed as usize / size_of::<HMODULE>();
    if count > handles.len() {
        return Err("module buffer full".into());
    }
    let mut paths = BTreeSet::new();
    for module in &handles[..count] {
        let mut path = [0u16; 2048];
        let len = K32GetModuleFileNameExW(Some(process), Some(*module), &mut path) as usize;
        if len != 0 {
            paths.insert(String::from_utf16_lossy(&path[..len]));
        }
    }
    Ok(paths)
}

fn print_modules(label: &str, modules: &BTreeSet<String>) {
    for path in modules {
        println!("DLL {label} {path}");
    }
}

unsafe fn device_trial(clock: Clock, variant: &str, dll: Option<&String>) -> Result<()> {
    let before = modules()?;
    memory("device-process-start")?;
    let mut level = D3D_FEATURE_LEVEL_11_0;
    let mut flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    match variant {
        "11_0" => {}
        "11_1" => level = D3D_FEATURE_LEVEL_11_1,
        "no-threads" => flags |= D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
        "preload" => {
            let path =
                dll.ok_or("preload needs the local UMD DLL path from the baseline module log")?;
            if !Path::new(path).is_absolute() {
                return Err("preload needs an absolute path".into());
            }
            let name: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let start = clock.now();
            let _held_to_process_exit = LoadLibraryW(PCWSTR(name.as_ptr()))?;
            println!("PRELOAD {path} ms={:.2}", clock.ms(clock.since(start)));
            memory("umd-only")?;
        }
        _ => return Err("unknown device variant".into()),
    }
    for iteration in 1..=2 {
        let mut timing = Timings::default();
        let capture = Capture::devices(clock, &mut timing, level, flags)?;
        println!(
            "DEVICE {variant} iteration={iteration} ms={:.2}",
            clock.ms(timing.device)
        );
        memory("device-live")?;
        if iteration == 1 {
            print_modules(
                "device-live-added",
                &modules()?.difference(&before).cloned().collect(),
            );
        }
        capture.release();
        memory("device-released")?;
        if iteration == 1 {
            print_modules(
                "device-added",
                &modules()?.difference(&before).cloned().collect(),
            );
        }
        thread::sleep(Duration::from_millis(250));
    }
    K32EmptyWorkingSet(GetCurrentProcess()).ok()?;
    memory("device-trimmed")?;
    if variant == "11_0" {
        thread::sleep(Duration::from_secs(30));
        memory("device-released-idle30")?;
    }
    Ok(())
}

unsafe fn gdi_trial(clock: Clock, name: &str) -> Result<()> {
    let method = Method::parse(name)?;
    let _hotkey = Hotkey::register(CAPTURE, CAPTURE_MODS, "Ctrl+Alt+F9", VK_F9)?;
    memory(&format!("gdi-{name}-before"))?;
    for _ in 0..3 {
        let start = hotkey_stamp(clock)?;
        gdi_session(clock, start, method, true, false)?;
        memory(&format!("gdi-{name}-after-close"))?;
        thread::sleep(Duration::from_millis(200));
    }
    K32EmptyWorkingSet(GetCurrentProcess()).ok()?;
    memory(&format!("gdi-{name}-trimmed"))?;
    if name == "paint" {
        idle("gdi-paint", None)?;
    }
    Ok(())
}

unsafe fn gdi_session(
    clock: Clock,
    start: i64,
    method: Method,
    automatic: bool,
    hybrid: bool,
) -> Result<()> {
    let before = GetForegroundWindow();
    let activation = gdi::activations();
    let original = Dib::capture(gdi::virtual_desktop())?;
    let pixels = clock.now();
    let mut view = View::new(original.rect, method)?;
    let mut selection = Selection::new();
    view.render(&original, selection.rect);
    let keys = if automatic {
        Vec::new()
    } else {
        [
            (ESC, "Esc", VK_ESCAPE),
            (ENTER, "Enter", VK_RETURN),
            (FULL, "F", VK_F),
            (LIVE, "Tab", VK_TAB),
        ]
        .into_iter()
        .map(|(id, name, key)| Hotkey::register(id, MOD_NOREPEAT, name, key))
        .collect::<Result<_>>()?
    };
    let visible = view.present(clock, true)?;
    let shown_foreground = GetForegroundWindow();
    let worker = hybrid.then(|| {
        let (closed, wait_for_close) = std::sync::mpsc::channel::<()>();
        let worker = thread::spawn(move || unsafe {
            let mut timing = Timings::default();
            match Capture::open(clock, &mut timing) {
                Ok(capture) => {
                    println!(
                        "HYBRID device_and_duplication_ready_ms={:.2} device_ms={:.2}",
                        clock.ms(clock.since(start)),
                        clock.ms(timing.device)
                    );
                    let _ = wait_for_close.recv();
                    capture.release();
                }
                Err(error) => eprintln!("HYBRID graphics setup: {error}"),
            }
        });
        (closed, worker)
    });
    let save = if automatic {
        dwell(clock, view.shown, 180);
        false
    } else {
        let mut msg = MSG::default();
        loop {
            let status = GetMessageW(&mut msg, None, 0, 0).0;
            if status < 0 {
                return Err(windows::core::Error::from_thread().into());
            }
            if status == 0
                || (msg.hwnd == view.hwnd && matches!(msg.message, WM_CLOSE | WM_DISPLAYCHANGE))
            {
                break false;
            }
            let redraw = if msg.message == WM_HOTKEY {
                match msg.wParam.0 as i32 {
                    ESC => break false,
                    ENTER if width(selection.rect) > 0 && height(selection.rect) > 0 => break true,
                    FULL => {
                        selection.rect = if selection.full {
                            original.rect
                        } else {
                            let mut cursor = Default::default();
                            GetCursorPos(&mut cursor)?;
                            monitor_at(cursor).unwrap_or(original.rect)
                        };
                        selection.drag = None;
                        selection.full = true;
                        true
                    }
                    LIVE => {
                        eprintln!("Tab live preview is only implemented for the D3D overlay");
                        false
                    }
                    _ => false,
                }
            } else if msg.hwnd == view.hwnd
                && matches!(msg.message, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP)
            {
                selection.mouse(monitor_at(msg.pt), &msg)
            } else {
                DispatchMessageW(&msg);
                false
            };
            if redraw {
                view.render(&original, selection.rect);
                view.redraw()?;
            }
        }
    };
    view.hide();
    let duration = clock.ms(clock.since(view.shown));
    drop(view);
    drop(keys);
    println!(
        "GDI pixels_ms={:.2} visible_ms={:.2} dwell_ms={duration:.2} same_foreground={} activation_events={}",
        clock.ms(pixels - start),
        clock.ms(visible - start),
        !before.0.is_null() && before == shown_foreground && before == GetForegroundWindow(),
        gdi::activations() - activation
    );
    if save {
        save_png(selection.rect, &original.rgb(selection.rect))?;
    }
    drop(original);
    if let Some((closed, worker)) = worker {
        drop(closed);
        worker.join().map_err(|_| "hybrid device worker panicked")?;
    }
    Ok(())
}

unsafe fn monitor_at(point: windows::Win32::Foundation::POINT) -> Option<RECT> {
    let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    GetMonitorInfoW(monitor, &mut info)
        .as_bool()
        .then_some(info.rcMonitor)
}

fn parse_child_kind(kind: Option<&String>) -> Result<bool> {
    match kind.map(String::as_str) {
        Some("d3d") | None => Ok(false),
        Some("hybrid") => Ok(true),
        _ => Err("expected d3d or hybrid".into()),
    }
}

unsafe fn resident(clock: Clock, hybrid: bool, benchmark: bool) -> Result<()> {
    let _hotkey = Hotkey::register(CAPTURE, CAPTURE_MODS, "Ctrl+Alt+F9", VK_F9)?;
    memory("resident-before")?;
    let mut count = 0;
    loop {
        let start = if benchmark {
            hotkey_stamp(clock)?
        } else {
            wait_capture(clock)?
        };
        let foreground = GetForegroundWindow();
        let mut child = Command::new(std::env::current_exe()?);
        child
            .arg("--child")
            .arg(format!("--started={start}"))
            .creation_flags(CREATE_NO_WINDOW.0);
        if hybrid {
            child.arg("--gdi-first");
        }
        if benchmark {
            child.arg("--automatic");
        }
        let status = child.status()?;
        println!(
            "CHILD exit={} elapsed_ms={:.2} parent_same_foreground={}",
            status.success(),
            clock.ms(clock.since(start)),
            !foreground.0.is_null() && foreground == GetForegroundWindow()
        );
        memory("resident-after-child")?;
        if !status.success() {
            return Err("child failed".into());
        }
        count += 1;
        if benchmark && count == 3 {
            break;
        }
        if benchmark {
            thread::sleep(Duration::from_millis(200));
        }
    }
    if !hybrid {
        idle("resident", None)?;
    }
    Ok(())
}

unsafe fn wait_capture(clock: Clock) -> Result<i64> {
    let mut msg = MSG::default();
    loop {
        let status = GetMessageW(&mut msg, None, 0, 0).0;
        let received = clock.now();
        if status <= 0 {
            return Err("message loop exited".into());
        }
        if msg.message == WM_HOTKEY && msg.wParam.0 == CAPTURE as usize {
            return Ok(received);
        }
        DispatchMessageW(&msg);
    }
}

unsafe fn d3d_child(clock: Clock, start: i64, automatic: bool) -> Result<()> {
    let mut app = App {
        clock,
        warm: false,
        capture: None,
        active: None,
        last_hide: 0,
    };
    app.open(start, automatic)?;
    loop {
        let mut msg = MSG::default();
        let status = GetMessageW(&mut msg, None, 0, 0).0;
        if status <= 0 {
            app.close(false)?;
            break;
        }
        let Some(active) = app.active.as_mut() else {
            break;
        };
        if automatic && msg.message == WM_TIMER && msg.wParam.0 == active.timer {
            app.close(false)?;
            break;
        }
        if msg.message == WM_HOTKEY && !automatic {
            app.hotkey(msg.wParam.0 as i32)?;
            if app.active.is_none() {
                break;
            }
        } else if !automatic
            && matches!(msg.message, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE)
            && active.overlay.has_window(msg.hwnd)
        {
            let capture = app.capture.as_ref().unwrap();
            if active
                .selection
                .mouse(crate::display_at(capture, msg.pt), &msg)
            {
                active
                    .overlay
                    .draw(capture, active.selection.rect, active.selection.live)?;
            }
        } else {
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

fn card_rect(capture: &Capture) -> RECT {
    let monitor = capture.adapters[0].outputs[0].rect;
    let x = monitor.left + width(monitor) as i32 / 3;
    let y = monitor.top + height(monitor) as i32 / 4;
    RECT {
        left: x,
        top: y,
        right: x + 256,
        bottom: y + 160,
    }
}

fn card_crop(card: RECT) -> RECT {
    RECT {
        top: card.top + 16,
        ..card
    }
}

fn fill_card(frame: &mut Dib) {
    let w = width(frame.rect) as usize;
    for (y, row) in frame.pixels_mut().chunks_exact_mut(w).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            let step = (x / 16) as u32 * 17;
            let rgb = match y / 24 {
                0 => step * 0x010101,
                1 => (step << 16) | 0x2010,
                2 => (step << 8) | 0x6008,
                3 => step | 0x403000,
                4 => ((255 - step) << 16) | (step << 8) | 0xe0,
                5 => (step << 16) | ((255 - step) << 8) | step,
                _ => step * 0x010101,
            };
            *pixel = 0xff000000 | rgb;
        }
    }
    for row in frame.pixels_mut().chunks_exact_mut(w).take(12) {
        row[..12].fill(0xffff0000);
        row[12..24].fill(0xff00ff00);
        row[24..36].fill(0xff0000ff);
        row[36..48].fill(0xff000000);
    }
}

fn card_signature(rgb: &[u16]) -> [[u8; 3]; 4] {
    [0, 12, 24, 36].map(|x| {
        rgb[x * 3..x * 3 + 3]
            .try_into()
            .map(|pixel: [u16; 3]| pixel.map(|value| srgb(half_to_float(value))))
            .unwrap()
    })
}

fn signature_valid(signature: [[u8; 3]; 4]) -> bool {
    signature.iter().enumerate().all(|(bar, pixel)| {
        pixel.iter().enumerate().all(|(channel, &value)| {
            if channel == bar {
                value > 150
            } else {
                value < 45
            }
        })
    })
}

unsafe fn show_card(clock: Clock, capture: &mut Capture, card: &mut View) -> Result<Vec<u16>> {
    let start = clock.now();
    card.present(clock, false)?;
    card.raise()?;
    DwmFlush()?;
    let mut rgb = read_float(clock, capture, card.frame.rect, start, "live-card")?;
    if !signature_valid(card_signature(&rgb)) {
        let mark = clock.now();
        card.frame.pixels_mut()[100] ^= 0x00fab782;
        card.redraw()?;
        DwmFlush()?;
        rgb = read_float(clock, capture, card.frame.rect, mark, "live-card-retry")?;
    }
    let signature = card_signature(&rgb);
    println!("CARD signature={signature:?}");
    if !signature_valid(signature) {
        return Err("controlled SDR card was not visible to DXGI".into());
    }
    Ok(rgb)
}

unsafe fn read_float(
    clock: Clock,
    capture: &mut Capture,
    rect: RECT,
    not_before: i64,
    label: &str,
) -> Result<Vec<u16>> {
    let mut timing = Timings::default();
    let frames = capture.freeze(clock, &mut timing, false, not_before)?;
    let adapter = &capture.adapters[0];
    let output = &adapter.outputs[0];
    let rgb = output.read_fp16(adapter, rect)?;
    println!(
        "FLOAT {label} hdr={} protected={} skipped_pre_change={} age_from_gate_ms={:.2}",
        output.hdr,
        frames[0].protected,
        frames[0].skipped_old,
        clock.ms(frames[0].last_present - not_before)
    );
    Ok(rgb)
}

fn compare(label: &str, baseline: &[u8], trial: &[u8]) {
    assert_eq!(baseline.len(), trial.len());
    let mut pixels = 0;
    let mut channels = 0;
    let mut max = 0;
    for (before, after) in baseline.chunks_exact(3).zip(trial.chunks_exact(3)) {
        pixels += usize::from(before == after);
        for (&before, &after) in before.iter().zip(after) {
            channels += usize::from(before == after);
            max = max.max(before.abs_diff(after));
        }
    }
    println!(
        "COMPARE {label} exact_pixels={pixels}/{} exact_channels={channels}/{} max_delta={max}",
        baseline.len() / 3,
        baseline.len()
    );
}

fn rgb8(linear: &[u16]) -> Vec<u8> {
    linear
        .iter()
        .map(|&value| srgb(half_to_float(value)))
        .collect()
}

fn compare_float(label: &str, baseline: &[u16], trial: &[u16]) {
    assert_eq!(baseline.len(), trial.len());
    let mut pixels = 0;
    let mut channels = 0;
    let mut max = 0.0f32;
    for (before, after) in baseline.chunks_exact(3).zip(trial.chunks_exact(3)) {
        pixels += usize::from(before == after);
        for (&before, &after) in before.iter().zip(after) {
            channels += usize::from(before == after);
            max = max.max((half_to_float(before) - half_to_float(after)).abs());
        }
    }
    println!(
        "COMPARE-FP16 {label} exact_pixels={pixels}/{} exact_channels={channels}/{} max_scrgb_delta={max:.8}",
        baseline.len() / 3,
        baseline.len()
    );
    compare(label, &rgb8(baseline), &rgb8(trial));
}

unsafe fn colour_trial(clock: Clock, method: &str) -> Result<()> {
    let mut capture = Capture::open(clock, &mut Timings::default())?;
    let rect = card_rect(&capture);
    let crop = card_crop(rect);
    let mut card = View::new(rect, Method::Layered)?;
    let mut replay = View::new(rect, Method::parse(method)?)?;
    fill_card(&mut card.frame);
    let before = show_card(clock, &mut capture, &mut card)?;
    let live_gdi = Dib::capture(rect)?;
    let baseline = &before[width(rect) as usize * 16 * 3..];
    compare("gdi-vs-float-live", &rgb8(baseline), &live_gdi.rgb(crop));
    for (target, &seen) in replay.frame.pixels_mut().iter_mut().zip(live_gdi.pixels()) {
        *target = seen | 0xff000000;
    }
    // Marker outside the compared pixels verifies that duplication actually sees the replay.
    for row in replay
        .frame
        .pixels_mut()
        .chunks_exact_mut(width(rect) as usize)
        .take(12)
    {
        row[..12].fill(0xffed09e4);
    }
    let replay_start = clock.now();
    replay.present(clock, false)?;
    replay.raise()?;
    DwmFlush()?;
    let mut after = read_float(clock, &mut capture, rect, replay_start, "replayed-gdi-card")?;
    let magenta = |rgb: &[u16]| {
        let [r, g, b] = card_signature(rgb)[0];
        r > 150 && g < 65 && b > 150
    };
    if !magenta(&after) {
        let mark = clock.now();
        replay.frame.pixels_mut()[100] ^= 0x00fab782;
        replay.redraw()?;
        DwmFlush()?;
        after = read_float(clock, &mut capture, rect, mark, "replayed-card-retry")?;
    }
    replay.hide();
    card.hide();
    println!(
        "COLOUR method={method} card_dwell_ms={:.2} replay_dwell_ms={:.2} marker_before={:?} marker_after={:?}",
        clock.ms(clock.since(card.shown)),
        clock.ms(clock.since(replay.shown)),
        card_signature(&before)[0],
        card_signature(&after)[0]
    );
    if !magenta(&after) {
        return Err("replay marker was not visible to DXGI".into());
    }
    compare_float(
        "float-replay-vs-float-live",
        baseline,
        &after[width(rect) as usize * 16 * 3..],
    );
    capture.release();
    Ok(())
}

unsafe fn mask_trial(clock: Clock) -> Result<()> {
    let mut capture = Capture::open(clock, &mut Timings::default())?;
    let mut overlay = Overlay::prepare(&capture, clock, &mut Timings::default())?;
    let rect = card_rect(&capture);
    let crop = card_crop(rect);
    let mut card = View::new(rect, Method::Layered)?;
    fill_card(&mut card.frame);
    let full_card = show_card(clock, &mut capture, &mut card)?;
    let baseline = &full_card[width(rect) as usize * 16 * 3..];
    // Let the same duplication accumulate updates while the excluded overlay is up.
    overlay.present(&capture, clock, &mut Timings::default())?;
    overlay.raise()?;
    dwell(clock, overlay.shown, 100);
    let hidden = clock.now();
    let overlay_dwell = clock.ms(hidden - overlay.shown);
    overlay.hide();
    overlay.detach()?;
    drop(overlay);
    DwmFlush()?;
    println!("MASK excluded_overlay_dwell_ms={:.2}", overlay_dwell);
    match read_float(
        clock,
        &mut capture,
        crop,
        hidden,
        "after-hide-same-duplication",
    ) {
        Ok(frame) => compare_float("after-hide-vs-baseline", baseline, &frame),
        Err(error) => eprintln!("MASK first post-hide frame: {error}"),
    }
    for iteration in 1..=2 {
        let mark = clock.now();
        card.frame.pixels_mut()[100] ^= 0x00fab782;
        card.redraw()?;
        DwmFlush()?;
        match read_float(
            clock,
            &mut capture,
            crop,
            mark,
            &format!("post-hide-owned-update-{iteration}"),
        ) {
            Ok(frame) => compare_float(
                &format!("owned-update-{iteration}-vs-baseline"),
                baseline,
                &frame,
            ),
            Err(error) => eprintln!("MASK owned update {iteration}: {error}"),
        }
    }
    capture.discard(true);
    let fresh = clock.now();
    capture.duplicate(clock, &mut Timings::default())?;
    let next = read_float(
        clock,
        &mut capture,
        crop,
        fresh,
        "new-duplication-after-hide",
    )?;
    card.hide();
    compare_float("fresh-duplication-vs-baseline", baseline, &next);
    println!(
        "MASK fixture_dwell_ms={:.2}",
        clock.ms(clock.since(card.shown))
    );
    capture.release();
    Ok(())
}

unsafe fn isolate(clock: Clock, stage: &str) -> Result<()> {
    memory("isolate-before")?;
    if stage == "gdi-window" {
        gdi::register()?;
        let rect = RECT {
            right: 1,
            bottom: 1,
            ..Default::default()
        };
        for iteration in 1..=3 {
            drop(View::new(rect, Method::Paint)?);
            memory(&format!("{stage}-after-{iteration}"))?;
        }
        allocations(stage);
        return Ok(());
    }
    for iteration in 1..=3 {
        let mut timing = Timings::default();
        let mut capture = Capture::devices(
            clock,
            &mut timing,
            D3D_FEATURE_LEVEL_11_0,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        )?;
        match stage {
            "device" => {}
            "duplicate" => capture.duplicate(clock, &mut timing)?,
            "acquire" => {
                capture.duplicate(clock, &mut timing)?;
                capture.probe_acquire()?;
            }
            "copy" | "copy-trim" => {
                capture.duplicate(clock, &mut timing)?;
                capture.freeze(clock, &mut timing, false, 0)?;
            }
            "hidden" => {
                let overlay = Overlay::prepare(&capture, clock, &mut timing)?;
                overlay.detach()?;
            }
            "swapchain" => overlay::probe_swap_chains(&capture)?,
            "bare-window" => overlay::probe_windows(&capture, false, false)?,
            "window" => overlay::probe_windows(&capture, false, true)?,
            "composition" => overlay::probe_windows(&capture, true, true)?,
            _ => return Err("unknown isolation stage".into()),
        }
        if stage == "copy-trim" {
            capture.trim()?;
        }
        capture.release();
        memory(&format!("{stage}-after-{iteration}"))?;
        thread::sleep(Duration::from_millis(250));
    }
    allocations(stage);
    if stage == "copy-trim" {
        thread::sleep(Duration::from_secs(30));
        memory("copy-trim-idle30")?;
        allocations("copy-trim-idle30");
    }
    Ok(())
}

unsafe fn allocations(label: &str) {
    let mut address = 0;
    let mut regions = BTreeMap::<(usize, i32), usize>::new();
    loop {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        if VirtualQuery(
            Some(address as *const _),
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) == 0
        {
            break;
        }
        if info.State == MEM_COMMIT && info.RegionSize >= 4 * 1024 * 1024 {
            *regions
                .entry((info.RegionSize, info.Type.0 as i32))
                .or_default() += 1;
        }
        let Some(next) = (info.BaseAddress as usize)
            .checked_add(info.RegionSize)
            .filter(|next| *next > address)
        else {
            break;
        };
        address = next;
    }
    for ((size, kind), count) in regions {
        println!("VM {label} region_bytes={size} type=0x{kind:x} count={count}");
    }
}
