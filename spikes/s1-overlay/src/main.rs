// All Win32 and COM calls run on the message thread. Handles stay on that thread.
#![allow(unsafe_op_in_unsafe_fn)]

mod capture;
mod gdi;
mod overlay;
mod png;
mod round2;
mod round3;
mod tray_probe;

use std::{
    fs,
    io::{BufWriter, Write},
    mem::size_of,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::{
    Performance::*, ProcessStatus::*, StationsAndDesktops::*, Threading::*,
};
use windows::Win32::UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

use capture::{Capture, FrameKind, FrameLog};
use overlay::Overlay;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CAPTURE: i32 = 1;
const ESC: i32 = 2;
const ENTER: i32 = 3;
const FULL: i32 = 4;
const LIVE: i32 = 5;
const CAPTURE_MODS: HOT_KEY_MODIFIERS =
    HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);

#[derive(Clone, Copy)]
struct Clock(i64);

impl Clock {
    fn new() -> Result<Self> {
        let mut frequency = 0;
        unsafe {
            QueryPerformanceFrequency(&mut frequency)?;
        }
        Ok(Self(frequency))
    }

    fn now(self) -> i64 {
        let mut ticks = 0;
        unsafe {
            QueryPerformanceCounter(&mut ticks).expect("QueryPerformanceCounter");
        }
        ticks
    }

    fn since(self, start: i64) -> i64 {
        self.now() - start
    }
    fn ms(self, ticks: i64) -> f64 {
        ticks as f64 * 1000.0 / self.0 as f64
    }
    fn ticks(self, ms: i64) -> i64 {
        self.0 * ms / 1000
    }
    fn remaining_ms(self, deadline: i64) -> u32 {
        self.ms((deadline - self.now()).max(0)).ceil() as u32
    }
}

#[derive(Default)]
struct Timings {
    start: i64,
    enumeration: i64,
    device: i64,
    duplication: i64,
    acquire: i64,
    copy: i64,
    pixels: i64,
    windows: i64,
    present: i64,
    visible: i64,
    reused_device: bool,
}

impl Timings {
    const LABELS: [&str; 9] = [
        "hotkey to pixels held",
        "hotkey to visible",
        "DXGI enumeration",
        "D3D11 device",
        "duplication creation",
        "AcquireNextFrame",
        "GPU copy and release",
        "window and GPU setup",
        "first present and DwmFlush",
    ];

    fn values(&self, clock: Clock) -> [f64; 9] {
        [
            (self.pixels - self.start).max(0),
            (self.visible - self.start).max(0),
            self.enumeration,
            self.device,
            self.duplication,
            self.acquire,
            self.copy,
            self.windows,
            self.present,
        ]
        .map(|ticks| clock.ms(ticks))
    }

    fn print(&self, clock: Clock, label: &str) {
        print!("{label}");
        for (name, ms) in Self::LABELS.into_iter().zip(self.values(clock)) {
            print!(" | {name}={ms:.2}");
        }
        println!(" ms");
    }
}

struct Hotkey(i32);

impl Hotkey {
    unsafe fn register(
        id: i32,
        modifiers: HOT_KEY_MODIFIERS,
        name: &str,
        key: VIRTUAL_KEY,
    ) -> Result<Self> {
        RegisterHotKey(None, id, modifiers, u32::from(key.0))
            .map_err(|error| format!("RegisterHotKey {name}: {error}"))?;
        Ok(Self(id))
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        unsafe {
            if let Err(error) = UnregisterHotKey(None, self.0) {
                eprintln!("UnregisterHotKey {}: {error}", self.0);
            }
        }
    }
}

struct Selection {
    rect: RECT,
    drag: Option<(POINT, RECT)>,
    full: bool,
    live: bool,
}

impl Selection {
    fn new() -> Self {
        Self {
            rect: RECT::default(),
            drag: None,
            full: false,
            live: false,
        }
    }

