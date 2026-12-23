//! Recorder-owned, capture-excluded controls. This thread and its timer exist only during a take.
use mdcap_model::{
    geom::{Pt, Rect},
    recording::{Status, Target},
};
use std::{
    cell::RefCell,
    ffi::c_void,
    io, ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{
                GetDoubleClickTime, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT,
                TrackMouseEvent,
            },
            Shell::{
                QUERY_USER_NOTIFICATION_STATE, QUNS_PRESENTATION_MODE,
                QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Stop,
    Pause,
    Resume,
    Discard,
    Answer(bool, u64),
    Unavailable,
}

type Callback = Box<dyn Fn(Action) + Send>;
const STATUS_CHANGED: u32 = WM_APP + 1;
const CLOSE_CONTROLS: u32 = WM_APP + 2;
const POSITION_CHANGED: u32 = WM_APP + 3;
const WM_MOUSELEAVE: u32 = 0x02a3;
const FLIP_GUARD: Duration = Duration::from_millis(300);
const PRESENTATION_RETRY: Duration = Duration::from_secs(2);
#[repr(C)]
struct OsVersion {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OsVersion) -> i32;
}
fn exclusion_supported(build: u32) -> bool {
    build >= 19041
}
fn current_build() -> Option<u32> {
    let mut version = OsVersion {
        size: size_of::<OsVersion>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    (unsafe { RtlGetVersion(&mut version) } >= 0).then_some(version.build)
}
struct State {
    target: Target,
    status: Arc<Mutex<Status>>,
    callback: Callback,
    bar: HWND,
    edges: Vec<HWND>,
    scale: i32,
    confirm_visible: Option<u64>,
    pause_visible: Option<Action>,
    last_pause_click: Option<u32>,
    press_started: Option<u32>,
    displayed_rect: Rect,
    displayed_scale: i32,
    flipped: Instant,
    pressed: Option<Action>,
    hover: Option<Action>,
    draw: mdcap_draw::Draw,
    bar_rect: Rect,
    edge_rects: Vec<Option<Rect>>,
    shown: bool,
    closing: Arc<AtomicBool>,
    failed: bool,
    presentation_failure_since: Option<Instant>,
    sound_enabled: bool,
}
thread_local! { static STATE: RefCell<Option<State>> = const { RefCell::new(None) }; }
#[cfg(test)]
thread_local! { static TEST_PRESENT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) }; }
#[cfg(test)]
thread_local! { static TEST_MOUSE_TIME: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) }; }
#[cfg(test)]
#[path = "ui_live_batch.rs"]
mod live_batch;
#[path = "spoken.rs"]
mod spoken;

fn mouse_time() -> u32 {
    #[cfg(test)]
    if let Some(value) = TEST_MOUSE_TIME.get() {
        return value;
    }
    unsafe { GetMessageTime() as u32 }
}

pub(super) struct Controls {
    status: Arc<Mutex<Status>>,
    hwnd: isize,
    closing: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Controls {
    pub(super) fn start(
        target: Target,
        status: Status,
        sound_enabled: bool,
        callback: impl Fn(Action) + Send + 'static,
    ) -> io::Result<Self> {
        if !current_build().is_some_and(exclusion_supported) {
            return Err(io::Error::other(
                "capture exclusion requires Windows build 19041 or newer",
            ));
        }
        let status = Arc::new(Mutex::new(status));
        let shared = status.clone();
        let closing = Arc::new(AtomicBool::new(false));
        let thread_closing = closing.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("record-controls".into())
            .spawn(move || {
                let result = unsafe {
                    run(
                        target,
                        shared,
                        Box::new(callback),
                        thread_closing,
                        sound_enabled,
                        &tx,
                    )
                };
                if let Err(error) = result {
                    let _ = tx.try_send(Err(error.to_string()));
                }
            })?;
        match rx.recv() {
            Ok(Ok(hwnd)) => Ok(Self {
                status,
                hwnd,
                closing,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(io::Error::other(error))
            }
            Err(error) => {
                let _ = thread.join();
                Err(io::Error::other(error))
            }
        }
    }
    pub(super) fn update(&self, status: Status) {
        let mut old = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let controls_changed =
            old.discard_confirmation != status.discard_confirmation || old.phase != status.phase;
        let repaint = old.video_warning != status.video_warning
            || old.sound_warning != status.sound_warning
            || old.sound_application != status.sound_application
            || old.sound_level.is_some() != status.sound_level.is_some()
            || (status.phase == mdcap_model::recording::Phase::Paused
                && old.reason != status.reason);
        *old = status;
        drop(old);
        if controls_changed || repaint {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    STATUS_CHANGED,
                    WPARAM(usize::from(controls_changed)),
                    LPARAM(0),
                );
            }
        }
    }
}
impl Drop for Controls {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        let _ = self.thread.take();
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                CLOSE_CONTROLS,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn format_time(ticks: u64) -> String {
    let seconds = ticks / 10_000_000;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}
fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / 1048576.0)
    } else {
        format!("{:.1} GB", bytes as f64 / 1073741824.0)
    }
}
fn sound_warning_label(status: &Status) -> &'static str {
    use mdcap_model::recording::{
        APPLICATION_SOUND_EXITED, APPLICATION_SOUND_INTERRUPTED, APPLICATION_SOUND_LATE,
        APPLICATION_SOUND_PENDING, APPLICATION_SOUND_UNAVAILABLE, APPLICATION_SOUND_UNTIMED,
    };

    match status.sound_warning.as_deref() {
        Some(detail) if detail.starts_with(APPLICATION_SOUND_UNTIMED) => "App audio incomplete  ",
        Some(detail) if detail.starts_with(APPLICATION_SOUND_INTERRUPTED) => {
            "App audio interrupted  "
        }
        Some(detail) if detail.starts_with(APPLICATION_SOUND_EXITED) => "App exited  ",
        Some(detail) if detail.starts_with(APPLICATION_SOUND_UNAVAILABLE) => {
            "App audio unavailable  "
        }
        Some(detail) if detail.starts_with(APPLICATION_SOUND_PENDING) => "App audio opening  ",
        Some(detail) if detail.starts_with(APPLICATION_SOUND_LATE) => "App audio started late  ",
        Some(_) => "Sound warning  ",
        None => "",
    }
}

fn sound_value(status: &Status, enabled: bool) -> String {
    if enabled {
        status
            .sound_level
            .map_or_else(|| "--".into(), |level| format!("{level}%"))
    } else {
        "off".into()
    }
}

fn compact_sound_text(status: &Status, sound_enabled: bool, paused: &str) -> String {
    let warning = sound_warning_label(status);
    let source = status.sound_application.as_deref().unwrap_or("Sound");
    let sound = sound_value(status, sound_enabled);
    format!(
        "{paused}{warning}{} {source} {sound}",
        format_time(status.elapsed_100ns)
    )
}

