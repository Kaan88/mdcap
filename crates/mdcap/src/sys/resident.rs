//! The resident program: a hidden window, the tray icon, the hotkeys, the notifications, the
//! standby child, and the one loop that waits for all of them.
//!
//! **The main thread sleeps while idle.** The loop waits in `MsgWaitForMultipleObjectsEx` on the
//! message queue plus, while a child exists, the event of the outstanding read on its output and
//! its process handle (see [`super::child`]). The wait has no time limit unless the standby
//! machine has a deadline, which it has only while a child is starting (its five-second ready
//! limit) or during a back-off wait. With a ready standby child, nothing wakes the thread until a
//! key, a tray click, a notification or a line from a child arrives. The one-shot recovery child
//! adds its handles only until it exits. There is no idle timer, polling or file watching.
//! (A timer exists for one moment only when a test
//! asks the menu to close itself, `MDCAP_MENU_CLOSE_MS`; it is killed with the menu.)
//!
//! Three things put a time limit on the wait, and none of them exists while idle: a deadline
//! of the take model (a Stop waiting for its take, a press waiting for the recorder's answer),
//! the one-second probe of the recorder process while a take may be alive, and a one-second
//! heartbeat while an editor waits to open or a take has no snapshot. While a native modal
//! loop holds the thread (the tray menu, a message box) a 50 ms timer runs the same service
//! step the loop runs, so child lines, exits and those deadlines are not suspended behind it.
//!
//! The recorder watcher uses bounded deadlines for outstanding requests and blocks indefinitely
//! while idle or registered without a pending command. Shutdown wakes its wait.
//! The owner approved a one-second tooltip timer only while a recording is active (2026-12-10).
//!
//! **The window** is a zero-sized `WS_OVERLAPPED` top-level window that is never shown: a
//! message-only window would miss the broadcasts (`TaskbarCreated`, `WM_POWERBROADCAST`), as S1
//! and S3 found. It never takes focus, except for the tray menu (see [`Resident::show_menu`]).
//!
//! **State** lives in a thread-local `App`. The window procedure borrows it briefly for each
//! message and never while a modal loop (the menu, a message box) runs; a message that arrives
//! while it is borrowed (a message sent to us while we wait inside a system call) is posted
//! again to be handled a moment later.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use mdcap_model::{
    ids::CaptureId,
    keytable::{After, KeyTable, Mode},
};
use mdcap_proto::{FromChild, ToChild};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WAIT_FAILED, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::Threading::{GetCurrentProcess, INFINITE};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONHIDE, NIN_BALLOONSHOW, NIN_BALLOONTIMEOUT,
    NIN_BALLOONUSERCLICK, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use super::child::{Child, Job};
use super::log::Log;
use super::recovery::StartupRecovery;
use super::{now_ms, qpc, wide};
use crate::args::Request;
use crate::icon;
use crate::keys::{self, Held, RowState};
use crate::menu::{self, Command, Item, MenuState};
use crate::recovery::{Balloon, Balloons, Open};
use crate::standby::{Action, ChildId, Event, Phase, Role, Shot, Standby};
use crate::status::Status;
use crate::take::{Effect, RecordAction, Take};
use crate::takeover;

/// The tray icon's callback message.
const WM_TRAY: u32 = WM_APP + 1;
/// Posted to show the menu after a second start's request has been answered.
const WM_SHOW_MENU: u32 = WM_APP + 2;
/// Posted to serve the queued requests.
const WM_SERVE: u32 = WM_APP + 3;
const WM_RECORDING: u32 = WM_APP + 4;
/// Posted when a role of another build spoke to this resident.
const WM_VERSION_MISMATCH: u32 = WM_APP + 5;
const RECORDING_TIMER: usize = 78;
/// Runs the loop's service step while a native modal loop (the menu, a message box) holds the
/// thread, so child lines, exits and recording deadlines are not suspended behind it.
const SERVICE_TIMER: usize = 80;
const SERVICE_TIMER_MS: u32 = 50;
/// How often an editor's wait and a take without a snapshot are looked at again. Nothing has
/// to remember to wake them: while either exists, the loop comes back on this beat.
const HEARTBEAT_MS: u64 = 1_000;
/// How often a take without a snapshot asks the watcher to find the recorder again.
const RECONTACT_MS: u64 = 5_000;
/// The pause between two queued editor starts.
const EDITOR_GAP_MS: u64 = 750;

/// How long a quit waits for the child whose countdown it cancelled.
const COUNTDOWN_END_MS: u64 = 1_000;
/// One-shot, armed only while a completion notice waits behind an unconfirmed balloon.
const HELD_BALLOON_TIMER: usize = 79;
/// The timer that closes the menu in a test.
const MENU_CLOSE_TIMER: usize = 77;
/// `PBT_APMSUSPEND`, `PBT_APMRESUMESUSPEND` and `PBT_APMRESUMEAUTOMATIC`.
const PBT_APMSUSPEND: u32 = 0x4;
const PBT_APMRESUMESUSPEND: u32 = 0x7;
const PBT_APMRESUMEAUTOMATIC: u32 = 0x12;
/// `WTS_SESSION_LOCK` and `WTS_SESSION_UNLOCK`.
const WTS_SESSION_LOCK: u32 = 7;
const WTS_SESSION_UNLOCK: u32 = 8;

/// `NIN_KEYSELECT`: the icon chosen with the keyboard (`NIN_SELECT | NINF_KEY`).
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    // Foreground requests are answered even when a nested wait has APP borrowed.
    static APP_IMAGE: RefCell<Option<Vec<u16>>> = const { RefCell::new(None) };
    /// Requests from second starts, with the counter reading at their arrival, waiting to be
    /// served by the loop (never answered "failed" because the resident was busy).
    static REQUESTS: RefCell<VecDeque<(Request, u64)>> = const { RefCell::new(VecDeque::new()) };
    static QUITTING: Cell<bool> = const { Cell::new(false) };
    static EDITOR_WAITERS: RefCell<Vec<mdcap_recorder_ipc::Signal>> = const { RefCell::new(Vec::new()) };
}

fn wake_editor_waiters() {
    EDITOR_WAITERS.with(|waiters| {
        for signal in waiters.borrow_mut().drain(..) {
            let _ = signal.set();
        }
    });
}

fn begin_quit() -> bool {
    let capture_queued =
        REQUESTS.with_borrow(|queue| queue.iter().any(|(r, _)| matches!(r, Request::Capture(_))));
    !capture_queued && !QUITTING.replace(true)
}

fn admits(request: &Request) -> bool {
    !QUITTING.get() || !matches!(request, Request::Capture(_))
}

struct RecordingUi {
    active: bool,
    timer: bool,
    tip: Option<String>,
}

impl RecordingUi {
    fn read(view: &crate::recording::RecordingView) -> Self {
        Self {
            active: view.active(),
            timer: view.timer_needed(),
            tip: view.tip().map(str::to_owned),
        }
    }

    fn changes(&self, view: &crate::recording::RecordingView) -> (bool, bool) {
        let timer = view.timer_needed();
        let timer_changed = timer != self.timer;
        let redraw = self.active != view.active()
            || timer_changed
            || (!timer && self.tip.as_deref() != view.tip())
            || view.status_unknown();
        (timer_changed, redraw)
    }
}
/// The answer to an editor's question. `ready` is `None` when the state cannot be read now
/// (the app is borrowed by a handler further up the stack): that is never permission.
fn editor_reply(ready: Option<bool>, register: impl FnOnce() -> bool) -> usize {
    use crate::args::reply;
    match ready {
        Some(true) => reply::YES,
        Some(false) | None => {
            if register() {
                reply::BUSY
            } else {
                0
            }
        }
    }
}

/// The answer to a window's own question, which also says when it is a countdown that lets it
/// open: a window that stepped aside for that capture stays away.
fn with_countdown(answer: usize, counts: impl FnOnce() -> bool) -> usize {
    use crate::args::reply;
    if answer == reply::YES && counts() {
        reply::COUNTING
    } else {
        answer
    }
}

/// What the resident is started with.
pub struct Config {
    /// The key table file; it need not exist.
    pub keys: PathBuf,
    /// Whether `keys` was given on the command line (then a missing file is an error in the log,
    /// not the defaults' quiet case).
    pub keys_given: bool,
    /// The capture child's executable.
    pub app: PathBuf,
    /// The log file.
    pub log: PathBuf,
    /// The hidden window's title, which tells instances apart.
    pub title: String,
    pub instance: Option<String>,
    pub recovery_library: Option<PathBuf>,
}

/// The tray icon's two pictures at one size.
struct Icons {
    normal: HICON,
    warning: HICON,
    recording: HICON,
}

impl Icons {
    fn new(dpi: u32) -> Icons {
        let size = icon::size_for_dpi(dpi);
        Icons {
            normal: make_icon(size, false),
            warning: make_icon(size, true),
            recording: make_recording_icon(size),
        }
    }
}

impl Drop for Icons {
    fn drop(&mut self) {
        // SAFETY: icons we created; destroying a null handle fails harmlessly.
        unsafe {
            let _ = DestroyIcon(self.normal);
            let _ = DestroyIcon(self.warning);
            let _ = DestroyIcon(self.recording);
        }
    }
}

/// The DPI of the tray window (the system's when the window gives none).
fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: reads the DPI of our own window, or of the system.
    unsafe {
        match GetDpiForWindow(hwnd) {
            0 => GetDpiForSystem(),
            d => d,
        }
    }
}

/// An icon handle made from the drawn camera, or the system's application icon if that fails.
fn make_icon(size: u32, warning: bool) -> HICON {
    icon_handle(size, icon::camera(size, warning))
}

fn make_recording_icon(size: u32) -> HICON {
    icon_handle(size, icon::recording(size))
}

fn icon_handle(size: u32, pixels: Vec<u8>) -> HICON {
    if let Some(bytes) = icon::resource(size, &pixels) {
        // SAFETY: the bytes are a complete icon resource built by `icon::resource`.
        if let Ok(h) = unsafe {
            CreateIconFromResourceEx(
                &bytes,
                true,
                0x0003_0000,
                size as i32,
                size as i32,
                LR_DEFAULTCOLOR,
            )
        } {
            return h;
        }
    }
    // SAFETY: a shared system icon.
    unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
}

/// Everything the resident holds.
struct App {
    hwnd: HWND,
    log: Log,
    rows: Vec<RowState>,
    settings: mdcap_model::settings::Settings,
    settings_sub: super::settings::Subscription,
    external_keys: bool,
    profile_settings: bool,
    settings_loaded: bool,
    settings_present: bool,
    settings_warning: bool,
    /// Follows the settings file into the registry, off this thread. Only the default
    /// instance has one.
    windows: Option<super::settings::Worker>,
    /// The worker's last verified report.
    profile: Option<super::settings::Profile>,
    /// What was last logged about the Windows settings, so a retried pass is logged once.
    windows_said: String,
    /// What in the Windows settings the user has to look at, as last reported; a balloon is
    /// shown when it changes to something.
    windows_attention: Option<super::settings::Attention>,
    /// The worker has been in one call for [`super::settings::STUCK`]: Windows is not
    /// answering.
    windows_stuck: bool,
    /// Whether the Windows capture keys may be registered: the worker verified the takeover.
    capture_keys: bool,
    /// The answer to a tray command, shown once no other box is open.
    decided: Option<Decided>,
    hotkey_ids: Vec<i32>,
    next_hotkey: i32,
    paused: bool,
    standby: Standby,
    children: Vec<(ChildId, Child)>,
    job: std::sync::Arc<Job>,
    dpi: u32,
    app: PathBuf,
    icons: Icons,
    icon_added: bool,
    menu_close_ms: Option<u32>,
    recording: crate::recording::RecordingView,
    /// The next exit probe of the recorder process, armed only while a take may be alive.
    record_probe_at: Option<u64>,
    /// The earliest next rediscovery request for a take or recorder without a snapshot.
    recontact_at: u64,
    watcher: Option<super::recording::Watcher>,
    instance: Option<String>,
    recovery: StartupRecovery,
    recovered: Vec<(CaptureId, String)>,
    /// Editors waiting for the desktop to be free, oldest first.
    pending_editors: VecDeque<Role>,
    /// The earliest moment the next queued editor is started, so that the one started before
    /// it owns the window by then and the later request is the one left selected.
    next_editor_at: u64,
    /// The recorder process the user asked to end, until the probe finds it gone.
    ending: Option<mdcap_proto::recording::ProcessIdentity>,
    /// A recorder was ended and the recovery run promised for it has not been armed yet
    /// (another run was under way). Tried again on every service step.
    recovery_due: bool,
    /// The library cleaner's slot, and whether a pass is owed.
    cleanup: super::cleanup::Cleanup,
    /// The one look for a newer release, and its child while it runs.
    update: super::update::UpdateCheck,
    balloons: Balloons,
    /// Whether the restart notice for a role of another build was already shown.
    version_noticed: bool,
    /// Whether the user was told that an editor waits on a recorder that does not answer.
    editor_block_noticed: bool,
}

/// The worker's answer to a tray command: what it was ("takeover", "restore"), the lines
/// written or why not, and the outcome of restarting Explorer when that was asked for.
type Decided = (
    &'static str,
    Result<Vec<String>, String>,
    Option<Result<(), String>>,
);

/// The resident.
pub struct Resident;

impl Resident {
    /// Run the resident until it is asked to quit; the process's exit code.
    pub fn run(config: Config) -> i32 {
        // SAFETY: process-wide setting made before any window exists.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        // Looked for before this process creates its log or anything else.
        let prior_state = super::prior_state();
        let mut log = Log::new(config.log.clone());
        log.line(&format!(
            "start: pid {} keys={} app={}",
            std::process::id(),
            config.keys.display(),
            config.app.display()
        ));
        let job = match Job::new() {
            Ok(j) => std::sync::Arc::new(j),
            Err(e) => {
                log.line(&format!("start failed: no job object: {}", e.message()));
                return 1;
            }
        };
        let settings = mdcap_model::settings::Settings::default();
        let table = if config.keys_given {
            load_table(&config, &mut log)
        } else {
            settings.keys.clone()
        };
        let profile_settings =
            config.instance.is_none() && !config.keys_given && config.recovery_library.is_none();
        let windows = if profile_settings {
            match super::settings::Worker::start(prior_state) {
                Ok(worker) => Some(worker),
                Err(error) => {
                    log.line(&format!("Windows settings worker: {error}"));
                    None
                }
            }
        } else {
            None
        };
        let settings_sub = if config.instance.is_none() || config.recovery_library.is_some() {
            super::settings::Subscription::start(
                mdcap_settings::Store::for_run(
                    config.recovery_library.as_deref(),
                    config.instance.as_deref(),
                ),
                |line| log.line(line),
            )
        } else {
            super::settings::Subscription::default()
        };
        APP_IMAGE.with(|image| {
            *image.borrow_mut() = config
                .app
                .file_name()
                .filter(|name| name.eq_ignore_ascii_case("mdcap-app.exe"))
                .and_then(|_| super::single::app_image_path(&config.app));
        });
        let (rows, notes) = keys::plan(&table);
        for note in notes {
            log.line(&note);
        }
        let hwnd = match create_window(&config.title) {
            Ok(h) => h,
            Err(e) => {
                log.line(&format!("start failed: no window: {e}"));
                return 1;
            }
        };
        // SAFETY: registers for this session's lock and unlock messages on our window.
        if let Err(e) = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } {
            log.line(&format!(
                "session notifications not available: {}",
                e.message()
            ));
        }
        let menu_close_ms = std::env::var("MDCAP_MENU_CLOSE_MS")
            .ok()
            .and_then(|v| v.parse().ok());
        let window_id = hwnd.0 as isize;
        let cleanup = super::cleanup::Cleanup::new(
            config.instance.as_deref(),
            config.recovery_library.as_deref(),
        );
        let recovery = StartupRecovery::new(config.instance.clone(), config.recovery_library);
        let watcher = match super::recording::Watcher::start(config.instance.clone(), move || {
            // SAFETY: posts a message with no borrowed data to the resident window.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(window_id as *mut _)),
                    WM_RECORDING,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }) {
            Ok(watcher) => Some(watcher),
            Err(error) => {
                log.line(&format!("recorder watcher: {error}"));
                None
            }
        };
        let app = App {
            hwnd,
            log,
            hotkey_ids: (0..rows.len()).map(RowState::id).collect(),
            rows,
            settings,
            settings_sub,
            external_keys: config.keys_given,
            profile_settings,
            settings_loaded: false,
            settings_present: false,
            settings_warning: false,
            windows,
            profile: None,
            windows_said: String::new(),
            windows_attention: None,
            windows_stuck: false,
            // A named or test resident changes nothing in Windows and holds its own keys.
            capture_keys: !profile_settings,
            decided: None,
            next_hotkey: 1,
            paused: false,
            standby: Standby::new(),
            children: Vec::new(),
            job,
            app: config.app,
            dpi: window_dpi(hwnd),
            icons: Icons::new(window_dpi(hwnd)),
            icon_added: false,
            menu_close_ms,
            recording: crate::recording::RecordingView::default(),
            record_probe_at: None,
            recontact_at: 0,
            watcher,
            instance: config.instance,
            recovery,
            recovered: Vec::new(),
            pending_editors: VecDeque::new(),
            next_editor_at: 0,
            ending: None,
            recovery_due: false,
            cleanup,
            update: super::update::UpdateCheck::new(!prior_state),
            balloons: Balloons::default(),
            version_noticed: false,
            editor_block_noticed: false,
        };
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        with_app(|a| {
            if a.settings_sub.handles().next().is_none() || a.external_keys {
                a.register_all("start");
            }
            a.feed(Event::Begin);
            a.log.flush();
        });
        let code = run_loop();
        APP.with(|cell| {
            if let Some(mut a) = cell.borrow_mut().take() {
                a.shutdown();
            }
        });
        code
    }
}