    fn mouse(&mut self, monitor: Option<RECT>, msg: &MSG) -> bool {
        if msg.message == WM_LBUTTONDOWN {
            let Some(display) = monitor else {
                return false;
            };
            self.drag = Some((msg.pt, display));
            self.full = false;
        }
        let Some((start, display)) = self.drag else {
            return false;
        };
        let end = POINT {
            x: msg.pt.x.clamp(display.left, display.right - 1),
            y: msg.pt.y.clamp(display.top, display.bottom - 1),
        };
        let rect = RECT {
            left: start.x.min(end.x),
            top: start.y.min(end.y),
            right: start.x.max(end.x) + 1,
            bottom: start.y.max(end.y) + 1,
        };
        if msg.message == WM_LBUTTONUP || (msg.message == WM_MOUSEMOVE && msg.wParam.0 & 1 == 0) {
            self.drag = None;
        }
        if rect == self.rect {
            return false;
        }
        self.rect = rect;
        true
    }

    unsafe fn full(&mut self, capture: &Capture) -> Result<()> {
        self.drag = None;
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor)?;
        if self.full {
            self.rect = displays(capture)
                .reduce(|a, b| RECT {
                    left: a.left.min(b.left),
                    top: a.top.min(b.top),
                    right: a.right.max(b.right),
                    bottom: a.bottom.max(b.bottom),
                })
                .unwrap();
        } else if let Some(rect) = display_at(capture, cursor) {
            self.rect = rect;
            self.full = true;
        }
        Ok(())
    }
}

struct Active {
    overlay: Overlay,
    keys: Vec<Hotkey>,
    selection: Selection,
    before: HWND,
    after_show: HWND,
    activations_before: usize,
    timing: Timings,
    frames: Vec<FrameLog>,
    timer: usize,
}

struct App {
    clock: Clock,
    warm: bool,
    capture: Option<Capture>,
    active: Option<Active>,
    last_hide: i64,
}

impl App {
    unsafe fn open(&mut self, start: i64, selftest: bool) -> Result<()> {
        let before = GetForegroundWindow();
        let activations_before = overlay::activations();
        let mut timing = Timings {
            start,
            ..Default::default()
        };
        let result = self.prepare(&mut timing);
        match result {
            Ok((overlay, frames, keys)) => {
                let after_show = GetForegroundWindow();
                let timer = if selftest {
                    SetTimer(
                        None,
                        0,
                        self.clock
                            .remaining_ms(overlay.shown + self.clock.ticks(300))
                            .max(1),
                        None,
                    )
                } else {
                    0
                };
                self.active = Some(Active {
                    overlay,
                    keys,
                    selection: Selection::new(),
                    before,
                    after_show,
                    activations_before,
                    timing,
                    frames,
                    timer,
                });
                if selftest && timer == 0 {
                    self.close(false)?;
                    return Err("could not create selftest close timer".into());
                }
                Ok(())
            }
            Err(error) => {
                self.release_capture();
                timing.print(
                    self.clock,
                    "failed capture (zero totals indicate unfinished stages)",
                );
                println!(
                    "foreground | before={before:?} after={:?} | overlay activation/focus events={}",
                    GetForegroundWindow(),
                    overlay::activations() - activations_before
                );
                if !self.warm {
                    log_memory("cold idle after failed capture teardown");
                }
                Err(error)
            }
        }
    }

    unsafe fn prepare(
        &mut self,
        timing: &mut Timings,
    ) -> Result<(Overlay, Vec<FrameLog>, Vec<Hotkey>)> {
        if self
            .capture
            .as_ref()
            .is_some_and(|capture| !capture.factory.IsCurrent().as_bool())
        {
            self.release_capture();
        }
        let reused = self.capture.is_some();
        timing.reused_device = reused;
        if !reused {
            self.capture = Some(Capture::open(self.clock, timing)?);
        }
        let capture = self.capture.as_mut().unwrap();
        let frames = capture.freeze(
            self.clock,
            timing,
            reused,
            if reused { self.last_hide } else { 0 },
        )?;
        let keys = [
            (ESC, "Esc", VK_ESCAPE),
            (ENTER, "Enter", VK_RETURN),
            (FULL, "F", VK_F),
            (LIVE, "Tab", VK_TAB),
        ]
        .into_iter()
        .map(|(id, name, key)| Hotkey::register(id, MOD_NOREPEAT, name, key))
        .collect::<Result<_>>()?;
        let overlay = Overlay::open(capture, self.clock, timing)?;
        Ok((overlay, frames, keys))
    }