fn status_text(status: &Status, sound_enabled: bool, compact: bool) -> String {
    use mdcap_model::recording::{Phase, Reason};
    let paused = match (&status.phase, &status.reason) {
        (Phase::Paused, Some(Reason::TargetMinimized)) => "Paused – window hidden  ",
        (Phase::Paused, _) => "Paused  ",
        _ => "",
    };
    let video = status
        .video_warning
        .as_ref()
        .map_or(String::new(), |detail| format!("{detail}  "));
    if compact {
        return format!(
            "{video}{}",
            compact_sound_text(status, sound_enabled, paused)
        );
    }
    let warning = sound_warning_label(status);
    let source = status.sound_application.as_deref().unwrap_or("Sound");
    let sound = sound_value(status, sound_enabled);
    format!(
        "{video}{paused}{warning}{}  {}  Drops {}  Safe up to {}  {source} {sound}",
        format_time(status.elapsed_100ns),
        format_size(status.durable.bytes),
        status.dropped_frames,
        format_time(status.durable.end_100ns),
    )
}

fn hdr_stop_message(status: &Status) -> Option<&'static str> {
    use mdcap_model::recording::{Phase, Reason};
    (status.reason == Some(Reason::HdrModeChanged)).then_some(if status.phase == Phase::Finished {
        "HDR mode changed · saved"
    } else {
        "HDR mode changed · stopping"
    })
}
fn action_at(
    x: i32,
    y: i32,
    scale: i32,
    width: i32,
    height: i32,
    confirm: Option<u64>,
    pause: Option<Action>,
) -> Option<Action> {
    let buttons = mdcap_draw::recording_control_buttons_px(width, height, scale.max(1) as u32);
    if buttons[0].contains(Pt::new(x, y)) {
        Some(confirm.map_or(Action::Stop, |id| Action::Answer(true, id)))
    } else if buttons[1].contains(Pt::new(x, y)) {
        Some(confirm.map_or(Action::Discard, |id| Action::Answer(false, id)))
    } else if confirm.is_none() && buttons[2].contains(Pt::new(x, y)) {
        pause
    } else {
        None
    }
}
/// The window properties that tell a test driver where the controls are, so it can click them
/// without knowing the layout: `mdcap.control.stop`, `.discard` and `.pause` each hold the
/// centre of that button as presented, in client pixels, packed by [`control_point`]. A
/// property is zero while its button is not offered (Pause outside Running and Paused; Stop
/// and Pause while the discard question is shown, when the first two buttons answer it).
const CONTROL_PROPERTIES: [PCWSTR; 3] = [
    w!("mdcap.control.stop"),
    w!("mdcap.control.discard"),
    w!("mdcap.control.pause"),
];

/// A client point as a property value: `1 + x + (y << 16)`, never zero for a real point.
fn control_point(x: i32, y: i32) -> usize {
    1 + (x.clamp(0, 0x7fff) as usize) + ((y.clamp(0, 0x7fff) as usize) << 16)
}

/// The three property values for the layout the hit test uses.
fn control_points(width: i32, height: i32, scale: i32, confirm: bool, pause: bool) -> [usize; 3] {
    let buttons = mdcap_draw::recording_control_buttons_px(width, height, scale.max(1) as u32);
    let offered = [!confirm, !confirm, !confirm && pause];
    std::array::from_fn(|i| {
        let button = buttons[i];
        if offered[i] && !button.is_empty() {
            control_point(button.x + button.w / 2, button.y + button.h / 2)
        } else {
            0
        }
    })
}

unsafe fn publish_control_points(
    hwnd: HWND,
    width: i32,
    height: i32,
    scale: i32,
    confirm: bool,
    pause: bool,
) {
    for (name, value) in CONTROL_PROPERTIES
        .into_iter()
        .zip(control_points(width, height, scale, confirm, pause))
    {
        // SAFETY: a property on our own window; the value is a number, not a handle to free.
        let _ = unsafe { SetPropW(hwnd, name, Some(HANDLE(value as *mut _))) };
    }
}

fn pause_action(status: &Status) -> Option<Action> {
    if status.discard_confirmation.is_some() {
        return None;
    }
    match status.phase {
        mdcap_model::recording::Phase::Running => Some(Action::Pause),
        mdcap_model::recording::Phase::Paused => Some(Action::Resume),
        _ => None,
    }
}
fn accept_presented_confirmation(
    displayed: &mut Option<u64>,
    next: Option<u64>,
    presented: bool,
) -> bool {
    if presented && *displayed != next {
        *displayed = next;
        true
    } else {
        false
    }
}