/// Construct a timer update without requesting an icon redraw.
fn recording_tip_data(hwnd: HWND, tip: &str) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_TIP | NIF_SHOWTIP,
        ..Default::default()
    };
    for (out, unit) in data.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *out = unit;
    }
    data
}

/// Borrow the app for one step; `None` when it is already borrowed or gone.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => guard.as_mut().map(f),
        Err(_) => None,
    })
}

/// Whether the app is free to borrow now.
fn app_free() -> bool {
    APP.with(|cell| cell.try_borrow_mut().is_ok())
}

/// The key table: the file, or the defaults when the file does not exist.
fn load_table(config: &Config, log: &mut Log) -> KeyTable {
    match std::fs::read_to_string(&config.keys) {
        Ok(text) => {
            let parsed = KeyTable::parse(&text);
            for e in &parsed.errors {
                log.line(&format!("keys: {}: {e}", config.keys.display()));
            }
            log.line(&format!(
                "keys: {} rows from {}",
                parsed.table.len(),
                config.keys.display()
            ));
            parsed.table
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !config.keys_given => {
            log.line("keys: no key table file; using the four default rows");
            KeyTable::defaults()
        }
        Err(e) => {
            log.line(&format!(
                "keys: cannot read {}: {e}; using the default rows",
                config.keys.display()
            ));
            KeyTable::defaults()
        }
    }
}

fn create_window(title: &str) -> Result<HWND, String> {
    let class = wide(super::single::CLASS);
    let title = wide(title);
    // SAFETY: registers our class and creates a hidden window; the strings outlive the calls.
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.message().to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(windows::core::w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| e.message().to_string())
    }
}