    unsafe fn close(&mut self, save: bool) -> Result<Timings> {
        let Active {
            overlay,
            keys,
            selection,
            before,
            after_show,
            activations_before,
            timing,
            frames,
            timer,
        } = self.active.take().unwrap();
        self.last_hide = self.clock.now();
        overlay.hide();
        let dwell = self.clock.since(overlay.shown);
        if timer != 0 {
            if let Err(error) = KillTimer(None, timer) {
                eprintln!("KillTimer: {error}");
            }
        }
        drop(keys);
        if let Err(error) = overlay.detach() {
            eprintln!("DirectComposition teardown: {error}");
        }
        for adapter in &self.capture.as_ref().unwrap().adapters {
            adapter.context.ClearState();
        }
        drop(overlay);
        for adapter in &self.capture.as_ref().unwrap().adapters {
            adapter.context.Flush();
        }
        let after_close = GetForegroundWindow();
        timing.print(
            self.clock,
            if timing.reused_device {
                "warm path"
            } else if self.warm {
                "warm seed/rebuild"
            } else {
                "cold path"
            },
        );
        let activation_count = overlay::activations() - activations_before;
        println!(
            "foreground | before={before:?} shown={after_show:?} closed={after_close:?} | {} | overlay activation/focus events={activation_count} | window shown {:.2} ms",
            if before.0.is_null() || after_show.0.is_null() || after_close.0.is_null() {
                "sample unavailable"
            } else if before == after_show && before == after_close {
                "unchanged"
            } else {
                "changed"
            },
            self.clock.ms(dwell)
        );
        let capture = self.capture.as_ref().unwrap();
        let outputs = capture.adapters.iter().flat_map(|adapter| &adapter.outputs);
        for (output, log) in outputs.zip(frames) {
            let snapshot = output.snapshot();
            let kind = match log.kind {
                FrameKind::Desktop => "new DXGI desktop image",
                FrameKind::PointerOnly => "pointer-only update, reused image",
                FrameKind::Unchanged => "no update, reused image",
            };
            println!(
                "{} {}x{} origin ({},{}) rotation {} {} format {} | {kind} | zero-wait timeout={} | skipped pre-hide frames={} | last present relative to hotkey={:+.2} ms | protected content masked={}",
                output.name,
                width(output.rect),
                height(output.rect),
                output.rect.left,
                output.rect.top,
                output.rotation.0,
                if output.hdr { "HDR" } else { "SDR" },
                snapshot.desc.Format.0,
                log.zero_wait_timeout,
                log.skipped_old,
                self.clock.ms(log.last_present - timing.start),
                log.protected
            );
        }
        let result = if save && selection.live {
            // Wait until the overlay removal has reached the compositor before recapturing.
            DwmFlush()
                .map_err(Into::into)
                .and_then(|()| self.recapture())
                .and_then(|()| export(self.capture.as_ref().unwrap(), selection.rect))
        } else if save {
            export(capture, selection.rect)
        } else {
            Ok(())
        };
        if !self.warm || (selection.live && result.is_err()) {
            self.release_capture();
        }
        if !self.warm {
            log_memory("cold idle after close");
        }
        result?;
        Ok(timing)
    }

    unsafe fn release_capture(&mut self) {
        if let Some(mut capture) = self.capture.take() {
            if !self.warm
                && let Err(error) = capture.trim()
            {
                eprintln!("DXGI trim at cold teardown: {error}");
            }
            capture.release();
        }
    }