fn checked_click(
    pressed: Option<Action>,
    hit: Option<Action>,
    displayed: Option<u64>,
    current: Option<u64>,
    failed: bool,
) -> Option<Action> {
    if !failed && displayed == current {
        pressed.filter(|action| Some(*action) == hit)
    } else {
        None
    }
}
fn pause_press_allowed(press: u32, last_release: Option<u32>, interval: u32) -> bool {
    last_release.is_none_or(|last| press.wrapping_sub(last) >= interval)
}
fn bounds(target: Target) -> Option<(Rect, mdcap_capture::Display)> {
    match target {
        Target::Display(id) | Target::Region { display: id, .. } => {
            let display = mdcap_capture::displays()
                .ok()?
                .into_iter()
                .find(|d| d.id == id)?;
            match target {
                Target::Region { rect, .. } => {
                    let crop = Rect::new(0, 0, display.rect.w, display.rect.h).intersect(rect)?;
                    Some((
                        Rect::new(
                            display.rect.x + crop.x,
                            display.rect.y + crop.y,
                            crop.w,
                            crop.h,
                        ),
                        display,
                    ))
                }
                _ => Some((display.rect, display)),
            }
        }
        Target::Window { handle, process } => unsafe {
            if !mdcap_capture::process_identity_is_alive((process.pid, process.created_at)) {
                return None;
            }
            let hwnd = HWND(handle as usize as *mut _);
            if IsIconic(hwnd).as_bool() {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != process.pid {
                return None;
            }
            let mut r = RECT::default();
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut r as *mut _ as *mut _,
                size_of::<RECT>() as u32,
            )
            .ok()?;
            let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
            let display = mdcap_capture::displays()
                .ok()?
                .into_iter()
                .filter_map(|display| {
                    rect.intersect(display.rect).map(|intersection| {
                        (
                            display,
                            i64::from(intersection.w) * i64::from(intersection.h),
                        )
                    })
                })
                .max_by_key(|(_, area)| *area)?
                .0;
            Some((rect, display))
        },
    }
}
fn bar_position(target: Target, r: Rect, display: Rect, w: i32, h: i32, gap: i32) -> (i32, i32) {
    let clamp_x = |x: i32| x.clamp(display.x, (display.x + display.w - w).max(display.x));
    if matches!(target, Target::Display(_)) {
        return (
            clamp_x(display.x + (display.w - w) / 2),
            (display.y + gap).min((display.y + display.h - h).max(display.y)),
        );
    }
    let below = r.y + r.h + gap;
    let above = r.y - gap - h;
    let y = if below + h <= display.y + display.h {
        below
    } else if above >= display.y {
        above
    } else {
        let right = r.x + r.w + gap;
        let left = r.x - gap - w;
        let side_y =
            r.y.clamp(display.y, (display.y + display.h - h).max(display.y));
        if right >= display.x && right + w <= display.x + display.w {
            return (right, side_y);
        }
        if left >= display.x && left + w <= display.x + display.w {
            return (left, side_y);
        }
        display.y
    };
    (clamp_x(r.x), y)
}
fn frame_edges(r: Rect, work: Rect, t: i32) -> [Option<Rect>; 4] {
    [
        Rect::new(r.x - t, r.y - t, r.w + 2 * t, t),
        Rect::new(r.x - t, r.y + r.h, r.w + 2 * t, t),
        Rect::new(r.x - t, r.y, t, r.h),
        Rect::new(r.x + r.w, r.y, t, r.h),
    ]
    .map(|rect| rect.intersect(work))
}
unsafe fn create(class: PCWSTR, transparent: bool) -> windows::core::Result<HWND> {
    unsafe {
        let mut ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
        if transparent {
            ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
        }
        let hwnd = CreateWindowExW(
            ex,
            class,
            if transparent {
                PCWSTR::null()
            } else {
                w!("mdcap recording controls")
            },
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        if let Err(error) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            let _ = DestroyWindow(hwnd);
            return Err(error);
        }
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        Ok(hwnd)
    }
}
unsafe fn run(
    target: Target,
    status: Arc<Mutex<Status>>,
    callback: Callback,
    closing: Arc<AtomicBool>,
    sound_enabled: bool,
    tx: &mpsc::SyncSender<Result<isize, String>>,
) -> windows::core::Result<()> {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(None)?.into();
        for (name, proc) in [
            (
                w!("mdcap record-bar"),
                Some(bar_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            ),
            (
                w!("mdcap record-edge"),
                Some(edge_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            ),
        ] {
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: name,
                lpfnWndProc: proc,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread());
            }
        }
        let bar = create(w!("mdcap record-bar"), false)?;
        let mut edges = Vec::new();
        if !matches!(target, Target::Display(_)) {
            for _ in 0..4 {
                match create(w!("mdcap record-edge"), true) {
                    Ok(edge) => edges.push(edge),
                    Err(e) => {
                        for edge in edges {
                            let _ = DestroyWindow(edge);
                        }
                        mdcap_capture::window_goes(bar.0 as isize);
                        let _ = DestroyWindow(bar);
                        return Err(e);
                    }
                }
            }
        }
        STATE.replace(Some(State {
            target,
            status,
            callback,
            bar,
            edges,
            scale: 96,
            confirm_visible: None,
            pause_visible: None,
            last_pause_click: None,
            press_started: None,
            displayed_rect: Rect::new(0, 0, 1, 1),
            displayed_scale: 96,
            flipped: Instant::now()
                .checked_sub(FLIP_GUARD)
                .unwrap_or_else(Instant::now),
            pressed: None,
            hover: None,
            draw: mdcap_draw::Draw::recording(true),
            bar_rect: Rect::new(0, 0, 1, 1),
            edge_rects: Vec::new(),
            shown: false,
            closing,
            failed: false,
            presentation_failure_since: None,
            sound_enabled,
        }));
        let hook = if let Target::Window { process, .. } = target {
            let hook = SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(win_event),
                process.pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if hook.0.is_null() {
                cleanup();
                return Err(windows::core::Error::from_thread());
            }
            Some(hook)
        } else {
            None
        };
        let foreground_hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        if foreground_hook.0.is_null() {
            if let Some(hook) = hook {
                let _ = UnhookWinEvent(hook);
            }
            cleanup();
            return Err(windows::core::Error::from_thread());
        }
        place();
        if SetTimer(Some(bar), 1, 1000, None) == 0 {
            if let Some(hook) = hook {
                let _ = UnhookWinEvent(hook);
            }
            let _ = UnhookWinEvent(foreground_hook);
            cleanup();
            return Err(windows::core::Error::from_thread());
        }
        let _ = tx.send(Ok(bar.0 as isize));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(hook) = hook {
            let _ = UnhookWinEvent(hook);
        }
        let _ = UnhookWinEvent(foreground_hook);
        cleanup();
        Ok(())
    }
}
unsafe extern "system" fn win_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    STATE.with_borrow(|slot| if let Some(s) = slot {
        let matches = matches!(s.target, Target::Window { handle, .. } if hwnd.0 as usize as u64 == handle && object == OBJID_WINDOW.0);
        if matches || event == EVENT_SYSTEM_FOREGROUND {
            unsafe { let _ = PostMessageW(Some(s.bar), POSITION_CHANGED, WPARAM(0), LPARAM(0)); }
        }
    });
}
unsafe fn cleanup() {
    unsafe {
        STATE.with_borrow_mut(|s| {
            if let Some(s) = s.take() {
                let _ = KillTimer(Some(s.bar), 1);
                for edge in s.edges {
                    let _ = DestroyWindow(edge);
                }
                mdcap_capture::window_goes(s.bar.0 as isize);
                let _ = DestroyWindow(s.bar);
            }
        });
    }
}
fn usable_bar(work: Rect, dpi: i32) -> bool {
    let width = work.w * 96 / dpi.max(1);
    width >= 140 && work.h >= (if width < 360 { 132 } else { 44 } * dpi + 95) / 96
}

fn suppress_controls(_target: Target, state: QUERY_USER_NOTIFICATION_STATE) -> bool {
    state == QUNS_PRESENTATION_MODE || state == QUNS_RUNNING_D3D_FULL_SCREEN
}

unsafe fn controls_failed(s: &mut State) {
    if s.failed {
        return;
    }
    s.failed = true;
    s.pressed = None;
    unsafe {
        let _ = ShowWindow(s.bar, SW_HIDE);
        for edge in &s.edges {
            let _ = ShowWindow(*edge, SW_HIDE);
        }
    }
    s.shown = false;
    (s.callback)(Action::Unavailable);
}

unsafe fn hide_temporarily(s: &mut State) {
    s.pressed = None;
    unsafe {
        let _ = ShowWindow(s.bar, SW_HIDE);
        for edge in &s.edges {
            let _ = ShowWindow(*edge, SW_HIDE);
        }
    }
    s.shown = false;
}