/// The wait loop. Returns the exit code of `WM_QUIT`.
///
/// After every wake-up, whatever woke it, the children's pipes and exits are read first (without
/// waiting), then a due deadline is acted on, then the queued log lines are written. So a `ready`
/// line that arrived while a menu or message box held the thread is seen before the ready limit
/// is judged, and the disk is touched only after the work of the wake-up is done.
fn run_loop() -> i32 {
    loop {
        let Some((handles, deadline)) = with_app(|a| (a.wait_handles(), a.deadline())) else {
            return 1;
        };
        let timeout = match deadline {
            Some(d) => d.saturating_sub(now_ms()).min(u64::from(INFINITE - 1)) as u32,
            None => INFINITE,
        };
        // SAFETY: waits on handles owned by the app, which are not closed during the wait.
        let r = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if r == WAIT_FAILED {
            with_app(|a| {
                a.log.line("loop: the wait failed; quitting");
                a.log.flush();
            });
            return 1;
        } else {
            let mut msg = MSG::default();
            // SAFETY: the usual message pump on this thread's queue.
            unsafe {
                // A signalled pipe can win the wait over messages. Give both a turn
                // on each wake, including when one side has a large backlog.
                for _ in 0..64 {
                    if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        break;
                    }
                    if msg.message == WM_QUIT {
                        return msg.wParam.0 as i32;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        service();
    }
}

/// The work of one wake-up, whatever woke the thread: read the children, act on due deadlines,
/// look at the waiting editors again, write the log. The loop runs it after every wait, and
/// [`SERVICE_TIMER`] runs it while a native modal loop holds the thread.
fn service() {
    with_app(|a| {
        a.poll_settings();
        a.poll_windows();
        a.poll_children();
        a.poll_recovery();
        a.open_pending_editor();
        if a.standby.deadline().is_some_and(|d| now_ms() >= d) {
            a.feed(Event::Tick);
        }
        a.tick_recording(now_ms());
        a.wake_ready_editors();
        a.step_cleanup();
        a.step_update();
        a.log.flush();
    });
    // Outside the borrow: the answer to a tray command is a message box.
    if MODAL_DEPTH.get() == 0
        && let Some(hwnd) = with_app(|a| a.decided.is_some().then_some(a.hwnd)).flatten()
    {
        show_decided(hwnd);
    }
}

/// Keeps [`service`] running while a native modal loop holds the thread. Those loops dispatch
/// this window's timers but never return to [`run_loop`].
///
/// Modal loops nest (a message box opened from the menu's choice, a second menu asked for
/// while one is open), so the timer is counted: started by the first loop and stopped only
/// when the last one has ended.
struct ModalService(HWND);

thread_local! {
    static MODAL_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// How many of the resident's own message boxes are open (they can nest).
    static BOXES_OPEN: Cell<u32> = const { Cell::new(0) };
    /// Whether the log already says that an editor waits for the open box.
    static BOX_WAIT_LOGGED: Cell<bool> = const { Cell::new(false) };
}

/// One more modal loop runs; whether the timer must be started.
fn modal_enter(depth: &Cell<u32>) -> bool {
    let before = depth.get();
    depth.set(before + 1);
    before == 0
}

/// One modal loop ended; whether the timer must be stopped.
fn modal_leave(depth: &Cell<u32>) -> bool {
    let after = depth.get().saturating_sub(1);
    depth.set(after);
    after == 0
}

impl ModalService {
    fn start(hwnd: HWND) -> ModalService {
        if MODAL_DEPTH.with(modal_enter) {
            // SAFETY: a timer on our own window.
            unsafe { SetTimer(Some(hwnd), SERVICE_TIMER, SERVICE_TIMER_MS, None) };
        }
        ModalService(hwnd)
    }
}

impl Drop for ModalService {
    fn drop(&mut self) {
        if MODAL_DEPTH.with(modal_leave) {
            // SAFETY: the timer belongs to our own window.
            let _ = unsafe { KillTimer(Some(self.0), SERVICE_TIMER) };
        }
    }
}

/// Queue an editor to open once nothing is in the way. Requests for different captures are
/// all kept, in order; a plain "open the main window" is dropped when a capture is asked
/// for, and a capture asked for twice moves to the back.
fn queue_editor(pending: &mut VecDeque<Role>, role: Role) {
    if matches!(role, Role::Main) {
        if pending.is_empty() {
            pending.push_back(role);
        }
        return;
    }
    pending.retain(|queued| !matches!(queued, Role::Main) && *queued != role);
    pending.push_back(role);
}

impl App {
    /// The earliest moment the loop must wake without any handle or message.
    fn deadline(&self) -> Option<u64> {
        let waiting = EDITOR_WAITERS.with_borrow(|waiters| !waiters.is_empty())
            || !self.pending_editors.is_empty()
            || (self.recording.outstanding() && self.recording.snapshot().is_none());
        [
            self.standby.deadline(),
            self.settings_sub.deadline(),
            self.decided.is_some().then(now_ms),
            self.windows
                .as_ref()
                .and_then(super::settings::Worker::busy_for)
                .filter(|_| !self.windows_stuck)
                .map(|busy| {
                    let left = super::settings::STUCK.saturating_sub(busy).as_millis();
                    now_ms().saturating_add(u64::try_from(left).unwrap_or(u64::MAX))
                }),
            self.recording.take().deadline(),
            self.record_probe_at,
            waiting.then(|| now_ms().saturating_add(HEARTBEAT_MS)),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn wait_handles(&self) -> Vec<windows::Win32::Foundation::HANDLE> {
        self.children
            .iter()
            .map(|(_, child)| child)
            .flat_map(|child| child.wait_handles().into_iter().map(|(handle, _)| handle))
            .chain(self.recovery.wait_handles())
            .chain(self.cleanup.wait_handles())
            .chain(self.update.wait_handles())
            .chain(self.log.wait_handle())
            .chain(self.settings_sub.handles())
            .chain(self.windows.as_ref().map(super::settings::Worker::handle))
            .collect()
    }

    /// Take in what the Windows-settings worker reports. Nothing here waits: the worker has
    /// done the waiting, and this only reads its results.
    fn poll_windows(&mut self) {
        let Some(worker) = &self.windows else {
            return;
        };
        for done in worker.poll() {
            match done {
                super::settings::Done::Note(line) => self.log.line(&line),
                super::settings::Done::Profile(Err(error)) => {
                    // Not verified this time: what was verified last stays in force.
                    let said = format!("Windows settings: {error}; trying again");
                    if self.windows_said != said {
                        self.log.line(&said);
                        self.windows_said = said;
                    }
                }
                super::settings::Done::Profile(Ok(profile)) => {
                    use super::settings::Which;
                    let said = format!(
                        "{}; {}",
                        profile.takeover.text(Which::Takeover),
                        profile.startup.text(Which::Startup)
                    );
                    if self.windows_said != said {
                        self.log.line(&said);
                        self.windows_said = said;
                    }
                    if !profile.takeover.changed.is_empty() {
                        let text =
                            "Windows key settings changed. Restart Explorer or sign out and in.";
                        self.queue_balloon(Balloon {
                            text: text.into(),
                            warning: true,
                            open: None,
                        });
                    }
                    let holds = capture_keys_after(&profile.takeover, self.capture_keys);
                    let attention = profile.attention();
                    self.profile = Some(profile);
                    self.windows_attention_changed(attention);
                    if std::mem::replace(&mut self.capture_keys, holds) != holds {
                        self.register_all("settings");
                    }
                }
                super::settings::Done::Decided {
                    which,
                    enabled,
                    result,
                    explorer,
                } => {
                    let what = match (which, enabled) {
                        (super::settings::Which::Takeover, true) => "takeover",
                        (super::settings::Which::Takeover, false) => "restore",
                        (super::settings::Which::Startup, _) => "startup",
                    };
                    let result =
                        result.and_then(|report| super::settings::console_lines(which, report));
                    self.decided = Some((what, result, explorer));
                }
            }
        }
        let stuck = self
            .windows
            .as_ref()
            .is_some_and(super::settings::Worker::stuck);
        if std::mem::replace(&mut self.windows_stuck, stuck) != stuck {
            self.log.line(if stuck {
                "Windows settings: Windows is not answering; changes wait until it does"
            } else {
                "Windows settings: Windows is answering again"
            });
            self.tray(false);
        }
    }

    /// A Windows setting the user has to look at: one balloon each time it becomes
    /// something new, and the tray's warning mark while it lasts.
    fn windows_attention_changed(&mut self, attention: Option<super::settings::Attention>) {
        if attention == self.windows_attention {
            return;
        }
        self.windows_attention = attention;
        if let Some(attention) = attention {
            let text = attention.text();
            self.log.line(&format!("Windows settings: {text}"));
            self.queue_balloon(Balloon {
                text,
                warning: true,
                open: Some(Open::Settings),
            });
        }
        self.tray(false);
    }

    /// Whether the tray shows its warning mark.
    fn warned(&self) -> bool {
        keys::refused(&self.rows) > 0
            || self.standby.warned()
            || self.settings_warning
            || self.windows_attention.is_some()
            || self.windows_stuck
    }

    fn poll_settings(&mut self) {
        let Some(result) = self.settings_sub.poll(|line| self.log.line(line)) else {
            return;
        };
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(error) => {
                self.log.line(&format!("settings reload: {error}"));
                self.cleanup.due.decide(false);
                self.update.once.unread();
                self.settings_warning = true;
                self.tray(false);
                return;
            }
        };
        // Cleanup deletes: only what the file says now counts, never a last good value.
        self.cleanup
            .due
            .decide(matches!(loaded.cleanup(), mdcap_settings::Cleanup::On(_)));
        // Only the user's own resident looks for a newer release, and only when told to.
        if self.profile_settings {
            self.update
                .once
                .decide(loaded.check_updates_at_start(), loaded.present());
        }
        if !loaded.present() && self.settings_present {
            self.log
                .line("Settings file disappeared. Keeping the last good preferences.");
            self.settings_warning = true;
            self.tray(false);
            return;
        }
        self.settings_present |= loaded.present();
        let warning_changed =
            std::mem::replace(&mut self.settings_warning, !loaded.warnings.is_empty())
                != self.settings_warning;
        for warning in &loaded.warnings {
            self.log.line(&format!("settings: {warning}"));
        }
        let first = !std::mem::replace(&mut self.settings_loaded, true);
        let effective = loaded.effective(self.settings_loaded.then_some(&self.settings));
        let previous = std::mem::replace(&mut self.settings, effective);
        // Once, at the start, and only on a setting that was read as on.
        if first && loaded.trusted("restore_pins") && self.settings.restore_pins {
            self.start_role(Role::RestorePins);
        }
        // Whatever changed, the worker reads the decisions from the file itself and brings
        // Windows to them; the capture keys follow its verified report (`poll_windows`).
        if let Some(worker) = &self.windows {
            worker.request();
        }
        let keys_changed = !self.external_keys
            && loaded.trusted("keys")
            && (first
                || previous.keys != self.settings.keys
                || self
                    .rows
                    .iter()
                    .any(|row| matches!(row.held, Held::Unknown)));
        if keys_changed {
            let (rows, notes) = keys::plan(&self.settings.keys);
            self.replace_keys(rows);
            for note in notes {
                self.log.line(&note);
            }
            self.register_all("settings");
        } else if warning_changed {
            self.tray(false);
        }
    }

    fn start_recovery(&mut self) {
        if let Err(error) = self.recovery.standby_ready(&self.app, &self.job) {
            self.log
                .line(&format!("recording recovery: could not start: {error}"));
        }
    }

    /// Run the recovery promised for a recorder the user ended. The promise is kept until a
    /// run is armed: while another recovery run is under way (it may already be past that
    /// take) this does nothing, and it is called again when that run has ended.
    fn recover_ended(&mut self) {
        if self.recovery_due && self.recovery.rearm() {
            self.recovery_due = false;
            self.log
                .line("recording recovery: run for the ended recorder");
            self.start_recovery();
        }
    }

    fn poll_recovery(&mut self) {
        let mut update = self.recovery.poll();
        self.recover_ended();
        if let Some(pid) = update.started {
            self.log
                .line(&format!("recording recovery: started pid {pid}"));
        }
        for detail in std::mem::take(&mut update.log) {
            self.log.line(&detail);
        }
        match update.exit {
            Some(0) => self.cleanup.due.ask(),
            Some(code) => self.log.line(&format!(
                "recording recovery: worker exited with code {code}"
            )),
            None => {}
        }
        if update.ready {
            self.recorder_events();
            if let Some(mut offer) = update.offer(self.recording.live_capture()) {
                let open = offer.clips.first().map(|(id, _)| Open::Recovered(*id));
                self.recovered = offer.clips;
                if offer.warning {
                    let location = format!(" See {}.", self.log.path().display());
                    if offer.text.encode_utf16().count() + location.encode_utf16().count() <= 255 {
                        offer.text.push_str(&location);
                    } else {
                        offer.text.push_str(" See the resident log.");
                    }
                }
                self.queue_balloon(Balloon {
                    text: offer.text,
                    warning: offer.warning,
                    open,
                });
            }
            if let Err(error) = self.recovery.acknowledge() {
                self.log.line(&format!(
                    "recording recovery: could not acknowledge the offer: {error}"
                ));
            }
        }
    }

    /// Whether nothing the resident started, and no recorder, is at work.
    fn library_idle(&mut self) -> bool {
        let current = self.standby.current();
        let works = |id| Some(id) != current && !self.standby.only_a_notice(id);
        if QUITTING.get()
            || self.standby.capture_pending()
            || self.children.iter().any(|(id, _)| works(*id))
            || self.recording.outstanding()
            || self.recovery.running()
            || self.recovery_due
            || !self.pending_editors.is_empty()
        {
            return false;
        }
        if recorder_stopped(self.instance.as_deref()) {
            return true;
        }
        // The take is over but its recorder has not left: its exit wakes the loop.
        let recorder = mdcap_recorder_ipc::recorder_names(self.instance.as_deref())
            .and_then(|(mutex, _)| mdcap_recorder_ipc::published_recorder_identity(&mutex))
            .ok()
            .flatten()
            .map(|(pid, _)| pid);
        self.cleanup.wait_for_recorder(recorder);
        false
    }

    /// Take in what the cleaner did, and start the pass that is owed once nothing else runs.
    fn step_cleanup(&mut self) {
        for line in self.cleanup.poll() {
            self.log.line(&line);
        }
        if self.cleanup.ready()
            && self.library_idle()
            && let Err(error) = self.cleanup.start(&self.app, &self.job)
        {
            self.log.line(&format!("cleanup: could not start: {error}"));
        }
    }

    /// Whether the look for a newer release can start now: the standby child is there, and no
    /// capture, picker or recovery wants the disk or the processor.
    fn update_can_start(&self) -> bool {
        let current = self.standby.current();
        self.update.once.wanted()
            && !QUITTING.get()
            && current.is_some()
            && !self.standby.capture_pending()
            && self.children.iter().all(|(id, _)| Some(*id) == current)
            && !self.recovery.running()
    }

    /// Take in what the look for a newer release found, and start it once after the start.
    fn step_update(&mut self) {
        let heard = self.update.poll();
        for line in &heard.log {
            self.log.line(line);
        }
        if let Some(version) = heard.newer {
            // It yields to any other notice: nothing about it is urgent.
            self.balloons.notify_behind(
                Balloon {
                    text: format!("mdcap {version} is ready. Click to see it in Settings."),
                    warning: false,
                    open: Some(Open::Updates),
                },
                now_ms(),
            );
            self.present_balloon();
        }
        if self.update_can_start()
            && let Err(error) = self.update.start(&self.app, &self.job)
        {
            self.log
                .line(&format!("update check: could not start: {error}"));
        }
    }

    fn child(&mut self, id: ChildId) -> Option<&mut Child> {
        self.children
            .iter_mut()
            .find(|(c, _)| *c == id)
            .map(|(_, c)| c)
    }

    /// Give the machine an event and carry out what it says, including the events that carrying
    /// it out produces (a start that fails, a write that fails). Log lines are only queued here.
    fn feed(&mut self, event: Event) {
        let mut queue = VecDeque::from([event]);
        while let Some(event) = queue.pop_front() {
            if let Event::Done { outcome, .. } = &event
                && !matches!(
                    outcome,
                    mdcap_proto::Outcome::Cancelled
                        | mdcap_proto::Outcome::Discarded
                        | mdcap_proto::Outcome::RecordingStarted
                )
            {
                self.cleanup.due.ask();
            }
            match &event {
                Event::RecordingArmed(child, armed) => {
                    let (child, armed) = (*child, *armed);
                    let busy = self.standby.capture_pending();
                    self.change_take(|a| {
                        a.recording
                            .picker(|take| take.picker_armed(child, armed), busy)
                    });
                    continue;
                }
                Event::RecordingAccepting(child, armed) => {
                    let (child, armed) = (*child, *armed);
                    let busy = self.standby.capture_pending();
                    self.change_take(|a| {
                        a.recording
                            .picker(|take| take.picker_accepting(child, armed), busy)
                    });
                    continue;
                }
                Event::Done {
                    child,
                    outcome: mdcap_proto::Outcome::RecordingStarted,
                    ..
                } => {
                    let child = *child;
                    let busy = self.standby.capture_pending();
                    self.change_take(|a| {
                        a.recording.picker(|take| take.picker_started(child), busy)
                    });
                }
                // Anything else that ends a picker before the recorder owns a take.
                Event::Done { child, .. } | Event::Failed(child, _) | Event::Exited(child, _) => {
                    let child = *child;
                    let busy = self.standby.capture_pending();
                    self.change_take(|a| {
                        a.recording
                            .picker_over(|take| take.picker_ended(child), busy)
                    });
                }
                _ => {}
            }
            let standby_ready = matches!(event, Event::Ready(id) if self.standby.current() == Some(id) && self.standby.word() == "starting");
            let warned = self.standby.warned();
            for action in self.standby.step(event, now_ms()) {
                match action {
                    Action::Send(id, shot) => {
                        // A Stop pressed while this pick waited for its child cancels it at once.
                        let cancel = matches!(shot.mode, Mode::Record | Mode::RecordLastRegion)
                            && !self.recording.take_mut().picker_sent(id).is_empty();
                        let mut line = ToChild::Shot {
                            mode: shot.mode,
                            after: shot.after,
                            hotkey_qpc: shot.qpc,
                        }
                        .encode();
                        if cancel {
                            line.push_str(&ToChild::Cancel.encode());
                        }
                        let result = match self.child(id) {
                            Some(c) => c.write(&line),
                            None => Err(String::from("no such child")),
                        };
                        if let Err(e) = result {
                            queue.push_back(Event::WriteFailed(id, e));
                        }
                    }
                    Action::Cancel(id) => {
                        let result = match self.child(id) {
                            Some(c) => c.write(&ToChild::Cancel.encode()),
                            None => Err(String::from("no such child")),
                        };
                        if let Err(e) = result {
                            self.log
                                .line(&format!("child {id}: the cancel was not written: {e}"));
                        }
                    }
                    Action::Start(id) => match Child::start_with_isolation(
                        &self.app,
                        &self.job,
                        self.instance.as_deref().zip(self.recovery.library()),
                    ) {
                        Ok(c) => {
                            self.log.line(&format!("child {id}: started pid {}", c.pid));
                            self.children.push((id, c));
                        }
                        Err(e) => queue.push_back(Event::StartFailed(id, e)),
                    },
                    Action::Kill(id) => {
                        if let Some(at) = self.children.iter().position(|(c, _)| *c == id) {
                            let (_, mut c) = self.children.remove(at);
                            self.log.line(&format!("child {id}: killed pid {}", c.pid));
                            c.kill();
                        }
                    }
                    Action::SendQuit(id) => {
                        if let Some(c) = self.child(id) {
                            let _ = c.write(&ToChild::Quit.encode());
                        }
                    }
                    Action::StartRole(role) => self.start_role(role),
                    Action::Log(text) => self.log.line(&text),
                    Action::Warn(_) => {}
                }
            }
            if warned != self.standby.warned() {
                self.tray(false);
            }
            if standby_ready {
                self.start_recovery();
            }
        }
        if !self.standby.capture_pending() {
            self.change_take(|a| a.recording.picker_over(Take::standby_idle, false));
        }
        self.schedule_recording_probe(now_ms());
    }

    fn start_role(&mut self, role: Role) {
        if role.pins() {
            self.launch_role(role);
        } else {
            queue_editor(&mut self.pending_editors, role);
        }
    }

    /// Start the oldest queued editor when nothing is in the way. One per step, a moment
    /// apart: each start reaches the one main window, and the last request stays selected.
    fn open_pending_editor(&mut self) {
        let now = now_ms();
        if self.pending_editors.is_empty() || QUITTING.get() || now < self.next_editor_at {
            return;
        }
        if self.editor_question()
            && let Some(role) = self.pending_editors.pop_front()
        {
            self.next_editor_at = now.saturating_add(EDITOR_GAP_MS);
            self.launch_role(role);
        }
    }

    fn launch_role(&mut self, role: Role) {
        let mut args = role.args();
        if !matches!(role, Role::LibraryEditor(..))
            && let Some(root) = self.recovery.library()
        {
            args.extend(["--library".into(), root.to_string_lossy().into_owned()]);
        }
        if let Some(instance) = &self.instance {
            args.extend(["--instance".into(), instance.clone()]);
        }
        match super::child::start_role(&self.app, &args) {
            Ok(pid) => self
                .log
                .line(&format!("role: started {} (pid {pid})", args.join(" "))),
            Err(error) => self.log.line(&format!(
                "role: could not start {}: {error}",
                args.join(" ")
            )),
        }
    }

    fn open_recovered(&mut self, id: CaptureId) {
        self.recorder_events();
        if let Some(role) = crate::recovery::editor_for(
            id,
            &self.recovered,
            self.recording.live_capture(),
            self.recovery.library(),
        ) {
            self.start_role(role);
        }
    }

    /// The machine's event for one line from child `id`.
    fn line_event(id: ChildId, line: &str) -> Event {
        match FromChild::decode(line) {
            Ok(FromChild::Ready) => Event::Ready(id),
            Ok(FromChild::Visible {
                pixels_ms,
                visible_ms,
            }) => Event::Visible {
                child: id,
                pixels_ms,
                visible_ms,
            },
            Ok(FromChild::Done { id: cap, outcome }) => Event::Done {
                child: id,
                id: cap,
                outcome,
            },
            Ok(FromChild::Edit { id: capture }) => Event::Edit(id, capture),
            Ok(FromChild::Failed { reason }) => Event::Failed(id, reason),
            Ok(FromChild::Diagnostic { detail }) => Event::Diagnostic(id, detail),
            Ok(FromChild::Staying(stay)) => Event::Staying(id, stay),
            Ok(FromChild::RecordingAttempt(attempt)) => Event::RecordingArmed(id, armed(attempt)),
            Ok(FromChild::RecordingAccepting(attempt)) => {
                Event::RecordingAccepting(id, armed(attempt))
            }
            Err(e) => Event::BadLine(id, format!("{e}: {:?}", line.trim_end())),
        }
    }

    fn child_line(&mut self, id: ChildId, line: &str) {
        if matches!(
            FromChild::decode(line),
            Err(mdcap_proto::ProtoError::WrongVersion(_))
        ) {
            self.version_mismatch("the capture helper");
        }
        self.feed(Self::line_event(id, line));
    }

    /// Read every child's finished reads and exits, without waiting.
    fn poll_children(&mut self) {
        let ids: Vec<ChildId> = self.children.iter().map(|(id, _)| *id).collect();
        for id in ids {
            while let Some(c) = self.child(id) {
                if c.ended || !c.read_ready() {
                    break;
                }
                let lines = c.collect();
                for line in lines {
                    self.child_line(id, &line);
                }
            }
            let Some(c) = self.child(id) else { continue };
            if c.has_exited() {
                // The exit is final: what is already in the pipe is read, and the rest (a
                // grandchild may hold the pipe open) is not waited for.
                let lines = c.drain_now();
                let code = c.exit_code();
                let pid = c.pid;
                for line in lines {
                    self.child_line(id, &line);
                }
                if let Some(at) = self.children.iter().position(|(c, _)| *c == id) {
                    self.children.remove(at);
                    self.log
                        .line(&format!("child {id}: pid {pid} exited with code {code}"));
                    self.feed(Event::Exited(id, code));
                }
            }
        }
    }

    fn replace_keys(&mut self, mut rows: Vec<RowState>) {
        let mut previous: Vec<_> = self.rows.drain(..).zip(self.hotkey_ids.drain(..)).collect();
        let mut assigned = std::collections::BTreeSet::new();
        self.hotkey_ids = rows
            .iter_mut()
            .map(|state| {
                if !matches!(state.held, Held::Skipped(_))
                    && let Some(at) = previous.iter().position(|(old, _)| {
                        old.row.key == state.row.key && !matches!(old.held, Held::Skipped(_))
                    })
                {
                    let (old, id) = previous.swap_remove(at);
                    state.held = old.held;
                    assigned.insert(id);
                    return id;
                }
                for _ in 1..0xBFFF {
                    let id = self.next_hotkey;
                    self.next_hotkey = self.next_hotkey % 0xBFFF + 1;
                    if !previous.iter().any(|(_, used)| *used == id) && assigned.insert(id) {
                        return id;
                    }
                }
                0
            })
            .collect();
        for (row, id) in previous {
            if matches!(row.held, Held::Yes) {
                // SAFETY: this chord was registered on this resident's own window.
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), id);
                }
            }
        }
        self.rows = rows;
    }

    /// Ask Windows for every row's key (after letting go of it, so a key held is verified), unless
    /// paused. Each result is logged.
    fn register_all(&mut self, why: &str) {
        if self.paused {
            return;
        }
        self.log.line(&format!("keys: registering ({why})"));
        for (&id, state) in self.hotkey_ids.iter().zip(&mut self.rows) {
            if matches!(state.held, Held::Skipped(_)) {
                self.log
                    .line(&format!("  {}: {}", state.row.to_text(), state.held.text()));
                continue;
            }
            if id == 0 {
                continue;
            }
            let capture_key = super::settings::windows_capture_key(state.row.key);
            match key_step(&state.held, capture_key, self.capture_keys, why) {
                KeyStep::Keep => continue,
                KeyStep::Release => {
                    // SAFETY: any registration being removed belongs to this resident window.
                    unsafe {
                        let _ = UnregisterHotKey(Some(self.hwnd), id);
                    }
                    state.held = Held::Paused;
                    continue;
                }
                KeyStep::Register => {}
            }
            let (mods, vk) = keys::hotkey_numbers(&state.row.key);
            // SAFETY: registrations on our own window.
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
                state.held = match RegisterHotKey(Some(self.hwnd), id, HOT_KEY_MODIFIERS(mods), vk)
                {
                    Ok(()) => Held::Yes,
                    Err(e) => Held::Refused(format!("0x{:08X} {}", e.code().0 as u32, e.message())),
                };
            }
            self.log
                .line(&format!("  {}: {}", state.row.to_text(), state.held.text()));
        }
        self.tray(false);
    }

    /// Let go of every key ("Pause hotkeys" or quitting).
    fn unregister_all(&mut self, paused: bool) {
        for (&id, state) in self.hotkey_ids.iter().zip(&mut self.rows) {
            if matches!(state.held, Held::Yes) {
                // SAFETY: our own registration.
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), id);
                }
            }
            if paused && !matches!(state.held, Held::Skipped(_)) {
                state.held = Held::Paused;
            }
        }
    }

    /// Add the tray icon (`add`, or when it is not there) or bring its picture and tooltip up to
    /// date.
    fn tray(&mut self, add: bool) {
        let warning = self.warned();
        let tip = self.recording.tip().map(str::to_owned).unwrap_or_else(|| {
            keys::tooltip(&self.rows, self.paused, self.standby.word() == "stopped")
        });
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_TRAY,
            hIcon: if self.recording.active() {
                self.icons.recording
            } else if warning {
                self.icons.warning
            } else {
                self.icons.normal
            },
            ..Default::default()
        };
        for (out, unit) in data.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *out = unit;
        }
        // SAFETY: the structure is complete and ours.
        let added = unsafe {
            let add_it = |data: &mut NOTIFYICONDATAW| {
                let ok = Shell_NotifyIconW(NIM_ADD, data).as_bool();
                if ok {
                    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                    let _ = Shell_NotifyIconW(NIM_SETVERSION, data);
                }
                ok
            };
            if add || !self.icon_added {
                // A new taskbar has no icon of ours; at start there is none either. If the add
                // fails because the icon is in fact there, a modify brings it up to date.
                add_it(&mut data) || Shell_NotifyIconW(NIM_MODIFY, &data).as_bool()
            } else {
                Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() || add_it(&mut data)
            }
        };
        if added != self.icon_added {
            self.log.line(if added {
                "tray: icon shown"
            } else {
                "tray: icon could not be shown (no taskbar yet?)"
            });
        }
        self.icon_added = added;
        self.present_balloon();
    }

    /// Update only the tooltip on a recording timer tick.
    fn recording_tip(&mut self) {
        let Some(tip) = self.recording.tip() else {
            return;
        };
        let data = recording_tip_data(self.hwnd, tip);
        // SAFETY: updates only this resident's icon tooltip.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn recorder_events(&mut self) {
        let mut events = Vec::new();
        if let Some(watcher) = &self.watcher {
            while let Ok(event) = watcher.events.try_recv() {
                events.push(event);
            }
        }
        for event in events {
            match event {
                super::recording::Event::Status(status, process) => {
                    let busy = self.standby.capture_pending();
                    let mut notice = None;
                    self.change_take(|a| {
                        let (text, effects) = a.recording.observe(*status, process, busy, now_ms());
                        notice = text;
                        effects
                    });
                    if let Some(notice) = notice {
                        if let Some(detail) = notice.detail {
                            self.log.line(&format!("recording failure: {detail}"));
                        }
                        self.recording_notice(&notice.text);
                    }
                }
                super::recording::Event::Disconnected => self.change_take(|a| {
                    a.recording.disconnect();
                    Vec::new()
                }),
                super::recording::Event::Attached(process) => self.recording.attached(process),
                super::recording::Event::Settled => {
                    let exists = !recorder_stopped(self.instance.as_deref());
                    let busy = self.standby.capture_pending();
                    let peer = self.silent_peer();
                    self.change_take(|a| {
                        a.recording
                            .take_mut()
                            .unreachable(exists, busy, peer, now_ms())
                    });
                    self.recording.episode_over();
                }
                super::recording::Event::ContactLost { stop_undelivered } => {
                    self.change_take(|a| {
                        a.recording.contact_lost();
                        Vec::new()
                    });
                    if stop_undelivered {
                        self.stop_undelivered();
                    } else {
                        self.recording_notice(
                            "Lost contact with the recorder. Recording may still be active.",
                        );
                    }
                }
                super::recording::Event::VersionMismatch => {
                    self.log.line(&format!(
                        "version: the recorder does not match this resident ({})",
                        mdcap_proto::VERSION
                    ));
                    self.recording_notice(mdcap_proto::OTHER_BUILD_RECORDER);
                }
                super::recording::Event::Error(error) => {
                    self.log.line(&format!("recording: {error}"))
                }
                super::recording::Event::StopFailed { detail, answered } => {
                    self.log.line(&format!("recording stop failed: {detail}"));
                    if answered {
                        self.recording_notice(crate::take::STOP_FAILED);
                    } else {
                        self.stop_undelivered();
                    }
                }
                super::recording::Event::ToggleFailed(error) => {
                    self.log
                        .line(&format!("recording pause/resume failed: {error}"));
                    self.recording_notice("Could not pause or resume the recording.");
                }
            }
        }
        self.schedule_recording_probe(now_ms());
        self.wake_ready_editors();
    }

    /// Change the take model or the view, then bring the tray, the timer and the probe in line
    /// and carry out what the model asked for. Every change goes through here, so no path can
    /// leave the red icon, the one-second timer or a waiting editor behind.
    fn change_take(&mut self, change: impl FnOnce(&mut Self) -> Vec<Effect>) {
        let before = RecordingUi::read(&self.recording);
        let live = self.recording.take().is_live();
        let effects = change(self);
        // A take that stopped for lack of disk space ends here too.
        if live && !self.recording.take().is_live() {
            self.cleanup.due.ask();
        }
        self.recording.sync_tip();
        self.update_recording_ui(before);
        self.schedule_recording_probe(now_ms());
        self.run_take_effects(effects);
    }

    fn run_take_effects(&mut self, effects: Vec<Effect>) {
        let mut effects = VecDeque::from(effects);
        while let Some(effect) = effects.pop_front() {
            match effect {
                Effect::Dispatch(shot) => {
                    let mode = shot.mode.to_text();
                    self.feed(Event::Hotkey(shot));
                    self.log.line(&pick_dispatched_line(&mode));
                }
                Effect::CancelPick(child) => {
                    self.log
                        .line(&format!("record: cancel the picker in child {child}"));
                    if let Some(c) = self.child(child) {
                        let _ = c.write(&ToChild::Cancel.encode());
                    }
                }
                Effect::SendStop(order) => {
                    self.log.line(&format!("record: stop {:?}", order.target));
                    if !self.watcher.as_ref().is_some_and(|w| w.stop(order)) {
                        self.recording_notice(crate::take::STOP_FAILED);
                    }
                }
                Effect::Reattach => {
                    self.recontact_at = now_ms().saturating_add(RECONTACT_MS);
                    if !self.watcher.as_ref().is_some_and(|w| w.reattach()) {
                        // No watcher at all: the answer is "unreachable", now.
                        let exists = !recorder_stopped(self.instance.as_deref());
                        let busy = self.standby.capture_pending();
                        effects.extend(self.recording.take_mut().unreachable(
                            exists,
                            busy,
                            None,
                            now_ms(),
                        ));
                    }
                }
                Effect::Notice(text) => self.recording_notice(text),
            }
        }
    }

    fn update_recording_ui(&mut self, before: RecordingUi) {
        let (timer_changed, redraw) = before.changes(&self.recording);
        if timer_changed {
            // SAFETY: this timer belongs to our hidden window.
            unsafe {
                if self.recording.timer_needed() {
                    SetTimer(Some(self.hwnd), RECORDING_TIMER, 1000, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), RECORDING_TIMER);
                }
            }
        }
        if redraw {
            self.tray(false);
        }
    }

    /// The recorder process of an attachment episode that got no answer, if it is alive:
    /// the one the watcher connected to in that episode, or, when the pipe did not even
    /// accept, the one the recorder itself published beside its singleton. Either is only a
    /// candidate; ending it verifies creation time and executable on the process itself.
    fn silent_peer(&self) -> Option<mdcap_proto::recording::ProcessIdentity> {
        let published = || {
            let (mutex, _) = mdcap_recorder_ipc::recorder_names(self.instance.as_deref()).ok()?;
            let (pid, created_at) = mdcap_recorder_ipc::published_recorder_identity(&mutex)
                .ok()
                .flatten()?;
            Some(mdcap_proto::recording::ProcessIdentity { pid, created_at })
        };
        let alive = |process: &mdcap_proto::recording::ProcessIdentity| {
            mdcap_recorder_ipc::process_identity_is_alive((process.pid, process.created_at))
        };
        self.recording
            .peer()
            .filter(alive)
            .or_else(|| published().filter(alive))
    }

    /// A Stop got no answer from the recorder. With a known recorder process nothing is said
    /// yet: a recorder closes its pipe before it has left, so it may only be exiting. The
    /// take model waits for the exit probe and reports a process that is still alive after
    /// the grace as not responding. Without a known process the failure is reported now.
    fn stop_undelivered(&mut self) {
        let mut waiting = false;
        self.change_take(|a| {
            waiting = a.recording.take_mut().suspect(now_ms());
            Vec::new()
        });
        if waiting {
            self.log
                .line("record: the recorder is silent; waiting to see whether it is exiting");
        } else {
            self.recording_notice("Could not stop the recording. Recording may still be active.");
        }
    }

    /// The user confirmed "End recording". The process is ended only if it is still the one
    /// the menu offered, and only by its identity.
    fn end_recording(&mut self, offered: mdcap_proto::recording::ProcessIdentity) {
        if self.recording.take().end_offer() != Some(offered) {
            self.log
                .line("record: end recording skipped; the recorder answered or is gone");
            return;
        }
        // The recorder is always the configured app executable, whatever its file name: the
        // process must be running exactly that file, or nothing is ended.
        let Some(image) = super::single::app_image_path(&self.app) else {
            self.log
                .line("record: cannot resolve the app executable; the recorder was not ended");
            self.recording_notice("Could not end the recorder. Details are in the log.");
            return;
        };
        match super::single::terminate_identified(offered.pid, offered.created_at, Some(&image)) {
            Ok(()) => {
                self.log
                    .line(&format!("record: ended recorder pid {}", offered.pid));
                self.ending = Some(offered);
                self.record_probe_at = Some(now_ms());
            }
            Err(error) => {
                self.log
                    .line(&format!("record: could not end the recorder: {error}"));
                self.recording_notice("Could not end the recorder. Details are in the log.");
            }
        }
    }

    /// What the tray knows that the take model does not hold itself.
    fn record_edge(&self) -> crate::recording::Edge {
        crate::recording::Edge {
            standby_busy: self.standby.capture_pending(),
            connecting: self.watcher.as_ref().is_some_and(|w| w.connecting()),
            recorder_exists: !recorder_stopped(self.instance.as_deref()),
        }
    }

    /// Whether an editor may open now without appearing over a capture or in a recording.
    ///
    /// One decision for the resident's own editor launches, for the completion helper's
    /// question and for a main window that wants to show itself: free exactly when Record
    /// itself would be free to start, no request is waiting to be served, and the resident
    /// has no message box of its own open: an editor that came to the front then would
    /// cover a question the user is still to answer. One difference from Record: during the
    /// countdown to a delayed capture a window may open, because the user is arranging the
    /// screen and may want that one in the picture.
    fn editor_free(&self) -> bool {
        let queued = REQUESTS.with_borrow(|requests| !requests.is_empty());
        let mut edge = self.record_edge();
        edge.standby_busy &= !self.standby.counting(now_ms());
        !queued
            && !QUITTING.get()
            && BOXES_OPEN.get() == 0
            && self.recording.action(edge) == RecordAction::Start
    }

    /// An editor asks whether it may open. The answer is [`App::editor_free`]; a refusal
    /// caused by a recorder the resident has no snapshot of also asks the watcher to find
    /// that recorder (at most every few seconds), so the editor waits for an answer and not
    /// for the recorder to exit. If the recorder stays silent the user is told once.
    fn editor_question(&mut self) -> bool {
        if self.editor_free() {
            self.editor_block_noticed = false;
            return true;
        }
        if self.recording.action(self.record_edge()) == RecordAction::Probe {
            let now = now_ms();
            let asked_before = self.recontact_at != 0 && now >= self.recontact_at;
            if asked_before && !std::mem::replace(&mut self.editor_block_noticed, true) {
                self.log
                    .line("editor: waiting for a recorder that does not answer");
                self.recording_notice(crate::take::UNREACHABLE);
            }
            self.recontact(now);
        }
        // Said once per box. The line reaches the file only through the service step, so it
        // also shows that the step runs inside the box's message loop.
        if BOXES_OPEN.get() > 0 && !BOX_WAIT_LOGGED.replace(true) {
            self.log.line(EDITOR_WAITS_FOR_BOX);
        }
        false
    }

    /// Look at the waiting editors again. Called on every service step, so no event has to
    /// remember them.
    fn wake_ready_editors(&mut self) {
        let waiting = EDITOR_WAITERS.with_borrow(|waiters| !waiters.is_empty())
            || !self.pending_editors.is_empty();
        if waiting && self.editor_question() {
            wake_editor_waiters();
        }
    }

    fn recontact(&mut self, now: u64) {
        if now >= self.recontact_at && !self.watcher.as_ref().is_some_and(|w| w.connecting()) {
            self.recontact_at = now.saturating_add(RECONTACT_MS);
            if let Some(watcher) = &self.watcher {
                watcher.reattach();
            }
        }
    }

    /// Two builds met. Mixed versions are not supported, so the user is told once per run to
    /// restart; every further meeting is only logged.
    fn version_mismatch(&mut self, what: &str) {
        self.log.line(&format!(
            "version: {what} does not match this resident ({})",
            mdcap_proto::VERSION
        ));
        if !std::mem::replace(&mut self.version_noticed, true) {
            self.queue_balloon(Balloon {
                text: mdcap_proto::RESTART_NOTICE.into(),
                warning: true,
                open: None,
            });
        }
    }

    fn recording_notice(&mut self, text: &str) {
        self.log.line(&format!("recording: {text}"));
        self.queue_balloon(Balloon {
            text: text.into(),
            warning: true,
            open: None,
        });
    }

    /// A notice from the completion process. It yields to a balloon already on screen, so a
    /// recording's stop notice is never covered by "the copy could not be made".
    fn completion_notice(&mut self, text: &str) {
        self.log.line(&format!("recording: {text}"));
        self.balloons.notify_behind(
            Balloon {
                text: text.into(),
                warning: true,
                open: None,
            },
            now_ms(),
        );
        self.present_balloon();
    }

    fn queue_balloon(&mut self, notice: Balloon) {
        self.balloons.notify(notice);
        self.present_balloon();
    }

    /// Submit the newest notice even when Explorer suppressed an earlier one's callbacks.
    fn present_balloon(&mut self) {
        if self.icon_added {
            let hwnd = self.hwnd;
            self.balloons
                .present(now_ms(), |notice| Self::show_balloon(hwnd, notice));
        }
        // Explorer may never confirm a balloon (Focus Assist): a held notice then takes its
        // turn when the grace ends, with no other event needed.
        // SAFETY: the timer belongs to our own window.
        unsafe {
            match self.balloons.held_wait(now_ms(), self.icon_added) {
                Some(ms) => {
                    SetTimer(
                        Some(self.hwnd),
                        HELD_BALLOON_TIMER,
                        u32::try_from(ms).unwrap_or(u32::MAX),
                        None,
                    );
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), HELD_BALLOON_TIMER);
                }
            }
        }
    }

    fn show_balloon(hwnd: HWND, notice: &Balloon) -> bool {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_INFO,
            dwInfoFlags: if notice.warning {
                NIIF_WARNING
            } else {
                NIIF_INFO
            },
            ..Default::default()
        };
        for (out, unit) in data
            .szInfoTitle
            .iter_mut()
            .zip("mdcap".encode_utf16().take(63))
        {
            *out = unit;
        }
        for (out, unit) in data
            .szInfo
            .iter_mut()
            .zip(notice.text.encode_utf16().take(255))
        {
            *out = unit;
        }
        // SAFETY: the icon data and its strings live for the duration of the call.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
    }

    fn balloon_event(&mut self, event: u32) {
        if event == NIN_BALLOONSHOW {
            self.balloons.shown();
            // SAFETY: the confirmation ends the wait on our own window's timer.
            let _ = unsafe { KillTimer(Some(self.hwnd), HELD_BALLOON_TIMER) };
        } else if event == NIN_BALLOONUSERCLICK {
            match self.balloons.click() {
                Some(Open::Recovered(id)) => self.open_recovered(id),
                Some(Open::Settings) => self.start_role(Role::Settings),
                Some(Open::Updates) => self.start_role(Role::Updates),
                None => {}
            }
            // A notice held back for the clicked balloon can be shown now.
            self.present_balloon();
        } else {
            self.balloons.dismiss();
            self.present_balloon();
        }
    }

    /// Resume, unlock or a new taskbar: put the icon back if needed and take the keys again.
    fn recheck(&mut self, why: &str, new_taskbar: bool) {
        if new_taskbar {
            self.dpi = window_dpi(self.hwnd);
            self.icons = Icons::new(self.dpi);
            self.icon_added = false;
            self.balloons.explorer_restarted();
        }
        self.tray(new_taskbar);
        if self.paused {
            self.log
                .line(&format!("keys: paused; not registering after {why}"));
        } else {
            self.register_all(why);
        }
    }

    /// A capture asked for by a key, the tray or `--capture`; `qpc` was read first.
    fn capture(&mut self, mut shot: Shot, source: &str) {
        if QUITTING.get() {
            return;
        }
        if matches!(shot.mode, Mode::Record | Mode::RecordLastRegion) {
            // Record is one key for Start and Stop. The take model decides which, and a Start
            // comes back as an effect, so no path starts a picker beside a take.
            let edge = self.record_edge();
            let action = self.recording.action(edge);
            self.log.line(&record_key_line(source, action));
            self.change_take(|a| a.recording.press(shot, edge, now_ms()));
            return;
        }
        shot.after = self.settings.resolve_after(shot.after);
        let mode = shot.mode.to_text();
        self.feed(Event::Hotkey(shot));
        self.log.line(&format!("{source}: capture {mode}"));
    }

    fn probe_recording_exit(&mut self) {
        if self.recording.take().probe_target().is_none() {
            return;
        }
        let instance = self.instance.clone();
        self.change_take(|a| {
            let gone = a.recording.take_mut().probe(
                |process| {
                    mdcap_recorder_ipc::process_identity_is_alive((process.pid, process.created_at))
                },
                || recorder_stopped(instance.as_deref()),
            );
            if gone {
                a.log
                    .line("record: the recorder process is gone; the take is over");
                a.recording.recorder_gone();
            }
            Vec::new()
        });
        // A recorder the user ended left its take unclosed: recover what it recorded now,
        // not at the next start.
        if self.ending.is_some() && !self.recording.take().is_live() {
            self.ending = None;
            self.recovery_due = self.recovery.enabled();
            self.recover_ended();
        }
    }

    fn schedule_recording_probe(&mut self, now: u64) {
        if self.recording.take().is_live() {
            self.record_probe_at.get_or_insert(now.saturating_add(1000));
        } else {
            self.record_probe_at = None;
        }
    }

    fn tick_recording(&mut self, now: u64) {
        if self.record_probe_at.is_some_and(|deadline| now >= deadline) {
            self.record_probe_at = None;
            self.probe_recording_exit();
            self.schedule_recording_probe(now);
        }
        if self
            .recording
            .take()
            .deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            // The exit probe always has its say before a deadline is judged: a recorder
            // that has exited is over, not unresponsive.
            self.probe_recording_exit();
        }
        if self
            .recording
            .take()
            .deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            let exists = !recorder_stopped(self.instance.as_deref());
            let busy = self.standby.capture_pending();
            self.change_take(|a| a.recording.take_mut().tick(now, exists, busy));
        }
        // A take the resident cannot see is asked after, not waited out.
        if self.recording.outstanding() && self.recording.snapshot().is_none() {
            self.recontact(now);
        }
    }

    /// The after-capture choice of the first `select` row.
    fn select_after(&self) -> After {
        keys::first_select(&self.rows)
            .map(|r| r.after)
            .unwrap_or(After::AsSetting)
    }

    /// The tray window's DPI changed: draw the icon again when its size changes.
    fn dpi_changed(&mut self, dpi: u32) {
        if icon::redraw_needed(self.dpi, dpi) {
            self.log.line(&format!(
                "tray: DPI {} -> {dpi}; icon redrawn at {} px",
                self.dpi,
                icon::size_for_dpi(dpi)
            ));
            self.icons = Icons::new(dpi);
            self.dpi = dpi;
            self.tray(false);
        }
        self.dpi = dpi;
    }

    fn status(&self) -> Status {
        // SAFETY: the pseudo handle of this process.
        let me = unsafe { GetCurrentProcess() };
        let (private_bytes, working_set) = super::memory(me);
        Status {
            pid: std::process::id(),
            paused: self.paused,
            warning: self.warned(),
            rows: self
                .rows
                .iter()
                .map(|s| (s.row.to_text(), s.held.text()))
                .collect(),
            standby: String::from(self.standby.word()),
            standby_pid: self
                .standby
                .current()
                .and_then(|id| self.children.iter().find(|(c, _)| *c == id))
                .map(|(_, c)| c.pid)
                .unwrap_or(0),
            helpers: self
                .cleanup
                .pid()
                .into_iter()
                .chain(self.update.pid())
                .collect(),
            failures: self.standby.failures(),
            captures: self.standby.captures(),
            private_bytes,
            working_set,
            cpu_ms: super::cpu_100ns(me).unwrap_or(0) as f64 / 10_000.0,
        }
    }

    /// Whether something that a quit must not interrupt is going on beside the current child.
    fn working(&self) -> bool {
        self.recording.active()
            || self.recording.outstanding()
            || self.watcher.as_ref().is_some_and(|w| w.connecting())
            || !recorder_stopped(self.instance.as_deref())
            || self.recovery.running()
            || self.former_child_runs()
    }

    /// Whether a child that is no longer the current one is still at work. One that only shows
    /// a notice is not.
    fn former_child_runs(&self) -> bool {
        let current = self.standby.current();
        self.children.iter().any(|(id, child)| {
            Some(*id) != current && !self.standby.only_a_notice(*id) && !child.has_exited()
        })
    }

    /// Cancels a countdown to a delayed capture and waits a moment for its child to end. A
    /// child whose countdown had just ended is taking a picture by then: it is left alone, and
    /// the quit is refused as during any other capture.
    fn end_countdown(&mut self) {
        self.feed(Event::EndCountdown);
        let until = now_ms().saturating_add(COUNTDOWN_END_MS);
        while now_ms() < until {
            self.poll_children();
            let shown = matches!(self.standby.phase(), Phase::Busy { visible: true, .. });
            if shown || !self.standby.capture_pending() && !self.former_child_runs() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Maintenance shutdown leaves all active work alone, including captures that sent
    /// "done" but haven't exited and recovery workers still writing to the library. A
    /// countdown is not such work: there is no picture yet, so it is cancelled.
    fn prepare_quit(&mut self) -> bool {
        // Retire an already-exited recovery worker before judging whether it is busy.
        self.poll_recovery();
        self.recorder_events();
        // Only for a quit that nothing else would refuse.
        if self.standby.counting(now_ms()) && !self.working() {
            self.end_countdown();
        }
        let current = self.standby.current();
        if self.standby.capture_pending() || self.working() {
            self.log
                .line("quit refused: capture, recording or recovery is still in progress");
            return false;
        }
        // Nor does a notice that waits to be read.
        self.feed(Event::EndNotices);
        // A cleanup pass never holds up a quit: it may be ended at any point.
        for line in self.cleanup.stop() {
            self.log.line(&line);
        }
        self.update.stop();
        // Check before touching the standby pipe. A recorder can inherit the job
        // despite breakaway, so tracked children alone cannot establish that it is safe.
        let standby_pid = current.and_then(|id| self.child(id).map(|child| child.pid));
        if !self.job.wait_until_only(standby_pid, 250) {
            self.log
                .line("quit refused: another process is still in the capture job");
            return false;
        }
        // Commit to quit before the pipe closes, so an exit here cannot count as a
        // failure or start a replacement.
        self.feed(Event::Quit);
        if let Some(child) = current.and_then(|id| self.child(id))
            && !child.close_and_wait(1_000)
        {
            // No capture was pending and the job contained only this standby.
            // Terminate by its owned handle, never by executable name or PID.
            let pid = child.pid;
            child.kill();
            let stopped = child.close_and_wait(1_000);
            self.log.line(&format!(
                "quit: idle standby pid {pid} missed its exit deadline; {}",
                if stopped {
                    "terminated"
                } else {
                    "still supervised after termination request"
                }
            ));
            if !stopped {
                return false;
            }
        }
        if !self.job.wait_until_only(None, 250) {
            self.log
                .line("quit deferred: the capture job still has a live process");
            return false;
        }
        true
    }

    /// Finish quitting. The maintenance request has already waited for the job's children.
    fn shutdown(&mut self) {
        let current = self.standby.current();
        self.feed(Event::Quit);
        for (id, mut c) in std::mem::take(&mut self.children) {
            if Some(id) == current && !c.close_and_wait(1_000) {
                self.log.line(&format!(
                    "child {id}: pid {} did not quit in time; the job ends it",
                    c.pid
                ));
            }
        }
        // Pins live until mdcap exits. Their process saves what is to come back and ends.
        super::pins::close(self.instance.as_deref());
        self.log.line("quit");
        self.log.finish();
    }
}

/// What a request from a second start does; whether it was done. `stamp` is the counter
/// reading taken when the request arrived.
fn on_request(hwnd: HWND, request: Request, stamp: u64) -> bool {
    match request {
        Request::Menu => {
            // SAFETY: posts to our own window.
            unsafe { PostMessageW(Some(hwnd), WM_SHOW_MENU, WPARAM(0), LPARAM(0)) }.is_ok()
        }
        Request::Quit => request_quit(hwnd),
        Request::Capture(mode) => {
            let qpc = stamp;
            with_app(|a| {
                a.capture(
                    Shot {
                        mode,
                        after: After::AsSetting,
                        qpc,
                    },
                    "--capture",
                );
            })
            .is_some()
        }
        Request::Status(path) => with_app(|a| {
            // Written whole and then renamed, so a reader never sees half a file.
            let text = a.status().to_text();
            let tmp = format!("{path}.tmp");
            std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_ok()
        })
        .unwrap_or(false),
        Request::Foreground(_)
        | Request::EditorReady(_)
        | Request::EditorAdmission
        | Request::HotkeyStatus(_) => false, // Handled synchronously in WM_COPYDATA.
        Request::CompletionLowSpace
        | Request::CompletionFailed
        | Request::CompletionNetworkFolder => with_app(|app| {
            if let Some(text) = crate::recording::completion_text(&request) {
                app.completion_notice(text);
            }
        })
        .is_some(),
    }
}

impl Resident {
    /// Show the tray menu at the pointer and do what was chosen.
    ///
    /// The tray menu is the documented exception to "never take focus": a popup menu that does
    /// not belong to the foreground window does not close when the user clicks elsewhere, so
    /// Microsoft's notes for `TrackPopupMenu` require `SetForegroundWindow` on the owner before
    /// it and a posted `WM_NULL` after it. This happens only when the user opened the menu. The
    /// capture itself never does this: the hotkey path below writes one line to the child and
    /// takes no focus at all (rule 2).
    fn show_menu(hwnd: HWND) {
        let Some((mut items, close_ms, recovered, displayed_stop, displayed_toggle, end_offer)) =
            with_app(|a| {
                // "Taken" is whatever the worker last verified as not plainly off.
                let taken = a
                    .profile
                    .as_ref()
                    .is_some_and(|profile| profile.takeover.state != Ok(crate::owned::State::Off));
                let edge = a.record_edge();
                let action = a.recording.action(edge);
                // The Stop item is bound to the take displayed now, not to whatever the
                // recorder holds when the item is chosen.
                let displayed_stop = a.recording.shown_stop(action, edge);
                let displayed_toggle = a.recording.pause_action();
                // Offered only for a known recorder process that is alive and silent.
                let end_offer = a.recording.take().end_offer();
                let mut items = menu::build(&MenuState {
                    recording_toggle: displayed_toggle
                        .as_ref()
                        .map(|(_, _, desired)| desired.clone()),
                    recording_action: action,
                    rows: &a.rows,
                    paused: a.paused,
                    windows_keys_taken: taken,
                    standby: a.standby.word(),
                });
                if !a.profile_settings {
                    items.retain(|item| !matches!(item, Item::Entry { id, .. } if *id == Command::TakeWindowsKeys.id() || *id == Command::GiveWindowsKeysBack.id()));
                }
                if end_offer.is_some() {
                    menu::offer_end_recording(&mut items);
                }
                let recovered = crate::recovery::recent(&a.recovered, a.recording.live_capture());
                (
                    items,
                    a.menu_close_ms,
                    recovered,
                    displayed_stop,
                    displayed_toggle,
                    end_offer,
                )
            })
        else {
            return;
        };
        if !recovered.is_empty() {
            let submenu = Item::Sub {
                text: "Open recovered recording".into(),
                items: recovered
                    .iter()
                    .enumerate()
                    .map(|(index, (_, label))| Item::Entry {
                        id: menu::RECOVERED_MENU_BASE + index as u32,
                        text: label.clone(),
                        enabled: true,
                        checked: false,
                    })
                    .collect(),
            };
            let index = items.iter().position(
                |item| matches!(item, Item::Entry { id, .. } if *id == Command::Open.id()),
            );
            items.insert(index.map_or(0, |index| index + 1), submenu);
        }
        // Read now, from memory: the pin process is not asked and nothing is kept.
        let instance = with_app(|a| a.instance.clone()).flatten();
        let pins = match super::pins::listed(instance.as_deref()) {
            super::pins::Shown::Pins(pins) => pins,
            super::pins::Shown::None => Vec::new(),
            super::pins::Shown::OtherBuild => {
                with_app(|a| a.version_mismatch("the pins"));
                Vec::new()
            }
        };
        crate::pins::insert(&mut items, &pins);
        // SAFETY: a popup menu we build, show and destroy; the app is not borrowed meanwhile,
        // because the menu runs its own message loop.
        let (chosen, shown_ms) = unsafe {
            let Ok(popup) = CreatePopupMenu() else { return };
            fill(popup, &items);
            // The popup runs its own message loop: keep the children and deadlines served.
            let _service = ModalService::start(hwnd);
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            let _ = SetForegroundWindow(hwnd);
            if let Some(ms) = close_ms {
                SetTimer(Some(hwnd), MENU_CLOSE_TIMER, ms, None);
            }
            let opened = now_ms();
            let chosen = TrackPopupMenuEx(
                popup,
                (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RIGHTALIGN)
                    .0,
                at.x,
                at.y,
                hwnd,
                None,
            );
            let shown = now_ms() - opened;
            if close_ms.is_some() {
                let _ = KillTimer(Some(hwnd), MENU_CLOSE_TIMER);
            }
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(popup);
            (chosen.0 as u32, shown)
        };
        let qpc = qpc();
        with_app(|a| {
            a.log
                .line(&format!("menu: shown for {shown_ms} ms, chose {chosen}"))
        });
        if let Some((id, _)) = chosen
            .checked_sub(menu::RECOVERED_MENU_BASE)
            .and_then(|index| recovered.get(index as usize))
        {
            with_app(|a| a.open_recovered(*id));
            return;
        }
        if let Some(order) = crate::pins::chosen(chosen, &pins) {
            super::pins::order(instance.as_deref(), order);
            return;
        }
        let Some(command) = Command::from_id(chosen) else {
            return;
        };
        if command == Command::StopRecording {
            with_app(|a| {
                let Some(shown) = displayed_stop else { return };
                let edge = a.record_edge();
                a.log.line("menu: stop recording");
                a.change_take(|a| a.recording.menu_stop(shown, edge, now_ms()));
            });
            return;
        }
        if command == Command::EndRecording {
            let Some(offered) = end_offer else { return };
            let answer = ask(
                hwnd,
                "The recorder is not responding.\n\nEnd it now? What it recorded so far is kept and \
                 offered for opening when it has been recovered.",
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            );
            if answer == IDYES {
                with_app(|a| a.end_recording(offered));
            }
            return;
        }
        if command == Command::ToggleRecording {
            with_app(|a| {
                a.recording.dispatch_displayed_toggle(
                    displayed_toggle,
                    |session, selection, desired| {
                        if let Some(watcher) = &a.watcher {
                            watcher.set_running(
                                super::recording::Stop { session, selection },
                                desired,
                            );
                        }
                    },
                );
            });
            return;
        }
        let select_after = with_app(|a| a.select_after()).unwrap_or(After::AsSetting);
        if let Some((mode, after)) = command.capture(select_after) {
            with_app(|a| {
                // "Record" was displayed as a start. If a take appeared while the popup was
                // open, the click must not turn into its Stop.
                if command == Command::Record
                    && !matches!(
                        a.recording.action(a.record_edge()),
                        RecordAction::Start | RecordAction::Probe
                    )
                {
                    a.log.line("menu: record ignored; a take is outstanding");
                    return;
                }
                a.capture(Shot { mode, after, qpc }, "menu");
            });
            return;
        }
        match command {
            Command::Settings => {
                with_app(|a| a.start_role(Role::Settings));
            }
            Command::Open => {
                with_app(|a| a.start_role(Role::Main));
            }
            Command::PauseHotkeys => {
                with_app(|a| {
                    if a.paused {
                        a.paused = false;
                        a.log.line("keys: hotkeys resumed");
                        a.register_all("resume from pause");
                    } else {
                        a.unregister_all(true);
                        a.paused = true;
                        a.log.line("keys: hotkeys paused");
                        a.tray(false);
                    }
                });
            }
            Command::TakeWindowsKeys => take_keys(hwnd),
            Command::GiveWindowsKeysBack => give_keys_back(hwnd),
            Command::Quit if !on_request(hwnd, Request::Quit, qpc) => {
                with_app(|a| {
                    a.recording_notice(
                        "Finish the capture, recording or recovery before quitting.",
                    );
                });
            }
            _ => {}
        }
    }
}

/// The log line when an editor is held back by the resident's open message box. The live
/// batch reads it.
const EDITOR_WAITS_FOR_BOX: &str = "editor: waiting for the open message box";

/// The log line for a press of Record. `scripts/live-batch-product-record.ps1` reads it.
fn record_key_line(source: &str, action: RecordAction) -> String {
    format!("{source}: record key: {}", action_word(action))
}

/// The log line for a pick handed to the capture helper. The live batch reads it too.
fn pick_dispatched_line(mode: &str) -> String {
    format!("record: pick dispatched ({mode})")
}

/// The record key's decision, for the log.
fn action_word(action: RecordAction) -> &'static str {
    match action {
        RecordAction::Start => "start",
        RecordAction::Stop { .. } => "stop",
        RecordAction::StopLater => "stop once the take is known",
        RecordAction::Probe => "ask the recorder first",
        RecordAction::Wait => "nothing to do",
    }
}