    unsafe fn recapture(&mut self) -> Result<()> {
        let mut timing = Timings {
            start: self.clock.now(),
            ..Default::default()
        };
        self.capture
            .as_mut()
            .unwrap()
            .freeze(self.clock, &mut timing, false, self.last_hide)?;
        Ok(())
    }

    unsafe fn hotkey(&mut self, id: i32) -> Result<()> {
        let active = self.active.as_mut().unwrap();
        match id {
            ESC => {
                self.close(false)?;
                return Ok(());
            }
            ENTER if width(active.selection.rect) != 0 && height(active.selection.rect) != 0 => {
                self.close(true)?;
                return Ok(());
            }
            FULL => active.selection.full(self.capture.as_ref().unwrap())?,
            LIVE if active.selection.live => {
                self.last_hide = self.clock.now();
                active.overlay.hide();
                let result = DwmFlush()
                    .map_err(Into::into)
                    .and_then(|()| self.recapture());
                if let Err(error) = result {
                    self.close(false)?;
                    self.release_capture();
                    return Err(error);
                }
                let active = self.active.as_mut().unwrap();
                let capture = self.capture.as_ref().unwrap();
                active.selection.live = false;
                active.overlay.draw(capture, active.selection.rect, false)?;
                active.overlay.show();
                return Ok(());
            }
            LIVE => active.selection.live = true,
            _ => return Ok(()),
        }
        active.overlay.draw(
            self.capture.as_ref().unwrap(),
            active.selection.rect,
            active.selection.live,
        )
    }
}

fn displays(capture: &Capture) -> impl Iterator<Item = RECT> + '_ {
    capture
        .adapters
        .iter()
        .flat_map(|adapter| adapter.outputs.iter().map(|output| output.rect))
}

fn display_at(capture: &Capture, p: POINT) -> Option<RECT> {
    displays(capture).find(|r| p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom)
}

fn width(rect: RECT) -> u32 {
    (rect.right - rect.left) as u32
}
fn height(rect: RECT) -> u32 {
    (rect.bottom - rect.top) as u32
}

unsafe fn export(capture: &Capture, rect: RECT) -> Result<()> {
    let len = (width(rect) as usize)
        .checked_mul(height(rect) as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or("selection is too large")?;
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(len)?;
    rgb.resize(len, 0);
    for adapter in &capture.adapters {
        for output in &adapter.outputs {
            let crop = RECT {
                left: rect.left.max(output.rect.left),
                top: rect.top.max(output.rect.top),
                right: rect.right.min(output.rect.right),
                bottom: rect.bottom.min(output.rect.bottom),
            };
            if crop.left < crop.right && crop.top < crop.bottom {
                output.read_crop(adapter, crop, rect, &mut rgb)?;
            }
        }
    }
    save_png(rect, &rgb)
}

fn save_png(rect: RECT, rgb: &[u8]) -> Result<()> {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("out");
    fs::create_dir_all(&folder)?;
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = folder.join(format!("s1-{time}-{}.png", std::process::id()));
    let mut file = BufWriter::new(fs::File::create_new(&path)?);
    let result = png::write(&mut file, width(rect), height(rect), rgb).and_then(|()| file.flush());
    drop(file);
    if let Err(error) = result {
        let _ = fs::remove_file(&path);
        return Err(error.into());
    }
    println!(
        "saved {}x{} to {}",
        width(rect),
        height(rect),
        path.display()
    );
    Ok(())
}

unsafe fn log_memory(label: &str) {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    match GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb) {
        Ok(()) => println!(
            "{label} | PrivateUsage={} bytes ({:.2} MiB)",
            counters.PrivateUsage,
            counters.PrivateUsage as f64 / 1048576.0
        ),
        Err(error) => eprintln!("{label} | GetProcessMemoryInfo: {error}"),
    }
}

