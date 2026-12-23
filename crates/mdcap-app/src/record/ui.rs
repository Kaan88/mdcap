//! Recorder-owned, capture-excluded controls. This thread and its timer exist only during a take.
use mdcap_draw::{
    Draw,
    bar::{self, Bar},
    look::RED,
    running::{Resting, Run, Running},
    scene::{Frame, Screen, covers, frame_strips},
};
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
/// The clock's timer, and the one after which the bar of a whole display rests.
const CLOCK: usize = 1;
const REST: usize = 2;
const REST_AFTER_MS: u32 = 2000;
/// How thick the frame's line is.
const FRAME: f32 = 2.;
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
/// What the bar's window shows.
#[derive(Clone, Debug)]
enum Face {
    Bar(Bar<Run>),
    /// A whole display's bar once the pointer has left it.
    Resting(Resting),
}
impl Face {
    fn rect(&self) -> mdshared_ui::gfx::Rect {
        match self {
            Self::Bar(bar) => bar.rect(),
            Self::Resting(pill) => pill.rect,
        }
    }
}
/// The controls as they were presented last. The pointer is matched against these, never
/// against what is still to be shown.
#[derive(Clone, Debug)]
struct Shown {
    screen: Screen,
    face: Face,
    /// The window's rectangle: the bar with its edge, without its shadow.
    window: Rect,
}
impl Shown {
    fn of(screen: Screen, face: Face) -> Self {
        Self {
            window: screen.device(face.rect().inset(-1.)),
            screen,
            face,
        }
    }
    /// A point of the window in the display's logical pixels.
    fn point(&self, x: i32, y: i32) -> (f32, f32) {
        let at = Pt::new(self.window.x + x, self.window.y + y);
        self.screen.point(at)
    }
    /// The control under a point of the window, also one that only has a tooltip.
    fn over(&self, x: i32, y: i32) -> Option<Run> {
        let (x, y) = self.point(x, y);
        match &self.face {
            Face::Bar(bar) => bar.over(x, y),
            Face::Resting(_) => None,
        }
    }
    /// The centre of a control in the window, where it is offered.
    fn centre(&self, key: Run) -> Option<(i32, i32)> {
        let Face::Bar(bar) = &self.face else {
            return None;
        };
        let r = bar.item(key)?;
        bar.hit(r.cx(), r.cy())?;
        let r = self.screen.device(r);
        Some((r.x + r.w / 2 - self.window.x, r.y + r.h / 2 - self.window.y))
    }
}
struct State {
    target: Target,
    status: Arc<Mutex<Status>>,
    callback: Callback,
    bar: HWND,
    /// The bar's shadow and its tooltip: the mouse goes through both.
    shade: HWND,
    tip: HWND,
    edges: Vec<HWND>,
    /// Where the bar belongs: what is recorded, and its display.
    place: Option<(Rect, Screen)>,
    displayed: Option<Shown>,
    /// What the shade shows, so that it is painted only when the bar moves or changes size.
    shaded: Option<Rect>,
    tipped: Option<Run>,
    confirm_visible: Option<u64>,
    pause_visible: Option<Action>,
    last_pause_click: Option<u32>,
    press_started: Option<u32>,
    flipped: Instant,
    pressed: Option<Action>,
    hover: Option<Run>,
    /// The pointer is on the bar.
    inside: bool,
    /// The bar of a whole display has been left alone for long enough.
    rests: bool,
    draw: Draw,
    edge_rects: Vec<Option<Rect>>,
    /// The frame that the edges show.
    framed: Option<(Rect, bool)>,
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
/// What the bar says about the sound when it is not as asked for, and whether it is gone.
fn sound_warning(status: &Status) -> Option<(String, bool)> {
    use mdcap_model::recording::{
        APPLICATION_SOUND_EXITED, APPLICATION_SOUND_INTERRUPTED, APPLICATION_SOUND_LATE,
        APPLICATION_SOUND_PENDING, APPLICATION_SOUND_UNAVAILABLE, APPLICATION_SOUND_UNTIMED,
    };

    let detail = status.sound_warning.as_deref()?;
    let program = status.sound_application.as_deref();
    let named = |words: &str| match program {
        Some(name) => format!("{words} from {name}"),
        None => words.to_owned(),
    };
    Some(if detail.starts_with(APPLICATION_SOUND_UNTIMED) {
        (named("Sound is incomplete"), false)
    } else if detail.starts_with(APPLICATION_SOUND_INTERRUPTED) {
        (named("Sound was interrupted"), true)
    } else if detail.starts_with(APPLICATION_SOUND_EXITED) {
        (format!("{} closed", program.unwrap_or("The program")), true)
    } else if detail.starts_with(APPLICATION_SOUND_UNAVAILABLE) {
        (named("No sound"), true)
    } else if detail.starts_with(APPLICATION_SOUND_PENDING) {
        ("Sound is opening".into(), false)
    } else if detail.starts_with(APPLICATION_SOUND_LATE) {
        ("Sound started late".into(), false)
    } else {
        ("Sound warning".into(), true)
    })
}

/// The words after the time: what is not as usual, the most important first.
fn state_words(status: &Status) -> (String, bool) {
    use mdcap_model::recording::{Phase, Reason};
    if let Some(stopping) = hdr_stop_message(status) {
        return (stopping.into(), true);
    }
    let hidden = status.reason == Some(Reason::TargetMinimized);
    let paused = (status.phase == Phase::Paused).then(|| {
        if hidden {
            "Paused: window hidden"
        } else {
            "Paused"
        }
        .to_owned()
    });
    let sound = sound_warning(status).map(|(words, _)| words);
    let warn = status.video_warning.is_some() || hidden || sound.is_some();
    let words: Vec<_> = [status.video_warning.clone(), paused, sound]
        .into_iter()
        .flatten()
        .collect();
    (words.join(" · "), warn)
}

/// The bar for a status. `size` is what is recorded, in device pixels.
fn running(status: &Status, sound_enabled: bool, size: (i32, i32)) -> Running {
    use mdcap_model::recording::Phase;
    let (state, warn) = state_words(status);
    let source = status.sound_application.as_deref().unwrap_or("Sound");
    let mut facts = vec![
        format!("{} × {}", size.0, size.1),
        format_size(status.durable.bytes),
        format!("Safe up to {}", format_time(status.durable.end_100ns)),
    ];
    match status.dropped_frames {
        0 => {}
        1 => facts.push("1 frame dropped".into()),
        n => facts.push(format!("{n} frames dropped")),
    }
    facts.push(match status.sound_level {
        _ if !sound_enabled => "No sound".into(),
        Some(level) => format!("{source} {level}%"),
        None => format!("{source} --"),
    });
    Running {
        time: format_time(status.elapsed_100ns),
        facts: facts.join(" · "),
        state,
        warn,
        paused: status.phase == Phase::Paused,
        level: sound_enabled.then(|| status.sound_level.unwrap_or(0)),
        lost: sound_enabled && sound_warning(status).is_some_and(|(_, lost)| lost),
        pause: pause_action(status).is_some(),
        confirm: status.discard_confirmation.is_some(),
    }
}

fn hdr_stop_message(status: &Status) -> Option<&'static str> {
    use mdcap_model::recording::{Phase, Reason};
    (status.reason == Some(Reason::HdrModeChanged)).then_some(if status.phase == Phase::Finished {
        "HDR mode changed · saved"
    } else {
        "HDR mode changed · stopping"
    })
}
/// What a press on a control does, as the controls stand on screen.
fn action_of(key: Run, confirm: Option<u64>, pause: Option<Action>) -> Option<Action> {
    match (key, confirm) {
        (Run::Throw, Some(id)) => Some(Action::Answer(true, id)),
        (Run::Keep, Some(id)) => Some(Action::Answer(false, id)),
        (Run::Stop, None) => Some(Action::Stop),
        (Run::Discard, None) => Some(Action::Discard),
        (Run::Pause, None) => pause,
        _ => None,
    }
}
fn action_at(
    shown: &Shown,
    x: i32,
    y: i32,
    confirm: Option<u64>,
    pause: Option<Action>,
) -> Option<Action> {
    let Face::Bar(bar) = &shown.face else {
        return None;
    };
    let (x, y) = shown.point(x, y);
    action_of(bar.hit(x, y)?, confirm, pause)
}
impl State {
    fn action_at(&self, x: i32, y: i32) -> Option<Action> {
        let shown = self.displayed.as_ref()?;
        action_at(shown, x, y, self.confirm_visible, self.pause_visible)
    }
}
/// The window properties that tell a test driver where the controls are, so it can click them
/// without knowing the layout: `mdcap.control.stop`, `.discard` and `.pause`, and `.keep` and
/// `.throw` for the discard question, each hold the centre of that button as presented, in
/// client pixels, packed by [`control_point`]. A property is zero while its button is not
/// offered (Pause outside Running and Paused; the first three while the question is shown; all
/// of them while a whole display's bar rests, which the pointer opens).
const CONTROL_PROPERTIES: [PCWSTR; 5] = [
    w!("mdcap.control.stop"),
    w!("mdcap.control.discard"),
    w!("mdcap.control.pause"),
    w!("mdcap.control.keep"),
    w!("mdcap.control.throw"),
];