/// The picker's attempt as the take model holds it.
fn armed(attempt: mdcap_proto::PickerAttempt) -> crate::take::Armed {
    crate::take::Armed {
        key: crate::take::TakeKey {
            session: attempt.session,
            attempt: attempt.attempt,
        },
        process: attempt.process,
        sequence: attempt.sequence,
    }
}

/// Fill a native menu from the model.
unsafe fn fill(menu: HMENU, items: &[Item]) {
    for item in items {
        let r = match item {
            Item::Separator => unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) },
            Item::Entry {
                id,
                text,
                enabled,
                checked,
            } => {
                let mut flags = MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                if *checked {
                    flags |= MF_CHECKED;
                }
                let w = wide(text);
                unsafe { AppendMenuW(menu, flags, *id as usize, PCWSTR(w.as_ptr())) }
            }
            Item::Sub { text, items } => match unsafe { CreatePopupMenu() } {
                Ok(sub) => {
                    unsafe { fill(sub, items) };
                    let w = wide(text);
                    unsafe { AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(w.as_ptr())) }
                }
                Err(e) => Err(e),
            },
        };
        let _ = r;
    }
}

/// A native message box owned by our window; the button pressed.
///
/// While the box is open no editor is admitted (see [`App::editor_free`]): a main window
/// coming to the front would cover a question the user has not answered. The editors wait
/// and are looked at again by the service step, which keeps running inside the box's loop.
fn ask(hwnd: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    struct Open;
    impl Drop for Open {
        fn drop(&mut self) {
            BOXES_OPEN.set(BOXES_OPEN.get().saturating_sub(1));
            BOX_WAIT_LOGGED.set(false);
        }
    }
    let (t, c) = (wide(text), wide("mdcap"));
    let _service = ModalService::start(hwnd);
    BOXES_OPEN.set(BOXES_OPEN.get() + 1);
    let _open = Open;
    // SAFETY: strings outlive the call; the app is not borrowed while the box runs its loop.
    unsafe { MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), style) }
}