unsafe fn post_capture() -> Result<()> {
    PostThreadMessageW(
        GetCurrentThreadId(),
        WM_HOTKEY,
        WPARAM(CAPTURE as usize),
        LPARAM(
            ((usize::from(VK_F9.0) << 16) | MOD_CONTROL.0 as usize | MOD_ALT.0 as usize) as isize,
        ),
    )?;
    Ok(())
}

struct Benchmark {
    n: usize,
    cold_attempts: usize,
    warm_attempts: usize,
    cold: Vec<Timings>,
    warm: Vec<Timings>,
    warm_seeded: bool,
    failures: usize,
}

impl Benchmark {
    fn new(n: usize) -> Self {
        Self {
            n,
            cold_attempts: 0,
            warm_attempts: 0,
            cold: Vec::new(),
            warm: Vec::new(),
            warm_seeded: false,
            failures: 0,
        }
    }

    unsafe fn next(&mut self, app: &mut App, sample: Option<Timings>) -> Result<bool> {
        if sample.is_none() {
            self.failures += 1;
        }
        if !app.warm {
            self.cold_attempts += 1;
            self.cold.extend(sample);
            app.warm = self.cold_attempts == self.n;
        } else if !self.warm_seeded {
            self.warm_seeded = true;
            println!("warm seed above excluded from the warm timing table");
        } else {
            self.warm_attempts += 1;
            self.warm
                .extend(sample.filter(|timing| timing.reused_device));
        }
        if self.warm_attempts == self.n {
            if app.capture.is_some() {
                log_memory("warm idle after last close (device and duplication retained)");
            }
            app.release_capture();
            log_memory("after releasing warm state");
            self.print(app.clock);
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(200));
        post_capture()?;
        Ok(true)
    }

    fn print(&self, clock: Clock) {
        println!(
            "\nSelftest elapsed ms | {}/{} cold, {}/{} warm shown | {} errors including seed",
            self.cold.len(),
            self.n,
            self.warm.len(),
            self.n,
            self.failures
        );
        println!("| Step | Cold min / median / max | Warm min / median / max |");
        println!("| --- | ---: | ---: |");
        for (index, name) in Timings::LABELS.into_iter().enumerate() {
            let summary = |samples: &[Timings]| {
                let mut samples: Vec<f64> = samples
                    .iter()
                    .map(|timing| timing.values(clock)[index])
                    .collect();
                samples.sort_by(f64::total_cmp);
                let len = samples.len();
                if len == 0 {
                    return String::from("—");
                }
                let median = (samples[(len - 1) / 2] + samples[len / 2]) / 2.0;
                format!("{:.2} / {median:.2} / {:.2}", samples[0], samples[len - 1])
            };
            println!(
                "| {name} | {} | {} |",
                summary(&self.cold),
                summary(&self.warm)
            );
        }
    }
}