unsafe fn presentation_failed_at(s: &mut State, now: Instant) {
    let first = *s.presentation_failure_since.get_or_insert(now);
    if now.saturating_duration_since(first) >= PRESENTATION_RETRY {
        unsafe {
            controls_failed(s);
        }
    } else {
        // Force placement and edge presentation to be retried on the next timer tick.
        s.bar_rect = Rect::new(0, 0, 1, 1);
        s.edge_rects.clear();
        unsafe {
            hide_temporarily(s);
        }
    }
}

unsafe fn place() {
    unsafe {
        STATE.with_borrow_mut(|slot| {
            let Some(s) = slot else { return };
            if s.failed {
                return;
            }
            let Some((r, display)) = bounds(s.target) else {
                s.presentation_failure_since = None;
                hide_temporarily(s);
                return;
            };
            let native = RECT {
                left: display.rect.x,
                top: display.rect.y,
                right: display.rect.x + display.rect.w,
                bottom: display.rect.y + display.rect.h,
            };
            let monitor = MonitorFromRect(&native, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work = if GetMonitorInfoW(monitor, &mut info).as_bool() {
                Rect::new(
                    info.rcWork.left,
                    info.rcWork.top,
                    info.rcWork.right - info.rcWork.left,
                    info.rcWork.bottom - info.rcWork.top,
                )
            } else {
                display.rect
            };
            let dpi = display.dpi.max(96) as i32;
            if !usable_bar(work, dpi) {
                s.presentation_failure_since = None;
                hide_temporarily(s);
                return;
            }
            if dpi != s.scale {
                s.bar_rect = Rect::new(0, 0, 1, 1);
                s.edge_rects.clear();
            }
            s.scale = dpi;
            let unit = |v: i32| (v * dpi + 48) / 96;
            let w = unit(650).min(work.w);
            let full_height = mdcap_draw::recording_controls_height(w * 96 / dpi);
            let h = unit(if full_height == 176 && unit(full_height) > work.h {
                132
            } else {
                full_height
            });
            let (x, y) = bar_position(s.target, r, work, w, h, unit(8));
            let new_bar = Rect::new(x, y, w, h);
            if s.bar_rect != new_bar {
                if s.bar_rect.w != new_bar.w || s.bar_rect.h != new_bar.h {
                    s.pressed = None;
                    s.press_started = None;
                }
                s.bar_rect = new_bar;
                if SetWindowPos(
                    s.bar,
                    None,
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
                )
                .is_err()
                {
                    presentation_failed_at(s, Instant::now());
                    return;
                }
                let _ = InvalidateRect(Some(s.bar), None, false);
            }
            let t = unit(2).max(1);
            let new_edges = frame_edges(r, work, t);
            let mut edge_failed = false;
            for (i, (hwnd, next)) in s.edges.iter().zip(new_edges).enumerate() {
                if s.edge_rects.get(i) == Some(&next) {
                    continue;
                }
                let Some(next) = next else {
                    let _ = ShowWindow(*hwnd, SW_HIDE);
                    continue;
                };
                if SetWindowPos(
                    *hwnd,
                    None,
                    next.x,
                    next.y,
                    next.w,
                    next.h,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
                )
                .is_err()
                    || !s
                        .draw
                        .recording_edge(next, dpi as u32, next.w > next.h)
                        .is_some_and(|sprite| present(*hwnd, &sprite).is_ok())
                {
                    edge_failed = true;
                    break;
                }
                if s.shown {
                    let _ = ShowWindow(*hwnd, SW_SHOWNOACTIVATE);
                }
            }
            if edge_failed {
                presentation_failed_at(s, Instant::now());
                return;
            }
            s.edge_rects = new_edges.into_iter().collect();
            let hidden = SHQueryUserNotificationState()
                .is_ok_and(|state| suppress_controls(s.target, state));
            if s.shown == hidden {
                let _ = ShowWindow(s.bar, if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
                for (edge, rect) in s.edges.iter().zip(&s.edge_rects) {
                    let _ = ShowWindow(
                        *edge,
                        if hidden || rect.is_none() {
                            SW_HIDE
                        } else {
                            SW_SHOWNOACTIVATE
                        },
                    );
                }
                s.shown = !hidden;
            }
        });
    }
}
unsafe extern "system" fn edge_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_CLOSE {
            return LRESULT(0);
        }
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_TIMER => {
                if STATE.with_borrow(|slot| {
                    slot.as_ref()
                        .is_some_and(|s| s.closing.load(Ordering::Acquire))
                }) {
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                place();
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            POSITION_CHANGED => {
                place();
                return LRESULT(0);
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
                let _ = PostMessageW(Some(hwnd), POSITION_CHANGED, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            STATUS_CHANGED => {
                if w.0 != 0 {
                    STATE.with_borrow_mut(|slot| {
                        if let Some(s) = slot {
                            s.pressed = None;
                        }
                    });
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                });
                STATE.with_borrow_mut(|slot| {
                    if let Some(s) = slot {
                        s.hover = action_at(
                            (l.0 as u32 & 0xffff) as i16 as i32,
                            ((l.0 as u32 >> 16) & 0xffff) as i16 as i32,
                            s.displayed_scale,
                            s.displayed_rect.w,
                            s.displayed_rect.h,
                            s.confirm_visible,
                            s.pause_visible,
                        );
                    }
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                STATE.with_borrow_mut(|slot| {
                    if let Some(s) = slot {
                        s.hover = None;
                    }
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                STATE.with_borrow_mut(|slot| {
                    if let Some(s) = slot {
                        s.pressed = None;
                    }
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                STATE.with_borrow_mut(|slot| {
                    if let Some(s) = slot
                        && !s.failed
                        && s.flipped.elapsed() >= FLIP_GUARD
                    {
                        s.pressed = action_at(
                            (l.0 as u32 & 0xffff) as i16 as i32,
                            ((l.0 as u32 >> 16) & 0xffff) as i16 as i32,
                            s.displayed_scale,
                            s.displayed_rect.w,
                            s.displayed_rect.h,
                            s.confirm_visible,
                            s.pause_visible,
                        );
                        if s.pressed.is_some() {
                            s.press_started = Some(mouse_time());
                            let _ = SetCapture(hwnd);
                        }
                    }
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                STATE.with_borrow_mut(|slot| {
                    if let Some(s) = slot {
                        let hit = action_at(
                            (l.0 as u32 & 0xffff) as i16 as i32,
                            ((l.0 as u32 >> 16) & 0xffff) as i16 as i32,
                            s.displayed_scale,
                            s.displayed_rect.w,
                            s.displayed_rect.h,
                            s.confirm_visible,
                            s.pause_visible,
                        );
                        let started = s.press_started.take();
                        let previous = s.last_pause_click;
                        let point = Pt::new(
                            (l.0 as u32 & 0xffff) as i16 as i32,
                            ((l.0 as u32 >> 16) & 0xffff) as i16 as i32,
                        );
                        let buttons = mdcap_draw::recording_control_buttons_px(
                            s.displayed_rect.w,
                            s.displayed_rect.h,
                            s.displayed_scale.max(1) as u32,
                        );
                        if buttons[2].contains(point) {
                            s.last_pause_click = Some(mouse_time());
                        }
                        let status = s.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(action) = checked_click(
                            s.pressed.take(),
                            hit,
                            s.confirm_visible,
                            status.discard_confirmation,
                            s.failed,
                        ) {
                            let toggle = matches!(action, Action::Pause | Action::Resume);
                            if !toggle
                                || (pause_action(&status) == Some(action)
                                    && started.is_some_and(|press| {
                                        pause_press_allowed(press, previous, GetDoubleClickTime())
                                    }))
                            {
                                (s.callback)(action);
                            }
                        }
                    }
                });
                let _ = ReleaseCapture();
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_PAINT => {
                paint(hwnd);
                return LRESULT(0);
            }
            CLOSE_CONTROLS => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_CLOSE => return LRESULT(0),
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let _ = BeginPaint(hwnd, &mut ps);
        let _ = EndPaint(hwnd, &ps);
        STATE.with_borrow_mut(|slot| {
            if let Some(s) = slot {
                let status = s.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let confirm = status.discard_confirmation;
                let hdr_notice = hdr_stop_message(&status);
                let text = if let Some(notice) = hdr_notice {
                    notice.to_owned()
                } else if confirm.is_some() {
                    "Discard recording?".to_string()
                } else {
                    status_text(&status, s.sound_enabled, false)
                };
                let short = if confirm.is_some() || hdr_notice.is_some() {
                    text.clone()
                } else {
                    status_text(&status, s.sound_enabled, true)
                };
                let minimal = if confirm.is_some() || hdr_notice.is_some() {
                    text.clone()
                } else if let Some(warning) = &status.video_warning {
                    warning.clone()
                } else {
                    let paused = if status.phase == mdcap_model::recording::Phase::Paused {
                        "Paused  "
                    } else {
                        ""
                    };
                    compact_sound_text(&status, s.sound_enabled, paused)
                };
                let index = |action| match action {
                    Some(Action::Stop | Action::Answer(true, _)) => Some(0),
                    Some(Action::Discard | Action::Answer(false, _)) => Some(1),
                    Some(Action::Pause | Action::Resume) => Some(2),
                    Some(Action::Unavailable) | None => None,
                };
                let view = mdcap_draw::RecordingControls {
                    text: &text,
                    short_text: &short,
                    minimal_text: &minimal,
                    sound_level: status.sound_level,
                    confirm: confirm.is_some(),
                    pause_label: (!mdcap_draw::recording_control_buttons_px(
                        s.bar_rect.w,
                        s.bar_rect.h,
                        s.scale as u32,
                    )[2]
                    .is_empty())
                    .then(|| pause_action(&status))
                    .flatten()
                    .map(|a| {
                        if a == Action::Pause {
                            "Pause"
                        } else {
                            "Resume"
                        }
                    }),

                    hover: index(s.hover),
                    pressed: index(s.pressed),
                };
                let presented = s
                    .draw
                    .recording_controls(s.bar_rect, s.scale as u32, &view)
                    .is_some_and(|sprite| {
                        let shown = present(hwnd, &sprite).is_ok();
                        #[cfg(test)]
                        if shown {
                            live_batch::capture(status.phase, s.scale, sprite);
                        }
                        shown
                    });
                let flipped =
                    accept_presented_confirmation(&mut s.confirm_visible, confirm, presented);
                if !presented {
                    presentation_failed_at(s, Instant::now());
                } else {
                    s.presentation_failure_since = None;
                }
                let pause = if view.pause_label.is_some() {
                    pause_action(&status)
                } else {
                    None
                };
                let changed = presented
                    && (s.pause_visible != pause
                        || s.displayed_rect.w != s.bar_rect.w
                        || s.displayed_rect.h != s.bar_rect.h
                        || s.displayed_scale != s.scale);
                if presented {
                    s.pause_visible = pause;
                    s.displayed_rect = s.bar_rect;
                    s.displayed_scale = s.scale;
                }
                if presented {
                    publish_control_points(
                        hwnd,
                        s.displayed_rect.w,
                        s.displayed_rect.h,
                        s.displayed_scale,
                        confirm.is_some(),
                        pause.is_some(),
                    );
                }
                if presented && (flipped || changed) {
                    s.flipped = Instant::now();
                    s.pressed = None;
                }
                if presented {
                    let words = spoken::words(&status, confirm.is_some(), pause);
                    mdcap_capture::window_says(hwnd.0 as isize, &words, |_| {
                        spoken::aloud(&words, &status, s.sound_enabled)
                    });
                }
            }
        });
    }
}
unsafe fn present(hwnd: HWND, sprite: &mdcap_draw::Sprite) -> windows::core::Result<()> {
    #[cfg(test)]
    if let Some(ok) = TEST_PRESENT.get() {
        return if ok {
            Ok(())
        } else {
            Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                -1,
            )))
        };
    }
    unsafe {
        let rect = sprite.rect;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.w,
                biHeight: -rect.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        let result = (|| {
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(dc, bitmap.into());
            ptr::copy_nonoverlapping(sprite.bgra.as_ptr(), bits.cast(), sprite.bgra.len());
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let result = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT {
                    x: rect.x,
                    y: rect.y,
                }),
                Some(&SIZE {
                    cx: rect.w,
                    cy: rect.h,
                }),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            result
        })();
        let _ = DeleteDC(dc);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_state() -> (State, mpsc::Receiver<Action>) {
        let status = mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(3))
            .status()
            .clone();
        let (tx, rx) = mpsc::channel();
        let state = State {
            target: Target::Display(1),
            status: Arc::new(Mutex::new(status)),
            callback: Box::new(move |action| {
                let _ = tx.send(action);
            }),
            bar: HWND::default(),
            edges: vec![],
            scale: 96,
            confirm_visible: None,
            pause_visible: None,
            last_pause_click: None,
            press_started: None,
            displayed_rect: Rect::new(0, 0, 650, 44),
            displayed_scale: 96,
            flipped: Instant::now(),
            pressed: None,
            hover: None,
            draw: mdcap_draw::Draw::recording(true),
            bar_rect: Rect::new(0, 0, 650, 44),
            edge_rects: vec![],
            shown: true,
            closing: Arc::new(AtomicBool::new(false)),
            failed: false,
            presentation_failure_since: None,
            sound_enabled: false,
        };
        (state, rx)
    }
    #[test]
    fn transient_presentation_failure_retries_before_reporting_unavailable() {
        let (mut state, rx) = test_state();
        let now = Instant::now();
        unsafe {
            presentation_failed_at(&mut state, now);
        }
        assert!(!state.failed && !state.shown && rx.try_recv().is_err());
        unsafe {
            presentation_failed_at(&mut state, now + Duration::from_secs(1));
        }
        assert!(!state.failed && rx.try_recv().is_err());
        unsafe {
            presentation_failed_at(&mut state, now + PRESENTATION_RETRY);
        }
        assert!(state.failed);
        assert_eq!(rx.try_recv().unwrap(), Action::Unavailable);
    }
    #[test]
    fn closing_controls_does_not_join_a_stuck_ui_thread() {
        let (release, blocked) = mpsc::channel::<()>();
        let ui = thread::spawn(move || {
            let _ = blocked.recv();
        });
        let status = mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(3))
            .status()
            .clone();
        let controls = Controls {
            status: Arc::new(Mutex::new(status)),
            hwnd: 0,
            closing: Arc::new(AtomicBool::new(false)),
            thread: Some(ui),
        };
        let (done, completed) = mpsc::channel();
        let dropper = thread::spawn(move || {
            drop(controls);
            let _ = done.send(());
        });
        let returned = completed.recv_timeout(Duration::from_millis(300)).is_ok();
        let _ = release.send(());
        dropper.join().unwrap();
        assert!(returned, "dropping controls waited for a stuck UI thread");
    }
    #[test]
    fn failed_presentation_does_not_change_the_hit_map() {
        let (state, _) = test_state();
        state.status.lock().unwrap().discard_confirmation = Some(7);
        STATE.replace(Some(state));
        TEST_PRESENT.set(Some(false));
        unsafe {
            paint(HWND::default());
        }
        STATE.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().confirm_visible, None));
        TEST_PRESENT.set(Some(true));
        unsafe {
            paint(HWND::default());
        }
        STATE.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().confirm_visible, Some(7)));
        TEST_PRESENT.set(None);
        STATE.replace(None);
    }

    #[test]
    fn pause_flip_and_geometry_commit_only_on_presentation() {
        let (mut state, _) = test_state();
        state.flipped = Instant::now() - Duration::from_secs(5);
        state.bar_rect = Rect::new(0, 0, 800, 44);
        state.pressed = Some(Action::Stop);
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
        STATE.replace(Some(state));
        TEST_PRESENT.set(Some(false));
        unsafe {
            paint(HWND::default());
        }
        STATE.with_borrow(|slot| {
            let s = slot.as_ref().unwrap();
            assert_eq!(s.pause_visible, None);
            assert_eq!(s.displayed_rect.w, 650);
        });
        STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().bar_rect = Rect::new(0, 0, 800, 44));
        TEST_PRESENT.set(Some(true));
        unsafe {
            paint(HWND::default());
        }
        STATE.with_borrow(|slot| {
            let s = slot.as_ref().unwrap();
            assert_eq!(s.pause_visible, Some(Action::Pause));
            assert_eq!(s.displayed_rect.w, 800);
            assert_eq!(s.pressed, None);
            assert!(s.flipped.elapsed() < FLIP_GUARD);
        });
        TEST_PRESENT.set(None);
        STATE.replace(None);
    }
    #[test]
    fn moving_the_bar_does_not_restart_the_guard_or_cancel_the_press() {
        let (mut state, _) = test_state();
        state.flipped = Instant::now() - Duration::from_secs(5);
        state.bar_rect.x += 10;
        state.pressed = Some(Action::Stop);
        STATE.replace(Some(state));
        TEST_PRESENT.set(Some(true));
        unsafe {
            paint(HWND::default());
        }
        STATE.with_borrow(|slot| {
            let s = slot.as_ref().unwrap();
            assert_eq!(s.pressed, Some(Action::Stop));
            assert!(s.flipped.elapsed() >= FLIP_GUARD);
        });
        TEST_PRESENT.set(None);
        STATE.replace(None);
    }
    #[test]
    fn full_compact_height_at_custom_dpi_keeps_pause() {
        let dpi = 106;
        let height = (176 * dpi + 48) / 96;
        let width = (300 * dpi + 48) / 96;
        let slot = mdcap_draw::recording_control_buttons_px(width, height, dpi as u32)[2];
        assert!(slot.w > 0 && slot.h > 0);
    }

    #[test]
    fn compact_fallback_keeps_stop_and_pill_stays_inside_work_area() {
        assert!(usable_bar(Rect::new(0, 0, 300, 132), 96));
        assert_eq!(
            action_at(50, 60, 96, 300, 132, None, Some(Action::Pause)),
            Some(Action::Stop)
        );
        assert_eq!(
            action_at(50, 125, 96, 300, 132, None, Some(Action::Pause)),
            Some(Action::Discard)
        );
        assert_eq!(
            bar_position(
                Target::Display(1),
                Rect::new(0, 0, 300, 132),
                Rect::new(0, 0, 300, 132),
                300,
                132,
                8
            )
            .1,
            0
        );
    }

    #[test]
    fn stale_displayed_confirmation_cannot_answer_new_prompt() {
        let (mut state, rx) = test_state();
        state.confirm_visible = Some(7);
        state.pressed = Some(Action::Answer(true, 7));
        state.status.lock().unwrap().discard_confirmation = Some(8);
        STATE.replace(Some(state));
        let point = LPARAM((20 << 16) | 460);
        unsafe {
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
        }
        assert!(rx.try_recv().is_err());
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            state.pressed = Some(Action::Answer(true, 7));
            state.status.lock().unwrap().discard_confirmation = Some(7);
        });
        unsafe {
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
        }
        assert_eq!(rx.try_recv().unwrap(), Action::Answer(true, 7));
        STATE.replace(None);
    }
    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn minimized_window_hides_and_restores_recording_bar() {
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("mdcap minimize test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100,
                100,
                500,
                300,
                None,
                None,
                Some(GetModuleHandleW(None).unwrap().into()),
                None,
            )
            .unwrap();
            let (pid, created_at) = mdcap_capture::process_identity().unwrap();
            let target = Target::Window {
                handle: hwnd.0 as usize as u64,
                process: mdcap_model::recording::ProcessIdentity { pid, created_at },
            };
            let status =
                mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(3))
                    .status()
                    .clone();
            let (tx, rx) = mpsc::channel();
            let controls = Controls::start(target, status, false, move |action| {
                let _ = tx.send(action);
            })
            .unwrap();
            let bar = HWND(controls.hwnd as *mut _);
            let wait = |visible: bool| {
                let deadline = Instant::now() + Duration::from_secs(4);
                while IsWindowVisible(bar).as_bool() != visible && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(20));
                }
                IsWindowVisible(bar).as_bool() == visible
            };
            assert!(wait(true));
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
            let hidden = wait(false);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let restored = wait(true);
            drop(controls);
            let _ = DestroyWindow(hwnd);
            assert!(hidden && restored, "bar did not return after restore");
            assert!(!rx.try_iter().any(|action| action == Action::Unavailable));
        }
    }
    #[test]
    fn formatting() {
        assert_eq!(format_time(0), "0:00");
        assert_eq!(format_time(36_610_000_000), "1:01:01");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1048576), "1.0 MB");
    }
    #[test]
    fn narrow_high_dpi_bar_uses_compact_layout() {
        assert!(usable_bar(Rect::new(0, 0, 480, 1000), 288));
        assert!(!usable_bar(Rect::new(0, 0, 300, 1000), 288));
        assert!(usable_bar(Rect::new(0, 0, 1080, 1000), 288));
        assert_eq!(mdcap_draw::recording_controls_height(160), 176);
        assert_eq!(
            action_at(240, 180, 288, 480, 396, Some(9), None),
            Some(Action::Answer(true, 9))
        );
        assert_eq!(
            action_at(240, 312, 288, 480, 396, Some(9), None),
            Some(Action::Answer(false, 9))
        );
    }
    #[test]
    fn presentation_suppresses_controls_for_every_target() {
        let targets = [
            Target::Display(1),
            Target::Region {
                display: 1,
                rect: Rect::new(0, 0, 100, 100),
            },
        ];
        for target in targets {
            assert!(suppress_controls(target, QUNS_PRESENTATION_MODE));
            assert!(suppress_controls(target, QUNS_RUNNING_D3D_FULL_SCREEN));
        }
    }
    #[test]
    fn placement_uses_side_space_and_clips_frame_to_work_area() {
        let work = Rect::new(0, 0, 1920, 1040);
        let target = Target::Region {
            display: 1,
            rect: Rect::new(0, 0, 400, 1040),
        };
        assert_eq!(
            bar_position(target, Rect::new(0, 0, 400, 1040), work, 650, 44, 8),
            (408, 0)
        );
        let edges = frame_edges(Rect::new(0, 0, 400, 1040), work, 2);
        assert!(edges[0].is_none());
        assert!(edges[1].is_none());
        assert!(edges[2].is_none());
        assert_eq!(edges[3], Some(Rect::new(400, 0, 2, 1040)));
    }
    #[test]
    fn hdr_stop_message_takes_precedence_until_the_clip_is_saved() {
        use mdcap_model::recording::{Phase, Reason, Recorder, SessionToken};
        let mut status = Recorder::new(SessionToken(1)).status().clone();
        status.phase = Phase::Stopping;
        status.reason = Some(Reason::HdrModeChanged);
        status.video_warning = Some("HEVC unavailable · H.264 SDR".into());
        assert_eq!(
            hdr_stop_message(&status),
            Some("HDR mode changed · stopping")
        );
        status.phase = Phase::Finished;
        assert_eq!(hdr_stop_message(&status), Some("HDR mode changed · saved"));
    }

    #[test]
    fn status_text_reflects_sound_level() {
        let mut status =
            mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(1))
                .status()
                .clone();
        assert!(status_text(&status, false, false).contains("Sound off"));
        assert!(status_text(&status, true, false).contains("Sound --"));
        status.sound_level = Some(74);
        assert!(status_text(&status, true, false).contains("Sound 74%"));
        assert_eq!(status_text(&status, true, true), "0:00 Sound 74%");
        status.phase = mdcap_model::recording::Phase::Paused;
        status.elapsed_100ns = 120_000_000;
        status.sound_warning = Some("lost".into());
        for compact in [false, true] {
            let text = status_text(&status, true, compact);
            assert!(
                text.contains("Paused") && text.contains("Sound warning") && text.contains("0:12")
            );
            status.reason = Some(mdcap_model::recording::Reason::TargetMinimized);
            assert!(status_text(&status, true, compact).starts_with("Paused – window hidden"));
            status.reason = None;
        }
    }
    #[test]
    fn compact_status_shows_why_application_audio_is_silent() {
        use mdcap_model::recording::{APPLICATION_SOUND_EXITED, APPLICATION_SOUND_UNAVAILABLE};

        let mut status =
            mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(1))
                .status()
                .clone();
        status.sound_warning = Some(format!(
            "{APPLICATION_SOUND_UNAVAILABLE} (activation timed out)."
        ));
        assert!(status_text(&status, true, true).starts_with("App audio unavailable"));
        status.sound_warning = Some(format!("{APPLICATION_SOUND_EXITED} Its audio is silent."));
        assert!(status_text(&status, true, true).starts_with("App exited"));
    }

    #[test]
    fn paused_elapsed_label_uses_the_frozen_recorder_time() {
        let mut status =
            mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(1))
                .status()
                .clone();
        status.phase = mdcap_model::recording::Phase::Paused;
        status.elapsed_100ns = 120_000_000;
        let before = status_text(&status, false, false);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(status_text(&status, false, false), before);
    }
    #[test]
    fn excludes_only_on_supported_windows_builds() {
        assert!(!exclusion_supported(19040));
        assert!(exclusion_supported(19041));
    }
    #[test]
    fn published_control_points_hit_the_buttons_they_name() {
        let unpack = |value: usize| (((value - 1) & 0xffff) as i32, ((value - 1) >> 16) as i32);
        for (width, height, dpi) in [
            (650, 44, 96),
            (975, 66, 144),
            (300, 132, 96),
            (480, 396, 288),
        ] {
            let [stop, discard, pause] = control_points(width, height, dpi, false, true);
            let (x, y) = unpack(stop);
            assert_eq!(
                action_at(x, y, dpi, width, height, None, Some(Action::Pause)),
                Some(Action::Stop)
            );
            let (x, y) = unpack(discard);
            assert_eq!(
                action_at(x, y, dpi, width, height, None, Some(Action::Pause)),
                Some(Action::Discard)
            );
            if pause != 0 {
                let (x, y) = unpack(pause);
                assert_eq!(
                    action_at(x, y, dpi, width, height, None, Some(Action::Pause)),
                    Some(Action::Pause)
                );
            }
            // No Pause offered: nothing is published for it.
            assert_eq!(control_points(width, height, dpi, false, false)[2], 0);
            // While the discard question is shown a driver must not find Stop or Pause.
            assert_eq!(control_points(width, height, dpi, true, true), [0, 0, 0]);
        }
        assert_eq!(control_point(0, 0), 1);
    }

    #[test]
    fn buttons_confirm_and_cancel() {
        assert_eq!(
            action_at(460, 20, 96, 650, 44, None, None),
            Some(Action::Stop)
        );
        assert_eq!(action_at(532, 20, 96, 650, 44, None, None), None);
        assert_eq!(action_at(460, 0, 96, 650, 44, None, None), None);
        assert_eq!(
            action_at(550, 20, 96, 650, 44, None, None),
            Some(Action::Discard)
        );
        assert_eq!(
            action_at(690, 30, 144, 975, 66, Some(7), None),
            Some(Action::Answer(true, 7))
        );
        assert_eq!(
            action_at(550, 20, 96, 650, 44, Some(7), None),
            Some(Action::Answer(false, 7))
        );
        assert_eq!(action_at(100, 20, 96, 650, 44, Some(7), None), None);
        assert_eq!(
            action_at(160, 60, 96, 300, 132, None, None),
            Some(Action::Stop)
        );
        assert_eq!(
            action_at(250, 100, 96, 300, 132, Some(7), None),
            Some(Action::Answer(false, 7))
        );
    }
    #[test]
    fn pause_state_and_shared_hit_bounds() {
        use mdcap_model::recording::Phase;
        let mut status =
            mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(1))
                .status()
                .clone();
        for (phase, expected) in [
            (Phase::Starting, None),
            (Phase::Running, Some(Action::Pause)),
            (Phase::Paused, Some(Action::Resume)),
            (Phase::Stopping, None),
            (Phase::Discarding, None),
        ] {
            status.phase = phase;
            assert_eq!(pause_action(&status), expected);
        }
        status.phase = Phase::Running;
        status.discard_confirmation = Some(5);
        assert_eq!(pause_action(&status), None);
        for (x, y, dpi, width, height) in [(400, 20, 96, 650, 44), (240, 462, 288, 480, 528)] {
            assert_eq!(
                action_at(x, y, dpi, width, height, None, Some(Action::Pause)),
                Some(Action::Pause)
            );
            assert_eq!(
                action_at(x, y, dpi, width, height, Some(5), Some(Action::Pause)),
                None
            );
        }
    }
    #[test]
    fn pause_click_is_single_and_debounced() {
        let (mut state, rx) = test_state();
        state.bar_rect = Rect::new(0, 0, 650, 44);
        state.flipped = Instant::now() - FLIP_GUARD;
        state.pause_visible = Some(Action::Pause);
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
        STATE.replace(Some(state));
        let point = LPARAM((20 << 16) | 400);
        unsafe {
            bar_proc(HWND::default(), WM_LBUTTONDOWN, WPARAM(0), point);
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
        }
        assert_eq!(rx.try_recv().unwrap(), Action::Pause);
        STATE.with_borrow_mut(|slot| {
            let s = slot.as_mut().unwrap();
            s.pause_visible = Some(Action::Resume);
            s.status.lock().unwrap().phase = mdcap_model::recording::Phase::Paused;
        });
        unsafe {
            bar_proc(HWND::default(), WM_LBUTTONDOWN, WPARAM(0), point);
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
        }
        assert!(rx.try_recv().is_err());
        STATE.replace(None);
    }
    #[test]
    fn debounce_uses_press_time_even_when_release_is_delayed() {
        assert!(pause_press_allowed(1000, None, 500));
        assert!(!pause_press_allowed(1400, Some(1000), 500));
        assert!(!pause_press_allowed(1800, Some(1500), 500));
        assert!(pause_press_allowed(2300, Some(1800), 500));
        assert!(pause_press_allowed(300, Some(u32::MAX - 300), 500));
    }
    #[test]
    fn message_handler_debounces_delayed_release_and_repeated_clicks() {
        let (mut state, rx) = test_state();
        state.flipped = Instant::now() - FLIP_GUARD;
        state.pause_visible = Some(Action::Pause);
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
        STATE.replace(Some(state));
        let point = LPARAM((20 << 16) | 400);
        let click = |down, up| unsafe {
            TEST_MOUSE_TIME.set(Some(down));
            bar_proc(HWND::default(), WM_LBUTTONDOWN, WPARAM(0), point);
            TEST_MOUSE_TIME.set(Some(up));
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
        };
        let interval = unsafe { GetDoubleClickTime() };
        click(1000, 1010);
        assert_eq!(rx.try_recv().unwrap(), Action::Pause);
        STATE.with_borrow_mut(|slot| {
            let s = slot.as_mut().unwrap();
            s.pause_visible = Some(Action::Resume);
            s.status.lock().unwrap().phase = mdcap_model::recording::Phase::Paused;
        });
        click(1011, 1010 + interval + 100);
        assert!(rx.try_recv().is_err());
        click(1011 + interval + 100, 1020 + interval + 100);
        assert!(rx.try_recv().is_err());
        click(1020 + interval * 2 + 100, 1021 + interval * 2 + 100);
        assert_eq!(rx.try_recv().unwrap(), Action::Resume);
        TEST_MOUSE_TIME.set(None);
        STATE.replace(None);
    }
    #[test]
    fn stale_displayed_pause_and_confirmation_cannot_dispatch_toggle() {
        let (mut state, rx) = test_state();
        state.flipped = Instant::now() - FLIP_GUARD;
        state.pause_visible = Some(Action::Pause);
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Paused;
        STATE.replace(Some(state));
        let point = LPARAM((20 << 16) | 400);
        unsafe {
            bar_proc(HWND::default(), WM_LBUTTONDOWN, WPARAM(0), point);
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
        }
        assert!(rx.try_recv().is_err());
        STATE.with_borrow_mut(|slot| {
            let s = slot.as_mut().unwrap();
            s.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
            s.status.lock().unwrap().discard_confirmation = Some(9);
        });
        unsafe {
            bar_proc(HWND::default(), WM_LBUTTONDOWN, WPARAM(0), point);
            bar_proc(HWND::default(), WM_LBUTTONUP, WPARAM(0), point);
        }
        assert!(rx.try_recv().is_err());
        STATE.replace(None);
    }
    #[test]
    fn bar_uses_target_display_and_stays_on_screen() {
        let display = Rect::new(-1920, 0, 1920, 1080);
        let target = Target::Region {
            display: 7,
            rect: Rect::new(0, 0, 400, 200),
        };
        assert_eq!(
            bar_position(target, Rect::new(-1000, 900, 400, 150), display, 650, 44, 8),
            (-1000, 848)
        );
        assert_eq!(
            bar_position(target, Rect::new(-200, 10, 200, 100), display, 650, 44, 8),
            (-650, 118)
        );
        assert_eq!(
            bar_position(Target::Display(7), display, display, 650, 44, 8),
            (-1285, 8)
        );
        assert_eq!(
            bar_position(target, display, display, 650, 44, 8),
            (-1920, 0)
        );
    }
}