/// The menu's "Take the Windows screenshot keys…": explain, and act only on Yes or No.
fn take_keys(hwnd: HWND) {
    // The values as the worker last read them: this thread never reads the registry.
    let Some(now) = with_app(|a| a.profile.as_ref().map(|p| p.takeover_live.clone())).flatten()
    else {
        ask(
            hwnd,
            "The Windows settings are still being checked. Try again in a moment.",
            MB_OK | MB_ICONINFORMATION,
        );
        return;
    };
    let text = takeover::take_text(&now);
    let answer = ask(
        hwnd,
        &text,
        MB_YESNOCANCEL | MB_ICONQUESTION | MB_DEFBUTTON3,
    );
    if answer == IDCANCEL || (answer != IDYES && answer != IDNO) {
        with_app(|a| a.log.line("takeover: cancelled"));
        return;
    }
    send_decision(hwnd, true, answer == IDYES);
}

/// Hand the user's answer to the worker. Its result is shown by [`show_decided`].
fn send_decision(hwnd: HWND, enabled: bool, restart: bool) {
    let sent = with_app(|a| {
        a.windows
            .as_ref()
            .is_some_and(|worker| worker.decide(super::settings::Which::Takeover, enabled, restart))
    })
    .unwrap_or(false);
    if !sent {
        ask(
            hwnd,
            "Not done: the Windows settings are not available in this mdcap.",
            MB_OK | MB_ICONWARNING,
        );
        return;
    }
    // The job stays queued behind the call that hangs and runs once it returns.
    if with_app(|a| a.windows_stuck).unwrap_or(false) {
        with_app(|a| {
            a.log
                .line("Windows settings: a decision waits for Windows to answer")
        });
        ask(
            hwnd,
            "Windows isn't answering. The change will be made once it does.",
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// The menu's "Give the Windows keys back…".
fn give_keys_back(hwnd: HWND) {
    // What giving back restores, from the journal the worker last read.
    if with_app(|a| a.profile.is_none()).unwrap_or(true) {
        ask(
            hwnd,
            "The Windows settings are still being checked. Try again in a moment.",
            MB_OK | MB_ICONINFORMATION,
        );
        return;
    }
    let saved: Vec<takeover::Saved> = with_app(|a| {
        a.profile.as_ref().map(|profile| {
            profile
                .takeover
                .journal
                .iter()
                .filter(|entry| entry.step != crate::owned::Step::Restored)
                .map(|entry| takeover::Saved {
                    key: entry.key.clone(),
                    value: entry.value.clone(),
                    old: entry.original.clone(),
                })
                .collect()
        })
    })
    .flatten()
    .unwrap_or_default();
    if saved.is_empty() {
        ask(
            hwnd,
            &format!(
                "mdcap has no record of values to put back. To undo by hand:\n{}",
                takeover::manual_undo()
            ),
            MB_OK | MB_ICONWARNING,
        );
        return;
    }
    let answer = ask(
        hwnd,
        &format!(
            "{}\n\nA value that was changed since mdcap set it is left as it is.",
            takeover::give_back_text(&saved)
        ),
        MB_YESNOCANCEL | MB_ICONQUESTION | MB_DEFBUTTON3,
    );
    if answer != IDYES && answer != IDNO {
        with_app(|a| a.log.line("restore: cancelled"));
        return;
    }
    send_decision(hwnd, false, answer == IDYES);
}

/// Show the worker's answer to a tray command, once no other box of ours is open.
fn show_decided(hwnd: HWND) {
    if BOXES_OPEN.get() != 0 {
        return;
    }
    let Some((what, result, explorer)) = with_app(|a| a.decided.take()).flatten() else {
        return;
    };
    finish_registry(hwnd, what, result, explorer);
}

fn finish_registry(
    hwnd: HWND,
    what: &str,
    result: Result<Vec<String>, String>,
    explorer: Option<Result<(), String>>,
) {
    let mut text = match &result {
        Ok(lines) if lines.is_empty() => String::from("Nothing had to be changed."),
        Ok(lines) => lines.join("\n"),
        Err(e) => format!("Not done:\n{e}"),
    };
    with_app(|a| a.log.line(&format!("{what}: {}", text.replace('\n', "; "))));
    if let Some(restarted) = explorer {
        match restarted {
            Ok(()) => text.push_str("\n\nExplorer was restarted."),
            Err(e) => text.push_str(&format!("\n\nExplorer could not be restarted: {e}. Restart it in Task Manager, or sign out and in.")),
        }
        with_app(|a| {
            a.log
                .line(&format!("{what}: explorer restart requested by the user"))
        });
    } else if result.is_ok() {
        text.push_str("\n\nRestart Explorer (Task Manager > Windows Explorer > Restart) or sign out and in for this to take effect.");
    }
    ask(
        hwnd,
        &text,
        MB_OK
            | if result.is_ok() {
                MB_ICONINFORMATION
            } else {
                MB_ICONWARNING
            },
    );
    // The keys follow the worker's next verified report (`poll_windows`).
}

fn recorder_stopped(instance: Option<&str>) -> bool {
    use mdcap_recorder_ipc::{recorder_exists, recorder_names};
    recorder_names(instance)
        .and_then(|(mutex, _)| recorder_exists(&mutex))
        .is_ok_and(|exists| !exists)
}

fn request_quit(hwnd: HWND) -> bool {
    if !begin_quit() {
        return false;
    }
    if !with_app(App::prepare_quit).unwrap_or(false) {
        QUITTING.set(false);
        return false;
    }
    with_app(|a| {
        if let Some(watcher) = &a.watcher {
            watcher.shutdown();
        }
    });
    // SAFETY: called on the thread that owns the resident window.
    unsafe { DestroyWindow(hwnd) }.is_ok()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // The counter is read first of all, so a hotkey's time does not include our own work.
    let stamp = qpc();
    let handled = matches!(
        msg,
        WM_HOTKEY
            | WM_TRAY
            | WM_POWERBROADCAST
            | WM_WTSSESSION_CHANGE
            | WM_SHOW_MENU
            | WM_SERVE
            | WM_RECORDING
            | WM_CLOSE
            | WM_DPICHANGED
            | WM_VERSION_MISMATCH
    ) || (msg == WM_TIMER && matches!(wp.0, RECORDING_TIMER | HELD_BALLOON_TIMER))
        || (msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Relaxed));
    if handled && !app_free() {
        // A message sent to us while the app is busy inside a system call: handle it shortly.
        // SAFETY: posts to our own window.
        unsafe {
            let _ = PostMessageW(Some(hwnd), msg, wp, lp);
        }
        return LRESULT(if msg == WM_POWERBROADCAST { 1 } else { 0 });
    }
    match msg {
        WM_HOTKEY => {
            with_app(|a| {
                let id = wp.0 as i32;
                match a.hotkey_ids.iter().position(|&hotkey| hotkey == id) {
                    Some(i) => {
                        let state = &a.rows[i];
                        let (mods, vk) = keys::hotkey_numbers(&state.row.key);
                        let event = lp.0 as u32;
                        if !matches!(state.held, Held::Yes)
                            || event >> 16 != vk
                            || event & 0xF != mods & 0xF
                        {
                            return;
                        }
                        let row = state.row.clone();
                        // Sent first; the log line only after (and only queued).
                        a.capture(
                            Shot {
                                mode: row.mode,
                                after: row.after,
                                qpc: stamp,
                            },
                            "hotkey",
                        );
                        a.log.line(&format!("hotkey: {}", row.key.to_text()));
                    }
                    None => a.log.line(&format!("hotkey: unknown id {id}")),
                }
            });
            LRESULT(0)
        }
        WM_TRAY => {
            let event = (lp.0 & 0xFFFF) as u32;
            match event {
                NIN_SELECT | NIN_KEYSELECT => {
                    with_app(|a| {
                        let row = keys::first_select(&a.rows).cloned();
                        let (mode, after) = row
                            .map(|r| (r.mode, r.after))
                            .unwrap_or((mdcap_model::keytable::Mode::Select, After::AsSetting));
                        a.capture(
                            Shot {
                                mode,
                                after,
                                qpc: stamp,
                            },
                            "tray click",
                        );
                    });
                }
                WM_CONTEXTMENU => Resident::show_menu(hwnd),
                NIN_BALLOONSHOW | NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT | NIN_BALLOONUSERCLICK => {
                    with_app(|a| a.balloon_event(event));
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_RECORDING => {
            // The picker's lines first: they name the attempt a snapshot is then matched to.
            with_app(|a| {
                a.poll_children();
                a.recorder_events();
            });
            LRESULT(0)
        }
        WM_TIMER if wp.0 == HELD_BALLOON_TIMER => {
            // SAFETY: the timer is ours; presenting re-arms it while a notice is still held.
            let _ = unsafe { KillTimer(Some(hwnd), HELD_BALLOON_TIMER) };
            with_app(|a| a.present_balloon());
            LRESULT(0)
        }
        WM_TIMER if wp.0 == RECORDING_TIMER => {
            with_app(|a| {
                if a.recording.refresh_tip(now_ms()) {
                    a.recording_tip();
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wp.0 == SERVICE_TIMER => {
            // A no-op when the app is borrowed: the handler that holds it returns to a loop
            // that serves.
            service();
            LRESULT(0)
        }
        WM_VERSION_MISMATCH => {
            with_app(|a| a.version_mismatch("a request from another build of mdcap-app"));
            LRESULT(0)
        }
        WM_SERVE => {
            while let Some((r, at)) = REQUESTS.with(|q| q.borrow_mut().pop_front()) {
                // Status requests are polled by tests and are not events worth a line.
                if !matches!(r, Request::Status(_)) {
                    with_app(|a| {
                        a.log
                            .line(&format!("request: {}", r.encode().replace('\t', " ")))
                    });
                }
                on_request(hwnd, r, at);
            }
            service();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xFFFF) as u32;
            with_app(|a| a.dpi_changed(dpi));
            LRESULT(0)
        }
        WM_SHOW_MENU => {
            Resident::show_menu(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == MENU_CLOSE_TIMER => {
            // SAFETY: closes the menu this thread shows; the timer is ours.
            unsafe {
                let _ = KillTimer(Some(hwnd), MENU_CLOSE_TIMER);
                let _ = EndMenu();
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            // SAFETY: the system copies the sender's data into our process for this call.
            let request = unsafe {
                let data = &*(lp.0 as *const COPYDATASTRUCT);
                if data.dwData != super::single::MAGIC || data.lpData.is_null() {
                    crate::args::Decoded::Unknown
                } else {
                    let bytes =
                        std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize);
                    std::str::from_utf8(bytes)
                        .map_or(crate::args::Decoded::Unknown, Request::decode_checked)
                }
            };
            let request = match request {
                crate::args::Decoded::Request(request) => Some(request),
                crate::args::Decoded::Unknown => None,
                // The app executable is a different build. Say so instead of guessing.
                crate::args::Decoded::VersionMismatch => {
                    // SAFETY: posts to our own window.
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_VERSION_MISMATCH, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(crate::args::reply::VERSION_MISMATCH as isize);
                }
            };
            // The foreground check uses the same admission decision as completion.
            // PID zero is internal and asks for a result without registering a waiter.
            let request = match request {
                Some(Request::EditorAdmission) if QUITTING.get() => {
                    return LRESULT(crate::args::reply::BUSY as isize);
                }
                Some(Request::EditorAdmission) => Some(Request::EditorReady(0)),
                request => request,
            };
            let asks = matches!(request, Some(Request::EditorReady(0)));
            // Accepted now, served from the queue when the resident is free: a request that
            // arrives during a nested wait is never refused for it.
            let ok = match request {
                Some(Request::HotkeyStatus(row)) => with_app(|app| {
                    app.rows
                        .iter()
                        .find(|state| state.row.to_text() == row)
                        .map_or(0, |state| match &state.held {
                            Held::Yes => 1,
                            Held::Paused => 2,
                            Held::Refused(detail) => detail
                                .split_whitespace()
                                .next()
                                .and_then(|code| {
                                    u32::from_str_radix(code.trim_start_matches("0x"), 16).ok()
                                })
                                .map_or(4, |code| code as usize),
                            _ => 4,
                        })
                })
                .unwrap_or(0),
                // Answered at once: the editor waits, suspended, until this returns, so the
                // right to come to the front is handed on before its window exists.
                Some(Request::Foreground(pid)) => usize::from(APP_IMAGE.with(|image| {
                    image
                        .borrow()
                        .as_deref()
                        .is_some_and(|expected| super::single::allow_app_foreground(pid, expected))
                })),
                Some(Request::EditorReady(pid)) => {
                    // `None` when a handler further up the stack holds the app (this message
                    // was sent, not posted, into one of its system calls). That is never
                    // permission: the waiter is registered and looked at again once the
                    // handler has returned.
                    let ready = with_app(|a| a.editor_question());
                    if ready.is_none() {
                        // SAFETY: posts to our own window.
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_SERVE, WPARAM(0), LPARAM(0));
                        }
                    }
                    let answer = editor_reply(ready, || {
                        // The admission query registers nothing: its sender asks again.
                        if pid == 0 {
                            return true;
                        }
                        match mdcap_recorder_ipc::Signal::named(&format!(
                            "Local\\mdcap-editor-ready-{pid}"
                        )) {
                            Ok(signal) => {
                                EDITOR_WAITERS.with(|waiters| waiters.borrow_mut().push(signal));
                                true
                            }
                            Err(_) => false,
                        }
                    });
                    let counts = || with_app(|a| a.standby.counting(now_ms())).unwrap_or(false);
                    if asks {
                        with_countdown(answer, counts)
                    } else {
                        answer
                    }
                }
                Some(Request::Quit) => usize::from(on_request(hwnd, Request::Quit, stamp)),
                Some(r) if admits(&r) => {
                    REQUESTS.with(|q| q.borrow_mut().push_back((r, stamp)));
                    // SAFETY: posts to our own window.
                    let posted =
                        unsafe { PostMessageW(Some(hwnd), WM_SERVE, WPARAM(0), LPARAM(0)) }.is_ok();
                    if !posted {
                        REQUESTS.with_borrow_mut(|q| q.pop_back());
                    }
                    usize::from(posted)
                }
                _ => 0,
            };
            LRESULT(ok as isize)
        }
        WM_POWERBROADCAST => {
            match wp.0 as u32 {
                PBT_APMSUSPEND => {
                    // A countdown would run out during the sleep: the picture would be of
                    // whatever is there on waking, and its missed deadline a failure.
                    with_app(|a| {
                        a.log.line("power: suspend");
                        a.feed(Event::Suspend);
                    });
                }
                PBT_APMRESUMESUSPEND => {
                    with_app(|a| a.log.line("power: resume (user present)"));
                }
                PBT_APMRESUMEAUTOMATIC => {
                    with_app(|a| {
                        a.log.line("power: resume");
                        a.recheck("resume", false);
                    });
                }
                _ => {}
            }
            LRESULT(1)
        }
        WM_WTSSESSION_CHANGE => {
            let what = wp.0 as u32;
            with_app(|a| match what {
                WTS_SESSION_LOCK => a.log.line("session: lock"),
                WTS_SESSION_UNLOCK => {
                    a.log.line("session: unlock");
                    a.recheck("unlock", false);
                }
                other => a.log.line(&format!("session: event {other}")),
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            request_quit(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            with_app(|a| {
                a.unregister_all(false);
                let data = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: 1,
                    ..Default::default()
                };
                // SAFETY: removes our icon and our session registration.
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                    let _ = WTSUnRegisterSessionNotification(hwnd);
                }
            });
            // SAFETY: ends this thread's loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            with_app(|a| {
                a.log
                    .line("notification: TaskbarCreated (Explorer started again)");
                a.recheck("TaskbarCreated", true);
            });
            LRESULT(0)
        }
        // SAFETY: the default handling of everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// What a registration pass does with one row it may ask Windows for.
#[derive(Debug, PartialEq, Eq)]
enum KeyStep {
    /// Leave the row as it is.
    Keep,
    /// Let go of the key and mark it paused.
    Release,
    /// Ask Windows for it (again).
    Register,
}

/// The Windows capture keys are held only while the takeover is verified; a pass made because
/// the settings changed leaves a key that is already held alone.
fn key_step(held: &Held, capture_key: bool, capture_keys: bool, why: &str) -> KeyStep {
    if capture_key && !capture_keys {
        KeyStep::Release
    } else if why == "settings" && matches!(held, Held::Yes) {
        KeyStep::Keep
    } else {
        KeyStep::Register
    }
}

/// Whether the Windows capture keys are held after a settings pass. A pass that could not read
/// the registry leaves them as they are.
fn capture_keys_after(takeover: &super::settings::SetReport, now: bool) -> bool {
    if takeover.state.is_ok() {
        takeover.holds_keys()
    } else {
        now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Launch the test runner as a headless stand-in. The job cleans it up on a test failure.
    fn standby_fixture(job: &Job, fixture: &str) -> Child {
        Child::start_recovery(
            &std::env::current_exe().unwrap(),
            job,
            &[
                "--ignored",
                "--exact",
                &format!("sys::resident::tests::{fixture}"),
            ],
        )
        .unwrap()
    }

    fn sleeping_child(job: &Job) -> Child {
        standby_fixture(job, "quit_stdin_fixture")
    }

    #[test]
    #[ignore = "subprocess fixture started by the shutdown tests"]
    fn quit_stdin_fixture() {
        use std::io::Read;
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
    }

    #[test]
    #[ignore = "subprocess fixture started by the shutdown tests"]
    fn unresponsive_standby_fixture() {
        loop {
            std::thread::park();
        }
    }

    #[test]
    #[ignore = "subprocess fixture started by the shutdown tests"]
    fn counting_fixture() {
        use std::io::Write;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(ToChild::decode(&line), Ok(ToChild::Cancel));
        // Past the test harness, which keeps what `print` writes to itself and may have
        // begun a line of its own.
        let mut out = std::io::stdout();
        write!(out, "\n{}", FromChild::record_cancelled().encode()).unwrap();
        out.flush().unwrap();
    }

    /// A machine whose child was just sent a delayed capture.
    fn counting_standby(seconds: u32) -> App {
        let mut app = ready_standby();
        app.standby.step(
            Event::Hotkey(Shot {
                mode: Mode::SelectAfterDelay(seconds),
                after: After::AsSetting,
                qpc: 0,
            }),
            now_ms(),
        );
        app
    }

    #[test]
    fn quit_cancels_a_countdown_and_waits_for_its_child() {
        let mut app = counting_standby(600);
        assert!(app.child(1).unwrap().close_and_wait(5_000));
        app.children.clear();
        let mut child = standby_fixture(&app.job, "counting_fixture");
        child.read();
        app.children.push((1, child));
        assert!(app.prepare_quit());
        assert!(app.child(1).is_none());
        assert_eq!(app.standby.word(), "quitting");
        // It ended like a finished capture: said to be over, and not a failure.
        assert_eq!(app.standby.captures(), 1);
        assert!(!app.standby.warned());
    }

    #[test]
    fn quit_leaves_a_countdown_alone_when_something_else_refuses_it() {
        let mut app = counting_standby(600);
        let recovery = sleeping_child(&app.job);
        app.recovery.track_test_worker(recovery);
        assert!(!app.prepare_quit());
        assert!(app.standby.counting(now_ms()));
        assert!(!app.child(1).unwrap().has_exited());
    }

    #[test]
    fn the_main_window_may_open_during_a_countdown_and_not_during_the_capture() {
        let mut app = counting_standby(600);
        app.instance = Some(format!("editor-countdown-{}", std::process::id()));
        assert!(app.standby.capture_pending());
        assert!(app.editor_free());
        let answer = |app: &App| {
            let answer = editor_reply(Some(app.editor_free()), || true);
            with_countdown(answer, || app.standby.counting(now_ms()))
        };
        assert_eq!(answer(&app), crate::args::reply::COUNTING);
        // Record still waits for the delayed capture.
        assert!(app.record_edge().standby_busy);
        app.standby.step(
            Event::Visible {
                child: 1,
                pixels_ms: 1,
                visible_ms: 2,
            },
            now_ms(),
        );
        assert!(!app.editor_free());
        assert_eq!(answer(&app), crate::args::reply::BUSY);
    }

    fn ready_standby() -> App {
        let job = std::sync::Arc::new(Job::new().unwrap());
        let mut standby = Standby::new();
        assert!(matches!(
            standby.step(Event::Begin, 0).as_slice(),
            [Action::Start(1)]
        ));
        assert!(standby.step(Event::Ready(1), 1).is_empty());
        App {
            hwnd: HWND::default(),
            log: Log::new(PathBuf::from("unused-quit-test.log")),
            rows: Vec::new(),
            hotkey_ids: Vec::new(),
            settings: Default::default(),
            settings_sub: Default::default(),
            external_keys: false,
            profile_settings: false,
            settings_loaded: false,
            settings_present: false,
            settings_warning: false,
            windows: None,
            profile: None,
            windows_said: String::new(),
            windows_attention: None,
            windows_stuck: false,
            capture_keys: true,
            decided: None,
            next_hotkey: 1,
            paused: false,
            standby,
            children: vec![(1, sleeping_child(&job))],
            job,
            dpi: 96,
            app: PathBuf::new(),
            icons: Icons {
                normal: HICON::default(),
                warning: HICON::default(),
                recording: HICON::default(),
            },
            icon_added: false,
            menu_close_ms: None,
            recording: crate::recording::RecordingView::default(),
            record_probe_at: None,
            recontact_at: 0,
            watcher: None,
            instance: Some("quit-tests".into()),
            recovery: StartupRecovery::new(Some("quit-test".into()), None),
            recovered: Vec::new(),
            pending_editors: VecDeque::new(),
            next_editor_at: 0,
            ending: None,
            recovery_due: false,
            cleanup: super::super::cleanup::Cleanup::new(None, None),
            update: super::super::update::UpdateCheck::default(),
            balloons: Balloons::default(),
            version_noticed: false,
            editor_block_noticed: false,
        }
    }

    /// The tray takes the capture keys only from a verified takeover, and keeps what it holds
    /// when a pass could not read the registry.
    #[test]
    fn a_settings_pass_moves_the_capture_keys_only_on_a_verified_state() {
        use crate::owned::State;
        let report = |decision, state| super::super::settings::SetReport {
            decision,
            undecided: None,
            state,
            changed: Vec::new(),
            journal: Vec::new(),
        };
        for now in [false, true] {
            assert!(capture_keys_after(&report(Some(true), Ok(State::On)), now));
            assert!(!capture_keys_after(
                &report(Some(false), Ok(State::On)),
                now
            ));
            assert!(!capture_keys_after(
                &report(Some(true), Ok(State::Off)),
                now
            ));
            assert!(!capture_keys_after(
                &report(Some(true), Ok(State::Unfinished)),
                now
            ));
            assert_eq!(
                capture_keys_after(&report(Some(true), Err("busy".into())), now),
                now
            );
        }
    }

    /// A capture key is let go of while the takeover is not verified, whatever the pass; other
    /// keys are asked for again except by a settings pass that finds them held.
    #[test]
    fn a_registration_pass_lets_go_of_the_capture_keys_while_windows_holds_them() {
        for why in ["start", "settings", "resume from pause"] {
            for held in [Held::Yes, Held::Paused, Held::Unknown] {
                assert_eq!(key_step(&held, true, false, why), KeyStep::Release);
            }
        }
        assert_eq!(
            key_step(&Held::Paused, true, true, "settings"),
            KeyStep::Register
        );
        assert_eq!(key_step(&Held::Yes, true, true, "settings"), KeyStep::Keep);
        assert_eq!(
            key_step(&Held::Yes, false, false, "settings"),
            KeyStep::Keep
        );
        assert_eq!(
            key_step(&Held::Yes, false, false, "start"),
            KeyStep::Register
        );
        assert_eq!(
            key_step(&Held::Refused("taken".into()), false, true, "settings"),
            KeyStep::Register
        );
    }

    #[test]
    fn idle_quit_reaps_the_sleeping_standby_without_a_replacement() {
        let mut app = ready_standby();
        assert!(!app.child(1).unwrap().has_exited());
        assert!(app.prepare_quit());
        assert!(app.child(1).unwrap().has_exited());
        app.poll_children();
        assert!(app.children.is_empty());
        assert_eq!(app.standby.word(), "quitting");
        assert_eq!(app.standby.failures(), 0);
    }

    /// A child of an earlier capture that only shows what went wrong holds up neither a quit nor
    /// the library's cleanup; one that is still used holds up both.
    #[test]
    fn a_notice_left_on_the_screen_does_not_hold_up_a_quit() {
        use mdcap_proto::Stay;
        let mut app = ready_standby();
        app.instance = Some(format!("notice-quit-{}", std::process::id()));
        for event in [
            Event::Hotkey(Shot {
                mode: Mode::Select,
                after: After::AsSetting,
                qpc: 0,
            }),
            Event::Failed(1, "the disk is full".into()),
            Event::Ready(2),
            Event::Staying(1, Stay::InUse),
        ] {
            app.standby.step(event, now_ms());
        }
        let next = sleeping_child(&app.job);
        app.children.push((2, next));
        assert!(app.editor_free(), "the main window may come back");
        assert!(!app.library_idle());
        assert!(!app.prepare_quit());
        assert!(!app.child(1).unwrap().has_exited());

        app.standby.step(Event::Staying(1, Stay::Notice), now_ms());
        assert!(app.library_idle());
        assert!(app.prepare_quit());
        assert!(app.child(1).is_none());
        assert_eq!(app.standby.failures(), 0);
    }

    #[test]
    fn quit_keeps_an_active_helper_but_terminates_an_unresponsive_idle_standby() {
        let mut app = ready_standby();
        assert!(app.child(1).unwrap().close_and_wait(5_000));
        app.children.clear();
        app.children
            .push((1, standby_fixture(&app.job, "unresponsive_standby_fixture")));
        let ready = app.standby.clone();
        app.standby.step(
            Event::Hotkey(Shot {
                mode: mdcap_model::keytable::Mode::Select,
                after: After::AsSetting,
                qpc: 0,
            }),
            2,
        );
        assert!(!app.prepare_quit());
        assert!(!app.child(1).unwrap().has_exited());
        app.standby = ready;

        assert!(app.prepare_quit());
        assert_eq!(app.child(1).unwrap().exit_code(), 1);
        app.poll_children();
        assert!(app.children.is_empty());
        assert_eq!(app.standby.failures(), 0);
    }

    #[test]
    fn quit_refuses_running_recovery_but_reaps_finished_recovery() {
        use crate::sys::Owned;
        use windows::Win32::{
            Foundation::WAIT_OBJECT_0,
            System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        };

        let mut app = ready_standby();
        let recovery = sleeping_child(&app.job);
        // Keep a separate process reference even after startup recovery drops its handle.
        let process =
            Owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, recovery.pid) }.unwrap());
        app.recovery.track_test_worker(recovery);
        assert!(!app.prepare_quit());
        assert_eq!(app.standby.word(), "ready");
        app.recovery.acknowledge().unwrap();
        // SAFETY: the test owns this process handle.
        assert_eq!(
            unsafe { WaitForSingleObject(process.raw(), 5_000) },
            WAIT_OBJECT_0
        );
        // No intervening resident loop turn was needed to reap the recovery worker.
        assert!(app.prepare_quit());
        assert!(!app.recovery.running());
        assert_eq!(app.standby.failures(), 0);
    }

    #[test]
    fn refused_quit_leaves_the_same_standby_ready_and_usable() {
        let mut app = ready_standby();
        let pid = app.child(1).unwrap().pid;
        // Like a recorder whose breakaway failed: in the job, but outside the
        // resident's tracked standby and recovery roles.
        let _inherited = sleeping_child(&app.job);
        assert!(!app.prepare_quit());
        app.poll_children();
        assert_eq!(app.standby.word(), "ready");
        assert_eq!(app.standby.failures(), 0);
        assert_eq!(app.children.len(), 1);
        let child = app.child(1).unwrap();
        assert_eq!(child.pid, pid);
        assert!(!child.has_exited());
        child.write("rem standby still accepts input\r\n").unwrap();
    }

    #[test]
    fn lost_recorder_status_still_blocks_quit_while_the_recorder_holds_its_singleton() {
        use mdcap_recorder_ipc::{claim_recorder, recorder_names};

        let mut app = ready_standby();
        app.instance = Some(format!("quit-detached-recorder-{}", std::process::id()));
        let (name, _) = recorder_names(app.instance.as_deref()).unwrap();
        let recorder = claim_recorder(&name).unwrap().unwrap();
        app.recording.contact_lost();
        assert!(!app.recording.active());
        assert!(!app.prepare_quit());
        assert_eq!(app.standby.word(), "ready");
        drop(recorder);
        assert!(app.prepare_quit());
    }

    fn record_shot() -> Shot {
        Shot {
            mode: Mode::Record,
            after: After::AsSetting,
            qpc: 0,
        }
    }

    #[test]
    fn an_editor_is_free_exactly_when_record_would_start() {
        let mut app = ready_standby();
        app.instance = Some(format!("editor-free-{}", std::process::id()));
        assert!(app.editor_free());
        // A request waiting to be served.
        REQUESTS.with_borrow_mut(|queue| queue.push_back((Request::Menu, 0)));
        assert!(!app.editor_free());
        REQUESTS.with_borrow_mut(VecDeque::clear);
        // A recorder process the resident has no snapshot of.
        let (name, _) = mdcap_recorder_ipc::recorder_names(app.instance.as_deref()).unwrap();
        let recorder = mdcap_recorder_ipc::claim_recorder(&name).unwrap().unwrap();
        assert!(!app.editor_free());
        drop(recorder);
        assert!(app.editor_free());
        // A capture between its key and its done.
        app.standby.step(
            Event::Hotkey(Shot {
                mode: Mode::Select,
                after: After::AsSetting,
                qpc: 0,
            }),
            2,
        );
        assert!(!app.editor_free());
    }

    #[test]
    fn an_editor_blocked_by_a_silent_recorder_asks_after_it_and_tells_the_user_once() {
        let mut app = ready_standby();
        app.instance = Some(format!("editor-silent-{}", std::process::id()));
        let (name, _) = mdcap_recorder_ipc::recorder_names(app.instance.as_deref()).unwrap();
        let recorder = mdcap_recorder_ipc::claim_recorder(&name).unwrap().unwrap();
        // The first question starts the rediscovery clock; nothing is said yet.
        assert!(!app.editor_question());
        assert!(app.recontact_at > 0);
        assert!(!app.editor_block_noticed);
        // Still silent after a whole rediscovery interval: one notice, never repeated.
        app.recontact_at = 1;
        assert!(!app.editor_question());
        assert!(app.editor_block_noticed);
        app.recontact_at = 1;
        assert!(!app.editor_question());
        // The recorder goes away: the editor is free, and a later block may notify again.
        drop(recorder);
        assert!(app.editor_question());
        assert!(!app.editor_block_noticed);
    }

    #[test]
    fn the_service_timer_outlives_a_nested_modal_loop() {
        // The menu opens (start), a message box opens from it (no second start), the box
        // closes (the timer must stay: the menu's loop still holds the thread), the menu
        // closes (stop).
        let depth = Cell::new(0);
        assert!(modal_enter(&depth));
        assert!(!modal_enter(&depth));
        assert!(
            !modal_leave(&depth),
            "the inner loop's end stopped the outer loop's timer"
        );
        assert!(modal_leave(&depth));
        // And again from rest, with three levels.
        assert!(modal_enter(&depth));
        assert!(!modal_enter(&depth));
        assert!(!modal_enter(&depth));
        assert!(!modal_leave(&depth));
        assert!(!modal_leave(&depth));
        assert!(modal_leave(&depth));
        assert_eq!(depth.get(), 0);
    }

    #[test]
    fn a_queued_edit_is_not_lost_when_another_editor_is_asked_for() {
        let edit = Role::Editor("00000000000000000001-0000000000000000".into());
        let recovered = Role::LibraryEditor(
            "00000000000000000002-0000000000000000".into(),
            PathBuf::from("library"),
        );
        let mut pending = VecDeque::new();
        queue_editor(&mut pending, edit.clone());
        queue_editor(&mut pending, recovered.clone());
        assert_eq!(pending, [edit.clone(), recovered.clone()]);
        // A plain Open adds nothing while a capture is asked for, and is dropped by one.
        queue_editor(&mut pending, Role::Main);
        assert_eq!(pending.len(), 2);
        let mut only_main = VecDeque::new();
        queue_editor(&mut only_main, Role::Main);
        queue_editor(&mut only_main, Role::Main);
        assert_eq!(only_main, [Role::Main]);
        queue_editor(&mut only_main, edit.clone());
        assert_eq!(only_main.len(), 1);
        assert_eq!(only_main.front(), Some(&edit));
        // Asking for the same capture again moves it to the back: it is the one left selected.
        queue_editor(&mut pending, edit.clone());
        assert_eq!(pending, [recovered, edit]);
    }

    #[test]
    fn queued_editors_start_one_at_a_time_in_order() {
        let mut app = ready_standby();
        app.instance = Some(format!("editor-queue-{}", std::process::id()));
        app.start_role(Role::Editor("a".into()));
        app.start_role(Role::Editor("b".into()));
        assert_eq!(app.pending_editors.len(), 2);
        app.open_pending_editor();
        assert_eq!(app.pending_editors, [Role::Editor("b".into())]);
        // The second waits for its turn, and the loop wakes for it.
        app.open_pending_editor();
        assert_eq!(app.pending_editors.len(), 1);
        assert!(app.deadline().is_some());
        app.next_editor_at = 0;
        app.open_pending_editor();
        assert!(app.pending_editors.is_empty());
    }

    #[test]
    fn ending_a_recorder_needs_the_offer_to_still_stand() {
        use crate::take::{Armed, TakeKey};
        use mdcap_proto::recording::{AttemptId, ProcessIdentity, SessionToken};
        let mut app = ready_standby();
        // A live process to stand for the recorder: the fixture's sleeping child.
        let pid = app.child(1).unwrap().pid;
        let (_, created_at) = mdcap_recorder_ipc::process_identity_of(pid).unwrap();
        let process = ProcessIdentity { pid, created_at };
        let armed = Armed {
            key: TakeKey {
                session: SessionToken(1),
                attempt: AttemptId(1),
            },
            process,
            sequence: 1,
        };
        // The offer is for this identity, but the process is not the configured app
        // executable: nothing is ended, even with the right pid and creation time.
        let edge = app.record_edge();
        app.recording.press(record_shot(), edge, 0);
        app.recording.take_mut().picker_sent(7);
        app.recording.take_mut().picker_armed(7, armed);
        app.recording.take_mut().picker_accepting(7, armed);
        app.recording.take_mut().suspect(0);
        app.recording
            .take_mut()
            .tick(crate::take::UNRESPONSIVE_GRACE_MS, true, false);
        for wrong in [
            PathBuf::new(),
            PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join("cmd.exe"),
        ] {
            app.app = wrong;
            app.end_recording(process);
            assert!(app.ending.is_none());
            assert!(!app.child(1).unwrap().has_exited());
        }
        app.app = std::env::current_exe().unwrap();
        *app.recording.take_mut() = Take::Idle;
        app.recording.press(record_shot(), edge, 0);
        app.recording.take_mut().picker_sent(7);
        app.recording.take_mut().picker_armed(7, armed);
        app.recording.take_mut().picker_accepting(7, armed);
        // The take is live and answering: nothing is offered and nothing is ended.
        assert_eq!(app.recording.take().end_offer(), None);
        app.end_recording(process);
        assert!(app.ending.is_none());
        assert!(!app.child(1).unwrap().has_exited());
        // Marked unresponsive, the offer is for that identity only.
        assert!(app.recording.take_mut().suspect(0));
        assert_eq!(app.recording.take().end_offer(), None);
        app.recording
            .take_mut()
            .tick(crate::take::UNRESPONSIVE_GRACE_MS, true, false);
        assert_eq!(app.recording.take().end_offer(), Some(process));
        app.end_recording(ProcessIdentity {
            pid,
            created_at: created_at + 1,
        });
        assert!(app.ending.is_none());
        assert!(!app.child(1).unwrap().has_exited());
        app.end_recording(process);
        assert_eq!(app.ending, Some(process));
        assert!(app.child(1).unwrap().close_and_wait(5_000));
    }

    #[test]
    fn recovery_for_an_ended_recorder_waits_out_a_run_in_flight() {
        let mut app = ready_standby();
        app.recovery = StartupRecovery::new(None, None);
        // A recovery run is under way when the ended recorder is found gone.
        let worker = sleeping_child(&app.job);
        app.recovery.track_test_worker(worker);
        app.recovery_due = true;
        app.recover_ended();
        assert!(app.recovery_due, "the promised recovery was dropped");
        // Service steps while it runs change nothing.
        app.poll_recovery();
        assert!(app.recovery_due);
        // The run ends (its input closes, it exits); the next step arms and starts ours.
        app.recovery.acknowledge().unwrap();
        let deadline = now_ms() + 5_000;
        while app.recovery_due {
            assert!(
                now_ms() < deadline,
                "recovery was never run for the ended recorder"
            );
            app.poll_recovery();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.recovery.running());
    }

    /// A take that ended owes a cleanup pass, whatever ended it (low disk space included), and
    /// the pass waits for the recorder to leave without a deadline of its own.
    #[test]
    fn a_pass_after_a_recording_waits_for_the_recorder_to_leave() {
        let mut app = ready_standby();
        app.instance = Some(format!("clean-after-take-{}", std::process::id()));
        // A program that ends by itself once its input is closed.
        app.app = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32\\cmd.exe");
        let (name, _) = mdcap_recorder_ipc::recorder_names(app.instance.as_deref()).unwrap();
        let end_take = |app: &mut App| {
            *app.recording.take_mut() = Take::Live {
                key: None,
                process: None,
                floor: None,
                stop: None,
                unresponsive: false,
                suspect: None,
            };
            app.step_cleanup();
            assert!(!app.cleanup.running(), "a pass started beside a take");
            app.change_take(|a| {
                *a.recording.take_mut() = Take::Idle;
                Vec::new()
            });
        };
        // Not decided on: the end of a take starts nothing.
        app.cleanup.due.decide(false);
        end_take(&mut app);
        app.step_cleanup();
        assert!(!app.cleanup.running());

        app.cleanup.due.decide(true);
        let recorder = mdcap_recorder_ipc::claim_recorder(&name).unwrap().unwrap();
        let identity = mdcap_recorder_ipc::publish_recorder_identity(&name).unwrap();
        end_take(&mut app);
        assert_eq!(app.deadline(), None, "the wait costs no wakeup");
        app.step_cleanup();
        assert!(!app.cleanup.running());
        assert_eq!(app.cleanup.wait_handles().count(), 1);
        drop((recorder, identity));
        app.step_cleanup();
        assert!(app.cleanup.running());
        // A quit does not wait for the pass.
        assert!(app.prepare_quit());
        assert!(!app.cleanup.running());
    }

    /// The look for a newer release: once, after a yes, and never beside a capture, a picker or
    /// the recovery at start.
    #[test]
    fn the_update_check_waits_its_turn_and_runs_once() {
        let mut app = ready_standby();
        app.app = PathBuf::from("mdcap-nonexistent-update-fixture.exe");
        app.step_update();
        assert!(!app.update.running(), "nobody decided");
        app.update.once.decide(Some(true), true);
        assert!(app.update_can_start());
        let recovery = sleeping_child(&app.job);
        app.recovery.track_test_worker(recovery);
        assert!(!app.update_can_start());
        app.recovery = StartupRecovery::new(Some("quit-test".into()), None);
        assert!(app.update_can_start());
        let picker = sleeping_child(&app.job);
        app.children.push((7, picker));
        assert!(!app.update_can_start());
        app.children.retain(|(id, _)| *id != 7);
        app.step_update();
        assert!(app.update.running());
        let deadline = now_ms() + 20_000;
        while app.update.running() {
            assert!(now_ms() < deadline);
            app.step_update();
        }
        app.update.once.decide(Some(true), true);
        assert!(!app.update_can_start());
    }

    #[test]
    fn a_pass_waits_for_every_child_and_for_recovery() {
        let mut app = ready_standby();
        app.instance = Some(format!("clean-idle-{}", std::process::id()));
        assert!(app.library_idle());
        // A capture between its key and its done.
        let ready = app.standby.clone();
        app.standby.step(
            Event::Hotkey(Shot {
                mode: Mode::Select,
                after: After::AsSetting,
                qpc: 0,
            }),
            2,
        );
        assert!(!app.library_idle());
        app.standby = ready;
        // A child that said done and has not exited.
        let leaving = sleeping_child(&app.job);
        app.children.push((9, leaving));
        assert!(!app.library_idle());
        app.children.pop().unwrap().1.close_and_wait(5_000);
        assert!(app.library_idle());
        let worker = sleeping_child(&app.job);
        app.recovery.track_test_worker(worker);
        app.cleanup.due.decide(true);
        app.poll_recovery();
        assert!(!app.library_idle());
        assert!(!app.cleanup.due.wanted());
        // Its end is what asks for the first pass.
        app.recovery.acknowledge().unwrap();
        let deadline = now_ms() + 5_000;
        while app.recovery.running() {
            assert!(now_ms() < deadline, "the recovery fixture did not end");
            app.poll_recovery();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.cleanup.due.wanted());
        assert!(app.library_idle());
    }

    #[test]
    fn a_silent_recorder_is_identified_by_what_it_published_when_no_pipe_answered() {
        let mut app = ready_standby();
        app.instance = Some(format!("silent-peer-{}", std::process::id()));
        assert_eq!(app.silent_peer(), None);
        let (mutex, _) = mdcap_recorder_ipc::recorder_names(app.instance.as_deref()).unwrap();
        let published = mdcap_recorder_ipc::publish_recorder_identity(&mutex).unwrap();
        let (pid, created_at) = mdcap_recorder_ipc::process_identity().unwrap();
        let me = mdcap_proto::recording::ProcessIdentity { pid, created_at };
        assert_eq!(app.silent_peer(), Some(me));
        // What the watcher reached in this episode comes first, and only while it is alive.
        let gone = mdcap_proto::recording::ProcessIdentity {
            pid,
            created_at: created_at + 1,
        };
        app.recording.attached(gone);
        assert_eq!(app.silent_peer(), Some(me));
        // The episode is over: its peer says nothing about the next one.
        assert_eq!(app.recording.peer(), Some(gone));
        app.recording.episode_over();
        assert_eq!(app.recording.peer(), None);
        drop(published);
        assert_eq!(app.silent_peer(), None);
    }

    #[test]
    fn a_recorder_that_is_exiting_after_closing_its_pipe_is_never_called_unresponsive() {
        use crate::take::{Armed, TakeKey};
        use mdcap_proto::recording::{AttemptId, ProcessIdentity, SessionToken};
        let mut app = ready_standby();
        app.instance = Some(format!("exiting-recorder-{}", std::process::id()));
        // A process to stand for the recorder: alive now, gone before the grace is over.
        let mut recorder = sleeping_child(&app.job);
        let (_, created_at) = mdcap_recorder_ipc::process_identity_of(recorder.pid).unwrap();
        let armed = Armed {
            key: TakeKey {
                session: SessionToken(1),
                attempt: AttemptId(1),
            },
            process: ProcessIdentity {
                pid: recorder.pid,
                created_at,
            },
            sequence: 1,
        };
        let edge = app.record_edge();
        app.recording.press(record_shot(), edge, 0);
        app.recording.take_mut().picker_sent(7);
        app.recording.take_mut().picker_armed(7, armed);
        app.recording.take_mut().picker_accepting(7, armed);
        // Its pipe is closed and a Stop went unanswered: no notice yet, nothing offered.
        app.stop_undelivered();
        assert!(app.recording.take().is_live());
        assert_eq!(app.recording.take().end_offer(), None);
        let deadline = app.recording.take().deadline().expect("the grace");
        // It exits. At the deadline the probe runs first and ends the take: never offered.
        recorder.kill();
        assert!(recorder.close_and_wait(5_000));
        app.tick_recording(deadline);
        assert!(!app.recording.take().outstanding());
        assert_eq!(app.recording.take().end_offer(), None);
    }

    #[test]
    fn the_record_log_lines_are_the_ones_the_live_batch_reads() {
        // scripts/live-batch-product-record.ps1 (Get-ProductRecordStarts) and the fixtures in
        // scripts/live-batch-unit.ps1 depend on this exact text. Change them together.
        assert_eq!(
            record_key_line("menu", RecordAction::Start),
            "menu: record key: start"
        );
        assert_eq!(
            record_key_line("hotkey", RecordAction::Probe),
            "hotkey: record key: ask the recorder first"
        );
        assert_eq!(
            record_key_line("hotkey", RecordAction::StopLater),
            "hotkey: record key: stop once the take is known"
        );
        assert_eq!(
            pick_dispatched_line(&Mode::Record.to_text()),
            "record: pick dispatched (record)"
        );
        assert_eq!(
            pick_dispatched_line(&Mode::RecordLastRegion.to_text()),
            "record: pick dispatched (record-last-region)"
        );
    }

    #[test]
    fn no_editor_is_admitted_while_the_resident_has_a_message_box_open() {
        let mut app = ready_standby();
        app.instance = Some(format!("box-open-{}", std::process::id()));
        assert!(app.editor_question());
        // The box opens (as `ask` counts it): every editor waits, and the log says so once.
        BOXES_OPEN.set(1);
        assert!(!app.editor_free());
        assert!(!app.editor_question());
        assert!(BOX_WAIT_LOGGED.get());
        assert!(!app.editor_question());
        // A queued editor is not started either.
        app.start_role(Role::Editor("a".into()));
        app.open_pending_editor();
        assert_eq!(app.pending_editors.len(), 1);
        // The box closes: the same question is answered yes and the queue drains.
        BOXES_OPEN.set(0);
        BOX_WAIT_LOGGED.set(false);
        assert!(app.editor_question());
        app.open_pending_editor();
        assert!(app.pending_editors.is_empty());
        assert_eq!(
            EDITOR_WAITS_FOR_BOX,
            "editor: waiting for the open message box"
        );
    }

    #[test]
    fn an_unreadable_state_defers_an_editor_instead_of_admitting_it() {
        assert_eq!(editor_reply(Some(false), || true), 2);
        assert_eq!(editor_reply(Some(false), || false), 0);
        // The app is borrowed by a handler further up the stack: never permission. The
        // waiter is registered and looked at again once that handler returns.
        assert_eq!(editor_reply(None, || true), 2);
        assert_eq!(editor_reply(None, || false), 0);
        assert_eq!(
            editor_reply(Some(true), || panic!("ready tray must not register")),
            1
        );
    }

    #[test]
    fn editor_waits_through_done_before_watch_and_exit_updates_the_recording_ui() {
        use crate::recording::Edge;
        use crate::take::{Armed, TakeKey};
        use mdcap_proto::recording::{AttemptId, Phase, ProcessIdentity, Selection, SessionToken};
        let edge = |recorder_exists| Edge {
            standby_busy: false,
            connecting: false,
            recorder_exists,
        };
        let mut view = crate::recording::RecordingView::default();
        let armed = Armed {
            key: TakeKey {
                session: SessionToken(1),
                attempt: AttemptId(1),
            },
            process: ProcessIdentity {
                pid: 4,
                created_at: 9,
            },
            sequence: 1,
        };
        assert_eq!(
            view.press(record_shot(), edge(false), 0),
            vec![Effect::Dispatch(record_shot())]
        );
        view.take_mut().picker_sent(1);
        view.take_mut().picker_armed(1, armed);
        view.take_mut().picker_accepting(1, armed);
        view.take_mut().picker_started(1);
        view.take_mut().standby_idle();
        // Done arrived, the standby is rearmed, the watcher has shown nothing yet: the
        // previous take's editor must still wait.
        assert_ne!(view.action(edge(true)), RecordAction::Start);
        assert!(RecordingUi::read(&view).active);

        let mut status = mdcap_model::recording::Recorder::new(SessionToken(1))
            .status()
            .clone();
        status.sequence = 2;
        status.phase = Phase::Running;
        status.selection = Some(Selection {
            attempt: AttemptId(1),
            generation: 1,
        });
        view.observe(status, Some(armed.process), false, 0);
        let ui = RecordingUi::read(&view);
        assert!(ui.active && ui.timer);
        // The recorder dies with no terminal status. The probe ends the take, and the same
        // comparison that follows a watcher event sees the icon and the timer change.
        assert!(
            view.take_mut()
                .probe(|_| false, || panic!("the process is known"))
        );
        view.recorder_gone();
        assert_eq!(ui.changes(&view), (true, true));
        assert_eq!(view.action(edge(false)), RecordAction::Start);
    }

    #[test]
    fn a_stop_that_waits_in_a_pick_is_served_by_the_loop_deadline_and_becomes_a_notice() {
        let mut app = ready_standby();
        app.instance = Some(format!("stop-deadline-{}", std::process::id()));
        *app.recording.take_mut() = crate::take::Take::Picking {
            picker: Some(1),
            armed: None,
            stop: Some(5),
        };
        // The loop's deadline is the slot's, so the wait ends for it with no message at all.
        assert_eq!(app.deadline(), Some(5));
        app.tick_recording(4);
        assert_eq!(app.recording.take().deadline(), Some(5));
        app.tick_recording(5);
        assert_eq!(app.recording.take().deadline(), None);
        assert!(app.recording.take().outstanding());
    }

    #[test]
    fn a_waiting_editor_keeps_the_loop_on_a_heartbeat() {
        let mut app = ready_standby();
        assert_eq!(app.deadline(), None);
        app.pending_editors.push_back(Role::Main);
        let now = now_ms();
        let deadline = app.deadline().unwrap();
        assert!(deadline >= now && deadline <= now + HEARTBEAT_MS + 100);
        app.pending_editors.clear();
        assert_eq!(app.deadline(), None);
    }

    #[test]
    fn acknowledged_capture_blocks_quit_and_quit_blocks_new_captures() {
        let capture = Request::Capture(mdcap_model::keytable::Mode::Select);
        REQUESTS.with_borrow_mut(|queue| queue.push_back((capture.clone(), 0)));
        assert!(!begin_quit());
        assert!(admits(&capture));
        REQUESTS.with_borrow_mut(VecDeque::clear);
        assert!(begin_quit());
        assert!(!admits(&capture));
        assert!(!begin_quit());
        QUITTING.set(false);
    }
    #[test]
    fn timer_update_contains_only_tooltip_flags() {
        let data = recording_tip_data(HWND::default(), "00:00:01");
        assert_eq!(data.uFlags, NIF_TIP | NIF_SHOWTIP);
        assert_eq!(data.hIcon, HICON::default());
    }
}