unsafe fn run(warm: bool, n: Option<usize>) -> Result<()> {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
    overlay::register_class()?;
    let clock = Clock::new()?;
    let mut msg = MSG::default();
    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    let _hotkey = Hotkey::register(CAPTURE, CAPTURE_MODS, "Ctrl+Alt+F9", VK_F9)?;
    let mut app = App {
        clock,
        warm: warm && n.is_none(),
        capture: None,
        active: None,
        last_hide: 0,
    };
    let mut benchmark = n.map(Benchmark::new);
    println!(
        "Ctrl+Alt+F9 opens the overlay. Drag, F full display (twice for all), Tab live/frozen, Enter save, Esc close."
    );
    let station = GetProcessWindowStation().map(|handle| desktop_object_name(HANDLE(handle.0)))?;
    let desktop = GetThreadDesktop(GetCurrentThreadId())
        .map(|handle| desktop_object_name(HANDLE(handle.0)))?;
    println!("window station={station} desktop={desktop}");
    log_memory("idle before first hotkey");
    if benchmark.is_some() {
        post_capture()?;
    }

    loop {
        let status = GetMessageW(&mut msg, None, 0, 0).0;
        let received = clock.now();
        if status == -1 {
            return Err(windows::core::Error::from_thread().into());
        }
        if status == 0 {
            break;
        }
        if msg.message == WM_HOTKEY && msg.hwnd.0.is_null() {
            let id = msg.wParam.0 as i32;
            if id == CAPTURE && app.active.is_none() {
                if let Err(error) = app.open(received, benchmark.is_some()) {
                    eprintln!("capture failed: {error}");
                    if let Some(benchmark) = benchmark.as_mut()
                        && !benchmark.next(&mut app, None)?
                    {
                        break;
                    }
                }
            } else if app.active.is_some() && benchmark.is_none() {
                if let Err(error) = app.hotkey(id) {
                    eprintln!("overlay action failed: {error}");
                    if app.active.is_some() {
                        app.close(false)?;
                    }
                }
            }
            continue;
        }
        if msg.message == WM_TIMER
            && let Some(active) = app.active.as_ref()
            && active.timer != 0
            && active.timer == msg.wParam.0
        {
            let sample = app.close(false)?;
            if !benchmark.as_mut().unwrap().next(&mut app, Some(sample))? {
                break;
            }
            continue;
        }
        if benchmark.is_none()
            && let Some(active) = app.active.as_mut()
            && matches!(msg.message, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP)
            && active.overlay.has_window(msg.hwnd)
        {
            let capture = app.capture.as_ref().unwrap();
            if active.selection.mouse(display_at(capture, msg.pt), &msg) {
                if let Err(error) =
                    active
                        .overlay
                        .draw(capture, active.selection.rect, active.selection.live)
                {
                    eprintln!("selection redraw failed: {error}");
                    app.close(false)?;
                }
            }
            continue;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    if let Some(benchmark) = benchmark
        && benchmark.failures != 0
    {
        return Err("selftest had capture failures".into());
    }
    Ok(())
}

unsafe fn desktop_object_name(handle: HANDLE) -> String {
    let mut name = [0u16; 256];
    match GetUserObjectInformationW(
        handle,
        UOI_NAME,
        Some(name.as_mut_ptr().cast()),
        size_of::<[u16; 256]>() as u32,
        None,
    ) {
        Ok(()) => String::from_utf16_lossy(&name)
            .trim_end_matches('\0')
            .to_owned(),
        Err(error) => format!("unavailable ({error})"),
    }
}

fn main() {
    if let Err(error) = entry() {
        eprintln!("s1-overlay: {error}");
        std::process::exit(1);
    }
}

fn entry() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().is_some_and(|arg| arg == "--r3-tray") {
        args.next();
        return unsafe { tray_probe::run(args.next().as_deref().ok_or("missing tray trial")?) };
    }
    if args
        .peek()
        .is_some_and(|arg| arg.starts_with("--r3-") || arg == "--standby")
    {
        return unsafe { round3::entry(args.collect()) };
    }
    if args.peek().is_some_and(|arg| {
        arg.starts_with("--r2-") || matches!(arg.as_str(), "--child" | "--resident-child" | "--gdi")
    }) {
        return unsafe { round2::entry(args.collect()) };
    }
    let mut warm = false;
    let mut n = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--warm" => warm = true,
            "--selftest" => {
                n = Some(if args.peek().is_some_and(|next| !next.starts_with("--")) {
                    args.next().unwrap().parse::<usize>()?
                } else {
                    3
                });
                if n == Some(0) {
                    return Err("--selftest needs at least one iteration".into());
                }
            }
            "--help" | "-h" => {
                println!(
                    "s1-overlay [--warm] | --selftest [N]\nSelftest measures N cold and N warm hotkeys, with a separate warm seed (default N=3)."
                );
                println!(
                    "Round two: --gdi [paint|layered] | --resident-child [d3d|hybrid]\nSee REPORT.md for diagnostic modes."
                );
                return Ok(());
            }
            _ => return Err(format!("unknown option {arg}; see --help").into()),
        }
    }
    unsafe { run(warm, n) }
}