/// A client point as a property value: `1 + x + (y << 16)`, never zero for a real point.
fn control_point(x: i32, y: i32) -> usize {
    1 + (x.clamp(0, 0x7fff) as usize) + ((y.clamp(0, 0x7fff) as usize) << 16)
}

/// The property values for the layout the hit test uses.
fn control_points(shown: &Shown) -> [usize; 5] {
    [Run::Stop, Run::Discard, Run::Pause, Run::Keep, Run::Throw]
        .map(|key| shown.centre(key).map_or(0, |(x, y)| control_point(x, y)))
}

unsafe fn publish_control_points(hwnd: HWND, shown: &Shown) {
    for (name, value) in CONTROL_PROPERTIES.into_iter().zip(control_points(shown)) {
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
/// Lays the controls out where they belong: the bar hangs on what is recorded, a whole display's
/// is a pill at its top. None where the work area cannot hold even the least form.
fn lay(
    draw: &mut Draw,
    target: Target,
    (r, screen): (Rect, Screen),
    view: &Running,
    rests: bool,
) -> Option<Shown> {
    let work = screen.work();
    let measure = |f, s, t: &str| draw.measure(screen.dpi, f, s, t);
    let whole = matches!(target, Target::Display(_));
    if whole && rests {
        let pill = Resting::new(view.time.clone(), view.paused, work, measure);
        return Some(Shown::of(screen, Face::Resting(pill)));
    }
    let bar = view.layout(work.w - 2. * bar::EDGE, measure);
    if bar.rect().w > work.w || work.h < bar::HEIGHT + bar::EDGE {
        return None;
    }
    let bar = if whole {
        let x = (work.cx() - bar.rect().w / 2.).max(work.x).round();
        bar.round().at(x, work.y + bar::EDGE, false)
    } else {
        // Only what of it is on this display counts; the rest has no room for controls.
        let r = screen.logical(r.intersect(screen.rect).unwrap_or(r));
        bar.on(r, work, FRAME)
    };
    Some(Shown::of(screen, Face::Bar(bar)))
}
/// The frame's strips round what is recorded, inside the work area. A whole display has none.
fn frame_edges(r: Rect, screen: &Screen) -> [Option<Rect>; 4] {
    if covers(screen, r) {
        return [None; 4];
    }
    frame_strips(screen, &frame(r, false)).map(|strip| strip.intersect(screen.work))
}
fn frame(r: Rect, paused: bool) -> Frame {
    Frame {
        dashed: paused,
        ..Frame::new(r, FRAME, if paused { [255; 3] } else { RED })
    }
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
            w!("mdcap recording controls: Stop, Discard"),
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
            // Its own class, so that the four edges can be told from it.
            (
                w!("mdcap record-shade"),
                Some(edge_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            ),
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
        // The shade first, so that the bar lies over it.
        let shade = create(w!("mdcap record-shade"), true)?;
        let bar = match create(w!("mdcap record-bar"), false) {
            Ok(bar) => bar,
            Err(error) => {
                let _ = DestroyWindow(shade);
                return Err(error);
            }
        };
        let tip = match create(w!("mdcap record-shade"), true) {
            Ok(tip) => tip,
            Err(error) => {
                let _ = DestroyWindow(shade);
                let _ = DestroyWindow(bar);
                return Err(error);
            }
        };
        let mut edges = Vec::new();
        if !matches!(target, Target::Display(_)) {
            for _ in 0..4 {
                match create(w!("mdcap record-edge"), true) {
                    Ok(edge) => edges.push(edge),
                    Err(e) => {
                        for edge in edges {
                            let _ = DestroyWindow(edge);
                        }
                        for window in [bar, shade, tip] {
                            let _ = DestroyWindow(window);
                        }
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
            shade,
            tip,
            edges,
            place: None,
            displayed: None,
            shaded: None,
            tipped: None,
            confirm_visible: None,
            pause_visible: None,
            last_pause_click: None,
            press_started: None,
            flipped: Instant::now()
                .checked_sub(FLIP_GUARD)
                .unwrap_or_else(Instant::now),
            pressed: None,
            hover: None,
            inside: false,
            rests: false,
            draw: Draw::system(
                mdshared_ui::platform::system_is_dark(),
                mdshared_ui::platform::system_high_contrast(),
            ),
            edge_rects: Vec::new(),
            framed: None,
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
        SetTimer(Some(bar), REST, REST_AFTER_MS, None);
        if SetTimer(Some(bar), CLOCK, 1000, None) == 0 {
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
                let _ = KillTimer(Some(s.bar), CLOCK);
                let _ = KillTimer(Some(s.bar), REST);
                for edge in s.edges {
                    let _ = DestroyWindow(edge);
                }
                for window in [s.bar, s.shade, s.tip] {
                    let _ = DestroyWindow(window);
                }
            }
        });
    }
}
fn suppress_controls(_target: Target, state: QUERY_USER_NOTIFICATION_STATE) -> bool {
    state == QUNS_PRESENTATION_MODE || state == QUNS_RUNNING_D3D_FULL_SCREEN
}

unsafe fn controls_failed(s: &mut State) {
    if s.failed {
        return;
    }
    s.failed = true;
    unsafe {
        hide_temporarily(s);
    }
    (s.callback)(Action::Unavailable);
}

unsafe fn hide_temporarily(s: &mut State) {
    s.pressed = None;
    s.tipped = None;
    unsafe {
        for window in s.edges.iter().chain([&s.bar, &s.shade, &s.tip]) {
            let _ = ShowWindow(*window, SW_HIDE);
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
        s.edge_rects.clear();
        s.shaded = None;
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
            let screen = Screen {
                rect: display.rect,
                work,
                dpi: display.dpi.max(96),
            };
            if s.place != Some((r, screen)) {
                if s.place.is_none_or(|(_, old)| old.dpi != screen.dpi) {
                    s.edge_rects.clear();
                }
                s.place = Some((r, screen));
                // The bar's own window goes to its place with its next picture.
                let _ = InvalidateRect(Some(s.bar), None, false);
            }
            let view = running(
                &s.status.lock().unwrap_or_else(|e| e.into_inner()),
                s.sound_enabled,
                (r.w, r.h),
            );
            if lay(&mut s.draw, s.target, (r, screen), &view, s.rests).is_none() {
                s.presentation_failure_since = None;
                hide_temporarily(s);
                return;
            }
            let paused = view.paused;
            if s.framed != Some((r, paused)) {
                s.edge_rects.clear();
            }
            let new_edges = frame_edges(r, &screen);
            let mut edge_failed = false;
            for (i, (hwnd, next)) in s.edges.iter().zip(new_edges).enumerate() {
                if s.edge_rects.get(i) == Some(&next) {
                    continue;
                }
                let Some(next) = next else {
                    let _ = ShowWindow(*hwnd, SW_HIDE);
                    continue;
                };
                // Presenting a picture also puts its window in its place.
                if !s
                    .draw
                    .frame_strip(&screen, &frame(r, paused), next)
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
            s.framed = Some((r, paused));
            let hidden = SHQueryUserNotificationState()
                .is_ok_and(|state| suppress_controls(s.target, state));
            if s.shown == hidden {
                for window in [s.shade, s.bar] {
                    let _ = ShowWindow(window, if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
                if hidden {
                    let _ = ShowWindow(s.tip, SW_HIDE);
                    s.tipped = None;
                }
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
                if w.0 == REST {
                    let _ = KillTimer(Some(hwnd), REST);
                    STATE.with_borrow_mut(|slot| {
                        if let Some(s) = slot {
                            s.rests = !s.inside && matches!(s.target, Target::Display(_));
                        }
                    });
                } else {
                    place();
                }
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
                    // A pause also changes the frame.
                    place();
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
                let changed = STATE.with_borrow_mut(|slot| {
                    slot.as_mut().is_some_and(|s| {
                        let (x, y) = point_of(l);
                        let hover = s.displayed.as_ref().and_then(|shown| shown.over(x, y));
                        let changed = s.hover != hover || s.rests;
                        (s.hover, s.inside, s.rests) = (hover, true, false);
                        changed
                    })
                });
                let _ = KillTimer(Some(hwnd), REST);
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                STATE.with_borrow_mut(|slot| {
                    if let Some(s) = slot {
                        (s.hover, s.inside) = (None, false);
                    }
                });
                SetTimer(Some(hwnd), REST, REST_AFTER_MS, None);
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
                        let (x, y) = point_of(l);
                        s.pressed = s.action_at(x, y);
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
                        let (x, y) = point_of(l);
                        let hit = s.action_at(x, y);
                        let started = s.press_started.take();
                        let previous = s.last_pause_click;
                        let on_pause = |shown: &Shown| shown.over(x, y) == Some(Run::Pause);
                        if s.displayed.as_ref().is_some_and(on_pause) {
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
/// A mouse message's point in its window.
fn point_of(l: LPARAM) -> (i32, i32) {
    let word = |v: u32| (v & 0xffff) as i16 as i32;
    (word(l.0 as u32), word(l.0 as u32 >> 16))
}
unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let _ = BeginPaint(hwnd, &mut ps);
        let _ = EndPaint(hwnd, &ps);
        STATE.with_borrow_mut(|slot| {
            if let Some(s) = slot
                && let Some(at) = s.place
            {
                show(hwnd, s, at);
            }
        });
    }
}
/// Lays the controls out for the status as it is now and presents them. What can be pressed
/// changes only once the new picture is on screen.
unsafe fn show(hwnd: HWND, s: &mut State, (r, screen): (Rect, Screen)) {
    unsafe {
        let status = s.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let confirm = status.discard_confirmation;
        let view = running(&status, s.sound_enabled, (r.w, r.h));
        // A question and a warning are not left to be found under the pointer.
        let rests = s.rests && !view.confirm && !view.warn;
        let Some(shown) = lay(&mut s.draw, s.target, (r, screen), &view, rests) else {
            return;
        };
        let pressed = s.pressed.and_then(|action| {
            [Run::Stop, Run::Discard, Run::Pause, Run::Keep, Run::Throw]
                .into_iter()
                .find(|&key| action_of(key, s.confirm_visible, s.pause_visible) == Some(action))
        });
        let state = bar::State {
            hover: s.hover,
            pressed,
            ..Default::default()
        };
        // The shadow is a window of its own: on the bar's it would take the clicks round it.
        let sprites = match &shown.face {
            Face::Bar(bar) => s.draw.running(&screen, bar, &state, shown.window),
            Face::Resting(pill) => s.draw.resting(&screen, pill, shown.window),
        };
        let presented = sprites.is_some_and(|sprite| {
            let presented = present(hwnd, &sprite).is_ok();
            #[cfg(test)]
            if presented {
                live_batch::capture(status.phase, screen.dpi as i32, sprite);
            }
            presented
        });
        if !presented {
            presentation_failed_at(s, Instant::now());
            return;
        }
        s.presentation_failure_since = None;
        if s.shaded != Some(shown.window) {
            let shade = match &shown.face {
                Face::Bar(bar) => s.draw.shade(&screen, bar.bounds(), |p, pal, hc| {
                    bar.draw_ground(p, pal, hc);
                }),
                Face::Resting(pill) => s.draw.shade(&screen, pill.bounds(), |p, pal, hc| {
                    pill.draw_ground(p, pal, hc);
                }),
            };
            if shade.is_some_and(|shade| present(s.shade, &shade).is_ok()) {
                s.shaded = Some(shown.window);
                if s.shown {
                    let _ = ShowWindow(s.shade, SW_SHOWNOACTIVATE);
                }
            }
        }
        let pause = pause_action(&status);
        let flipped = accept_presented_confirmation(&mut s.confirm_visible, confirm, true);
        let changed = s.pause_visible != pause
            || s.displayed.as_ref().is_none_or(|old| {
                (old.window.w, old.window.h) != (shown.window.w, shown.window.h)
                    || old.screen.dpi != screen.dpi
            });
        s.pause_visible = pause;
        publish_control_points(hwnd, &shown);
        show_tip(s, &shown);
        s.displayed = Some(shown);
        if flipped || changed {
            s.flipped = Instant::now();
            s.pressed = None;
            let _ = SetWindowTextW(hwnd, title(confirm.is_some(), pause));
        }
    }
}
/// What a screen reader says of the bar.
fn title(confirm: bool, pause: Option<Action>) -> PCWSTR {
    match pause {
        _ if confirm => w!("mdcap recording controls: Discard this recording? Keep, Discard"),
        Some(Action::Pause) => w!("mdcap recording controls: Pause, Stop, Discard"),
        Some(Action::Resume) => w!("mdcap recording controls: Resume, Stop, Discard"),
        _ => w!("mdcap recording controls: Stop, Discard"),
    }
}
/// The tooltip of the control under the pointer, in a window the mouse goes through.
unsafe fn show_tip(s: &mut State, shown: &Shown) {
    let tip = match (&shown.face, s.hover) {
        (Face::Bar(bar), Some(key)) if s.shown && s.pressed.is_none() => bar.tip(key),
        _ => None,
    };
    let sprite = tip.and_then(|tip| s.draw.tip(&shown.screen, tip));
    unsafe {
        match sprite {
            Some(sprite) if present(s.tip, &sprite).is_ok() => {
                s.tipped = s.hover;
                let _ = ShowWindow(s.tip, SW_SHOWNOACTIVATE);
            }
            _ if s.tipped.take().is_some() => {
                let _ = ShowWindow(s.tip, SW_HIDE);
            }
            _ => {}
        }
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
    const WORK: Rect = Rect::new(0, 0, 1920, 1040);
    fn screen(rect: Rect, dpi: u32) -> Screen {
        Screen {
            rect,
            work: rect,
            dpi,
        }
    }
    fn fresh() -> Status {
        mdcap_model::recording::Recorder::new(mdcap_model::recording::SessionToken(3))
            .status()
            .clone()
    }
    /// The controls of `status` on a region of a display with this work area.
    fn shown(status: &Status, r: Rect, work: Rect, dpi: u32) -> Option<Shown> {
        let target = Target::Region {
            display: 1,
            rect: r,
        };
        let view = running(status, true, (r.w, r.h));
        let screen = screen(work, dpi);
        lay(&mut Draw::new(true), target, (r, screen), &view, false)
    }
    fn at(shown: &Shown, key: Run) -> (i32, i32) {
        let Face::Bar(bar) = &shown.face else {
            panic!("the bar rests");
        };
        let r = shown.screen.device(bar.item(key).unwrap());
        (
            r.x + r.w / 2 - shown.window.x,
            r.y + r.h / 2 - shown.window.y,
        )
    }
    fn param((x, y): (i32, i32)) -> LPARAM {
        LPARAM(((y << 16) | x) as isize)
    }
    /// Shows the state as a paint does, so that its controls can be pressed.
    fn painted(state: State) {
        STATE.replace(Some(state));
        TEST_PRESENT.set(Some(true));
        unsafe {
            paint(HWND::default());
        }
        TEST_PRESENT.set(None);
        STATE.with_borrow_mut(|slot| {
            slot.as_mut().unwrap().flipped = Instant::now() - Duration::from_secs(5);
        });
    }
    /// Where a control of the state on screen is, as a mouse message has it.
    fn point_at(key: Run) -> LPARAM {
        STATE.with_borrow(|slot| {
            let shown = slot.as_ref().unwrap().displayed.as_ref();
            param(at(shown.unwrap(), key))
        })
    }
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
            shade: HWND::default(),
            tip: HWND::default(),
            edges: vec![],
            place: Some((WORK, screen(WORK, 96))),
            displayed: None,
            shaded: None,
            tipped: None,
            confirm_visible: None,
            pause_visible: None,
            last_pause_click: None,
            press_started: None,
            flipped: Instant::now(),
            pressed: None,
            hover: None,
            inside: false,
            rests: false,
            draw: Draw::new(true),
            edge_rects: vec![],
            framed: None,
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
            assert!(s.displayed.is_none());
        });
        STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().shown = true);
        TEST_PRESENT.set(Some(true));
        unsafe {
            paint(HWND::default());
        }
        STATE.with_borrow(|slot| {
            let s = slot.as_ref().unwrap();
            assert_eq!(s.pause_visible, Some(Action::Pause));
            assert!(s.displayed.as_ref().unwrap().window.w > 200);
            assert_eq!(s.pressed, None);
            assert!(s.flipped.elapsed() < FLIP_GUARD);
        });
        TEST_PRESENT.set(None);
        STATE.replace(None);
    }
    #[test]
    fn moving_the_bar_does_not_restart_the_guard_or_cancel_the_press() {
        let (mut state, _) = test_state();
        state.target = Target::Region {
            display: 1,
            rect: Rect::new(400, 200, 600, 300),
        };
        state.place = Some((Rect::new(400, 200, 600, 300), screen(WORK, 96)));
        painted(state);
        let before = STATE.with_borrow_mut(|slot| {
            let s = slot.as_mut().unwrap();
            s.pressed = Some(Action::Stop);
            s.place = Some((Rect::new(410, 200, 600, 300), screen(WORK, 96)));
            s.displayed.as_ref().unwrap().window
        });
        TEST_PRESENT.set(Some(true));
        unsafe {
            paint(HWND::default());
        }
        STATE.with_borrow(|slot| {
            let s = slot.as_ref().unwrap();
            assert_eq!(s.pressed, Some(Action::Stop));
            assert!(s.flipped.elapsed() >= FLIP_GUARD);
            let after = s.displayed.as_ref().unwrap().window;
            assert_eq!(
                after,
                Rect {
                    x: before.x + 10,
                    ..before
                }
            );
        });
        TEST_PRESENT.set(None);
        STATE.replace(None);
    }
    #[test]
    fn a_narrow_place_at_a_custom_dpi_keeps_pause() {
        let mut status = fresh();
        status.phase = mdcap_model::recording::Phase::Running;
        let work = Rect::new(0, 0, (180 * 106 + 48) / 96, 900);
        let shown = shown(&status, Rect::new(20, 100, 120, 90), work, 106).unwrap();
        let (x, y) = at(&shown, Run::Pause);
        assert_eq!(
            action_at(&shown, x, y, None, Some(Action::Pause)),
            Some(Action::Pause)
        );
    }

    #[test]
    fn a_narrow_bar_keeps_stop_and_a_pill_stays_inside_the_work_area() {
        let mut status = fresh();
        status.phase = mdcap_model::recording::Phase::Running;
        status.sound_warning = Some("lost".into());
        let work = Rect::new(0, 0, 200, 132);
        let bar = shown(&status, Rect::new(0, 0, 200, 60), work, 96).unwrap();
        for (key, action) in [(Run::Stop, Action::Stop), (Run::Discard, Action::Discard)] {
            let (x, y) = at(&bar, key);
            assert_eq!(action_at(&bar, x, y, None, None), Some(action));
        }
        let view = running(&status, true, (200, 132));
        let place = (work, screen(work, 96));
        for rests in [false, true] {
            let pill = lay(
                &mut Draw::new(true),
                Target::Display(1),
                place,
                &view,
                rests,
            );
            let window = pill.unwrap().window;
            assert_eq!(window.intersect(work), Some(window), "{rests}");
            assert_eq!(window.y, 7);
        }
    }

    #[test]
    fn a_whole_displays_bar_rests_until_the_pointer_or_a_warning_opens_it() {
        let (mut state, _) = test_state();
        state.rests = true;
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
        let status = state.status.clone();
        painted(state);
        let height = || {
            STATE.with_borrow(|slot| {
                let shown = slot.as_ref().unwrap().displayed.clone().unwrap();
                (shown.window.h, control_points(&shown)[0] != 0)
            })
        };
        assert_eq!(height(), (28, false));
        // It answers no press; the pointer opens it.
        STATE.with_borrow(|slot| {
            assert_eq!(slot.as_ref().unwrap().action_at(14, 14), None);
        });
        TEST_PRESENT.set(Some(true));
        unsafe {
            bar_proc(HWND::default(), WM_MOUSEMOVE, WPARAM(0), param((14, 14)));
            paint(HWND::default());
        }
        assert_eq!(height(), (46, true));
        STATE.with_borrow_mut(|slot| slot.as_mut().unwrap().rests = true);
        status.lock().unwrap().sound_warning = Some("lost".into());
        unsafe {
            paint(HWND::default());
        }
        assert_eq!(height(), (46, true));
        TEST_PRESENT.set(None);
        STATE.replace(None);
    }

    #[test]
    fn stale_displayed_confirmation_cannot_answer_new_prompt() {
        let (state, rx) = test_state();
        state.status.lock().unwrap().discard_confirmation = Some(7);
        painted(state);
        let point = point_at(Run::Throw);
        STATE.with_borrow_mut(|slot| {
            let state = slot.as_mut().unwrap();
            assert_eq!(state.confirm_visible, Some(7));
            state.pressed = Some(Action::Answer(true, 7));
            state.status.lock().unwrap().discard_confirmation = Some(8);
        });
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
    fn a_narrow_high_dpi_bar_answers_its_question() {
        let mut status = fresh();
        let r = Rect::new(0, 0, 300, 300);
        // 180 and 100 logical pixels wide.
        assert!(shown(&status, r, Rect::new(0, 0, 540, 1000), 288).is_some());
        assert!(shown(&status, r, Rect::new(0, 0, 300, 1000), 288).is_none());
        assert!(shown(&status, r, Rect::new(0, 0, 1080, 100), 288).is_none());
        status.discard_confirmation = Some(9);
        let bar = shown(&status, r, Rect::new(0, 0, 600, 1000), 288).unwrap();
        for (key, answer) in [(Run::Throw, true), (Run::Keep, false)] {
            let (x, y) = at(&bar, key);
            assert_eq!(
                action_at(&bar, x, y, Some(9), None),
                Some(Action::Answer(answer, 9))
            );
        }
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
    fn a_full_height_region_has_its_bar_inside_and_its_frame_cut_to_the_work_area() {
        let work = Rect::new(0, 0, 1920, 1040);
        let r = Rect::new(0, 0, 600, 1040);
        let bar = shown(&fresh(), r, work, 96).unwrap().window;
        assert_eq!(bar.bottom(), 1040 - 16 + 1);
        assert!(r.contains(Pt::new(bar.x, bar.y)));
        let edges = frame_edges(r, &screen(work, 96));
        assert!(edges[0].is_none() && edges[1].is_none() && edges[2].is_none());
        // The line of 2 and the dark one outside it.
        assert_eq!(edges[3], Some(Rect::new(600, 0, 3, 1040)));
        // A whole display has none, and the taskbar is left alone.
        let full = Screen {
            rect: Rect::new(0, 0, 1920, 1080),
            ..screen(work, 96)
        };
        assert_eq!(frame_edges(full.rect, &full), [None; 4]);
        let low = frame_edges(Rect::new(100, 900, 300, 160), &full);
        assert_eq!(low[1], None);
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
    fn the_bar_reflects_the_sound_level_and_says_what_is_not_as_usual() {
        let mut status = fresh();
        let view = |status: &Status, sound| running(status, sound, (1280, 720));
        assert_eq!(view(&status, false).level, None);
        assert!(view(&status, false).facts.contains("No sound"));
        assert_eq!(view(&status, true).level, Some(0));
        assert!(view(&status, true).facts.contains("Sound --"));
        status.sound_level = Some(74);
        assert_eq!(view(&status, true).level, Some(74));
        assert!(view(&status, true).facts.contains("Sound 74%"));
        assert_eq!(view(&status, true).time, "0:00");
        assert_eq!(view(&status, true).state, "");
        status.phase = mdcap_model::recording::Phase::Paused;
        status.elapsed_100ns = 120_000_000;
        let paused = view(&status, true);
        assert_eq!((paused.state.as_str(), paused.warn), ("Paused", false));
        assert!(paused.paused);
        status.sound_warning = Some("lost".into());
        let lost = view(&status, true);
        assert_eq!(lost.state, "Paused · Sound warning");
        assert!(lost.warn && lost.lost && lost.time == "0:12");
        status.reason = Some(mdcap_model::recording::Reason::TargetMinimized);
        assert!(
            view(&status, true)
                .state
                .starts_with("Paused: window hidden")
        );
        status.dropped_frames = 4;
        assert!(view(&status, true).facts.contains("4 frames dropped"));
    }
    #[test]
    fn the_bar_says_why_a_programs_sound_is_silent() {
        use mdcap_model::recording::{APPLICATION_SOUND_EXITED, APPLICATION_SOUND_UNAVAILABLE};

        let mut status = fresh();
        status.sound_warning = Some(format!(
            "{APPLICATION_SOUND_UNAVAILABLE} (activation timed out)."
        ));
        assert_eq!(state_words(&status), ("No sound".into(), true));
        status.sound_application = Some("Reel".into());
        assert_eq!(state_words(&status).0, "No sound from Reel");
        status.sound_warning = Some(format!("{APPLICATION_SOUND_EXITED} Its audio is silent."));
        assert_eq!(state_words(&status).0, "Reel closed");
    }

    #[test]
    fn paused_elapsed_label_uses_the_frozen_recorder_time() {
        let mut status = fresh();
        status.phase = mdcap_model::recording::Phase::Paused;
        status.elapsed_100ns = 120_000_000;
        let before = running(&status, false, (10, 10));
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(running(&status, false, (10, 10)), before);
    }
    #[test]
    fn excludes_only_on_supported_windows_builds() {
        assert!(!exclusion_supported(19040));
        assert!(exclusion_supported(19041));
    }
    #[test]
    fn published_control_points_hit_the_buttons_they_name() {
        use mdcap_model::recording::Phase;
        let unpack = |value: usize| (((value - 1) & 0xffff) as i32, ((value - 1) >> 16) as i32);
        for (width, dpi) in [(1920, 96), (2880, 144), (190, 96), (600, 288)] {
            let mut status = fresh();
            status.phase = Phase::Running;
            let r = Rect::new(40, 100, 100, 100);
            let work = Rect::new(0, 0, width, 1000);
            let bar = shown(&status, r, work, dpi).unwrap();
            let [stop, discard, pause, keep, throw] = control_points(&bar);
            assert_eq!((keep, throw), (0, 0));
            for (value, action) in [
                (stop, Action::Stop),
                (discard, Action::Discard),
                (pause, Action::Pause),
            ] {
                let (x, y) = unpack(value);
                assert_eq!(
                    action_at(&bar, x, y, None, Some(Action::Pause)),
                    Some(action)
                );
            }
            // No Pause offered: nothing is published for it.
            status.phase = Phase::Stopping;
            let bar = shown(&status, r, work, dpi).unwrap();
            assert_eq!(control_points(&bar)[2], 0);
            // While the discard question is shown a driver must not find Stop or Pause.
            status.discard_confirmation = Some(4);
            let bar = shown(&status, r, work, dpi).unwrap();
            let points = control_points(&bar);
            assert_eq!(points[..3], [0, 0, 0]);
            assert!(points[3] > 0 && points[4] > 0);
        }
        assert_eq!(control_point(0, 0), 1);
    }

    #[test]
    fn buttons_confirm_and_cancel() {
        let r = Rect::new(400, 200, 600, 300);
        let mut status = fresh();
        status.phase = mdcap_model::recording::Phase::Running;
        let bar = shown(&status, r, WORK, 96).unwrap();
        let (x, y) = at(&bar, Run::Stop);
        assert_eq!(action_at(&bar, x, y, None, None), Some(Action::Stop));
        // The edge round the bar and the time answer nothing.
        assert_eq!(action_at(&bar, x, 0, None, None), None);
        let (x, y) = at(&bar, Run::Time);
        assert_eq!(action_at(&bar, x, y, None, None), None);
        let (x, y) = at(&bar, Run::Discard);
        assert_eq!(action_at(&bar, x, y, None, None), Some(Action::Discard));
        // The bar on screen is still the usual one: a question it does not show gets no answer.
        assert_eq!(action_at(&bar, x, y, Some(7), None), None);
        status.discard_confirmation = Some(7);
        for dpi in [96, 144] {
            let work = Rect::new(0, 0, 2880, 1600);
            let bar = shown(&status, r, work, dpi).unwrap();
            let (x, y) = at(&bar, Run::Throw);
            let answer = action_at(&bar, x, y, Some(7), None);
            assert_eq!(answer, Some(Action::Answer(true, 7)));
            let (x, y) = at(&bar, Run::Keep);
            let answer = action_at(&bar, x, y, Some(7), None);
            assert_eq!(answer, Some(Action::Answer(false, 7)));
            assert_eq!(action_at(&bar, 20, y, Some(7), None), None);
        }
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
        status.discard_confirmation = None;
        for (width, dpi) in [(1920, 96), (600, 288)] {
            let work = Rect::new(0, 0, width, 1000);
            let bar = shown(&status, Rect::new(10, 10, 90, 90), work, dpi).unwrap();
            let (x, y) = at(&bar, Run::Pause);
            assert_eq!(
                action_at(&bar, x, y, None, Some(Action::Pause)),
                Some(Action::Pause)
            );
            assert_eq!(action_at(&bar, x, y, Some(5), Some(Action::Pause)), None);
        }
    }
    #[test]
    fn pause_click_is_single_and_debounced() {
        let (state, rx) = test_state();
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
        painted(state);
        let point = point_at(Run::Pause);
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
        let (state, rx) = test_state();
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
        painted(state);
        let point = point_at(Run::Pause);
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
        let (state, rx) = test_state();
        state.status.lock().unwrap().phase = mdcap_model::recording::Phase::Running;
        let status = state.status.clone();
        painted(state);
        let point = point_at(Run::Pause);
        status.lock().unwrap().phase = mdcap_model::recording::Phase::Paused;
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
    fn the_bar_uses_the_targets_display_and_stays_on_screen() {
        let display = Rect::new(-1920, 0, 1920, 1080);
        let status = fresh();
        let bar = |r| shown(&status, r, display, 96).unwrap().window;
        // Over a region with no room under it, centred on it.
        let over = bar(Rect::new(-1000, 900, 400, 150));
        assert_eq!(over.bottom(), 900 - 12 + 1);
        assert!((over.x + over.w / 2 + 800).abs() <= 1);
        // Under one, and pushed in from the display's edge.
        let under = bar(Rect::new(-200, 10, 200, 100));
        assert_eq!((under.y, under.right()), (110 + 12 - 1, -8 + 1));
        // Inside one that fills the display.
        let inside = bar(display);
        assert_eq!(inside.bottom(), 1080 - 16 + 1);
        let view = running(&status, false, (1920, 1080));
        let place = (display, screen(display, 96));
        let pill = lay(
            &mut Draw::new(true),
            Target::Display(7),
            place,
            &view,
            false,
        );
        let pill = pill.unwrap().window;
        assert!((pill.x + pill.w / 2 + 960).abs() <= 1);
        assert_eq!(pill.y, 7);
    }
}
