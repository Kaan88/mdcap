//! One main window per library and instance.
//!
//! The first `ui` process for a library claims a mutex named after the library and becomes the
//! host. A later launch finds the host's message-only window and forwards its request to it
//! with `WM_COPYDATA`, then exits. Four rules keep that hand-off honest:
//!
//! - **Scope.** The names come from [`LibraryKey`]: the library directory's identity, or its
//!   case-preserving canonical path when the volume reports no usable id, plus the resident's
//!   instance name. Two libraries never share a window and a zero id never stands for one.
//! - **One build.** A request starts with the build's version token. A host of another build
//!   refuses it with a distinct answer and the launcher tells the user to restart; it never
//!   reports success for a request an older window could not read.
//! - **Accepted means served.** The host's [`Inbox`] takes a request inside the window
//!   procedure, so it is accepted even while a modal Save As dialog pumps messages. A request
//!   in the inbox is always served: the host cannot commit to closing while one waits.
//! - **Refused means not served.** A request carries the moment its launcher gives up. The
//!   host refuses it after that, so a launcher that reported failure is never followed by a
//!   late selection.

use super::{CaptureId, Msg};
use mdcap_capture::Signal;
use mdshared_ui::host::Proxy;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    collections::VecDeque,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute},
        System::{
            DataExchange::COPYDATASTRUCT, SystemInformation::GetTickCount64,
            Threading::GetCurrentThreadId,
        },
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                CallNextHookEx, CreateWindowExW, DestroyWindow, FindWindowExW, GetForegroundWindow,
                GetWindowPlacement, GetWindowThreadProcessId, HCBT_ACTIVATE, HHOOK, HWND_MESSAGE,
                IsIconic, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW, SMTO_ABORTIFHUNG,
                SW_MINIMIZE, SW_RESTORE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
                SendMessageTimeoutW, SetForegroundWindow, SetWindowsHookExW, ShowWindow,
                UnhookWindowsHookEx, WH_CBT, WINDOW_EX_STYLE, WINDOW_STYLE, WINDOWPLACEMENT,
                WM_COPYDATA, WPF_RESTORETOMAXIMIZED,
            },
        },
    },
    core::{PCWSTR, w},
};

pub(super) use mdcap::sys::single::Admission;

const MAGIC: usize = 0x6d646375;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Open<'a> {
    pub id: Option<CaptureId>,
    pub settings: bool,
    /// Settings, at its Updates page.
    pub updates: bool,
    pub library: Option<PathBuf>,
    pub instance: Option<&'a str>,
}

impl<'a> Open<'a> {
    pub fn parse(args: &'a [OsString]) -> Option<Self> {
        let mut open = Self {
            id: None,
            settings: false,
            updates: false,
            library: None,
            instance: None,
        };
        for pair in args.chunks(2) {
            let [flag, value] = pair else { return None };
            match flag.to_str()? {
                "--open" if open.id.is_none() => open.id = Some(CaptureId::parse(value.to_str()?)?),
                "--page" if !open.settings && (value == "settings" || value == "updates") => {
                    open.settings = true;
                    open.updates = value == "updates";
                }
                "--library" if open.library.is_none() && !value.is_empty() => {
                    open.library = Some(PathBuf::from(value));
                }
                "--instance" if open.instance.is_none() => {
                    open.instance = Some(
                        value
                            .to_str()
                            .filter(|name| mdcap::args::valid_instance(name))?,
                    );
                }
                _ => return None,
            }
        }
        (open.id.is_none() || !open.settings).then_some(open)
    }
}

/// What tells one library from another for window reuse.
#[derive(Debug, PartialEq, Eq)]
enum LibraryKey {
    /// The directory's volume serial number and file id: the same for every spelling of its
    /// path, different for two directories whose names differ only in case.
    Directory(u64, u128),
    /// The canonical path with its case kept, for a volume that reports no usable id.
    Path(OsString),
}

/// The key of the library at `root`, which the caller has canonicalized.
///
/// `identify` is the library crate's checked identity: the 128-bit id, else the older 64-bit
/// index, else an error. An error or a zero id falls back to the path, so an unsupported
/// query never keeps a readable library from opening and never merges two libraries.
fn library_key(root: &Path, identify: impl FnOnce(&Path) -> io::Result<(u64, u128)>) -> LibraryKey {
    match identify(root) {
        Ok((volume, file)) if file != 0 => LibraryKey::Directory(volume, file),
        Ok(_) | Err(_) => LibraryKey::Path(root.as_os_str().to_owned()),
    }
}

/// The endpoint name of a library and instance.
///
/// Two processes must compute the same name to find each other, and they may come from
/// different compiler versions, so the hash is fixed here and not the standard library's
/// (whose algorithm is unspecified and may change): 64-bit FNV-1a over a tag byte (`D` for a
/// directory identity, `P` for a path), the identity's little-endian bytes or the path's
/// UTF-16 units, a zero byte, and the resident mutex name's UTF-8 bytes.
fn scope_name(key: &LibraryKey, instance: Option<&str>) -> String {
    use std::os::windows::ffi::OsStrExt;
    let mut bytes = Vec::new();
    match key {
        LibraryKey::Directory(volume, file) => {
            bytes.push(b'D');
            bytes.extend_from_slice(&volume.to_le_bytes());
            bytes.extend_from_slice(&file.to_le_bytes());
        }
        LibraryKey::Path(path) => {
            bytes.push(b'P');
            bytes.extend(path.encode_wide().flat_map(u16::to_le_bytes));
        }
    }
    bytes.push(0);
    bytes.extend_from_slice(mdcap::args::names(instance).0.as_bytes());
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("mdcap-main-{hash:016x}")
}

/// How soon a hidden window asks the resident again.
///
/// A screenshot is over in a moment, so the first questions come quickly. A recording can
/// run for an hour: once the window has waited [`QUICK_DEFERRAL`], it asks once a second,
/// which costs nothing and still shows the window within a second of the recording's end.
/// A resident that does not answer is asked quickly throughout; that wait is bounded by
/// [`UNANSWERED_LIMIT`].
pub(super) fn defer_delay(admission: Admission, deferred_for: Duration) -> Duration {
    if admission == Admission::Busy && deferred_for >= QUICK_DEFERRAL {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(125)
    }
}

/// How long a deferred window keeps asking at the quick rate.
pub(super) const QUICK_DEFERRAL: Duration = Duration::from_secs(2);

/// The process ids whose `main-window-<pid>.txt` status files are stale: every one in
/// `names` except this process's own and those `alive` says still run this program.
pub(super) fn stale_status_names(
    names: impl IntoIterator<Item = String>,
    me: u32,
    alive: impl Fn(u32) -> bool,
) -> Vec<String> {
    names
        .into_iter()
        .filter(|name| {
            name.strip_prefix("main-window-")
                .and_then(|rest| rest.strip_suffix(".txt"))
                .filter(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|pid| pid.parse::<u32>().ok())
                .is_some_and(|pid| pid != me && !alive(pid))
        })
        .collect()
}

/// Whether process `pid` is running this very executable.
fn runs_this_program(pid: u32) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    let Ok(me) = std::env::current_exe() else {
        // Unknown: never call a live process's status stale.
        return true;
    };
    let me: Vec<u16> = me.as_os_str().encode_wide().collect();
    // SAFETY: the handle is owned here and closed; the buffer outlives the query.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0;
        let running = GetExitCodeProcess(process, &mut code).is_ok() && code == 259;
        let mut path = vec![0u16; 32_768];
        let mut length = path.len() as u32;
        let named = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(path.as_mut_ptr()),
            &mut length,
        )
        .is_ok();
        let _ = CloseHandle(process);
        let same = |a: &[u16], b: &[u16]| {
            String::from_utf16_lossy(a).to_lowercase() == String::from_utf16_lossy(b).to_lowercase()
        };
        // A live process whose image cannot be read is given the benefit of the doubt.
        running && (!named || same(&me, &path[..length as usize]))
    }
}

/// Remove the selection status files of main windows that are gone (killed, so their own
/// clean-up never ran). Only this library's `log` directory is read, and each file is removed
/// by identity through the library's checked removal.
pub(super) fn sweep_stale_status(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root.join("log")) else {
        return;
    };
    let names = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok());
    for name in stale_status_names(names, std::process::id(), runs_this_program) {
        if let Err(error) = mdcap_library::remove_stale_status(root, &name) {
            eprintln!("Cannot remove the stale status {name}: {error}");
        }
    }
}

/// How long a resident that exists but does not answer can keep the window waiting.
pub(super) const UNANSWERED_LIMIT: Duration = Duration::from_secs(5);

/// Ask the resident whether the window may come up now.
pub(super) fn admission(instance: Option<&str>) -> Admission {
    mdcap::sys::single::editor_admission(instance, 75)
}

/// The answer as a window takes it that stepped aside for a capture: while that one counts down
/// it is still to come, and the window would be in the picture.
pub(super) fn aside(admission: Admission) -> Admission {
    match admission {
        Admission::Counting => Admission::Busy,
        other => other,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Show {
    Defer,
    Reveal,
    Activate,
    Stay,
}

/// What to do with the window, and whether to tell the user to restart mdcap.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Gate {
    pub show: Show,
    pub restart_notice: bool,
}

/// The window's next step for the resident's answer.
///
/// - `Admit`: show it.
/// - `Busy`: a capture or recording is in the way; wait and ask again.
/// - `Unanswered`: wait and ask again, until the resident has been silent for
///   [`UNANSWERED_LIMIT`]; then show it. A hung resident must not hide the window forever.
/// - `VersionMismatch`: the resident is another build and can never admit this window. Show it
///   at once with the restart notice.
pub(super) fn gate(
    admission: Admission,
    unanswered_for: Duration,
    hidden: bool,
    background: bool,
) -> Gate {
    let admitted = match admission {
        Admission::Admit | Admission::Counting | Admission::VersionMismatch => true,
        Admission::Busy => false,
        Admission::Unanswered => unanswered_for >= UNANSWERED_LIMIT,
    };
    let show = match (admitted, hidden, background) {
        (false, _, _) => Show::Defer,
        (true, true, _) => Show::Reveal,
        (true, false, false) => Show::Activate,
        (true, false, true) => Show::Stay,
    };
    Gate {
        show,
        restart_notice: admission == Admission::VersionMismatch,
    }
}

/// The host's published selection: `selected=<id>` or `selected=-` in
/// `<library>\log\main-window-<pid>.txt`, for tools that verify which capture a window shows.
///
/// The library's status writer does the work, so publishing can never truncate or replace a
/// capture file and dropping removes only the file this window published.
pub(super) struct SelectionStatus(mdcap_library::StatusFile);

impl SelectionStatus {
    pub fn new(root: &Path) -> io::Result<Self> {
        mdcap_library::StatusFile::new(root, &format!("main-window-{}.txt", std::process::id()))
            .map(Self)
    }

    pub fn publish(&mut self, id: Option<CaptureId>) -> io::Result<()> {
        let id = id.map_or_else(|| "-".into(), CaptureId::to_text);
        self.0.publish(format!("selected={id}\n").as_bytes())
    }
}

/// The requests the host has accepted and not yet served, and whether it still accepts.
///
/// The window procedure adds to it and the application drains it, so a request is accepted
/// the moment it arrives even when the application is inside a modal dialog. The two states:
///
/// - **Open**: [`Inbox::accept`] queues the request and answers yes.
/// - **Closed**: the host has committed to exit; every request is refused and the launcher
///   waits for the process to go, then takes over.
///
/// [`Inbox::close`] moves from open to closed only when nothing is queued. With requests
/// waiting it hands them back instead and stays open, so an accepted request is always served.
#[derive(Clone, Default)]
pub(super) struct Inbox(Arc<Mutex<InboxState>>);

#[derive(Default)]
struct InboxState {
    closed: bool,
    pending: VecDeque<Route>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Main,
    Capture(CaptureId),
    Settings,
    /// Settings, at its Updates page.
    Updates,
}

impl From<Option<CaptureId>> for Route {
    fn from(id: Option<CaptureId>) -> Self {
        id.map_or(Self::Main, Self::Capture)
    }
}

#[cfg(test)]
impl PartialEq<Option<CaptureId>> for Route {
    fn eq(&self, other: &Option<CaptureId>) -> bool {
        *self == Self::from(*other)
    }
}

impl Inbox {
    fn state(&self) -> std::sync::MutexGuard<'_, InboxState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Queue a request and wake the application with `notify`. False when the host is closing
    /// or cannot be woken; the request is then not queued.
    fn accept(&self, id: impl Into<Route>, notify: impl FnOnce() -> bool) -> bool {
        let mut state = self.state();
        if state.closed {
            return false;
        }
        state.pending.push_back(id.into());
        if !notify() {
            state.pending.pop_back();
            return false;
        }
        true
    }

    /// The accepted requests, oldest first.
    pub fn take(&self) -> Vec<Route> {
        self.state().pending.drain(..).collect()
    }

    /// Stop accepting. When requests are waiting, the inbox stays open and they are returned:
    /// the caller serves them and does not exit.
    pub fn close(&self) -> Vec<Route> {
        let mut state = self.state();
        let pending: Vec<_> = state.pending.drain(..).collect();
        state.closed = pending.is_empty();
        pending
    }
}

/// The request a launcher sends: this build's token, its process id, the tick count after
/// which it no longer waits, and the capture to select (empty for a plain Open).
fn encode(sender: u32, deadline_tick: u64, route: impl Into<Route>) -> String {
    format!(
        "{}\t{sender}\t{deadline_tick}\t{}",
        mdcap_proto::VERSION,
        match route.into() {
            Route::Main => String::new(),
            Route::Capture(id) => id.to_text(),
            Route::Settings => "settings".into(),
            Route::Updates => "updates".into(),
        }
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Incoming {
    Open {
        sender: u32,
        id: Option<CaptureId>,
    },
    Settings {
        sender: u32,
        updates: bool,
    },
    /// Sent by another build, an older one's `pid:id` form included.
    VersionMismatch,
    /// Its launcher has stopped waiting.
    Expired,
    Invalid,
}

fn decode(bytes: &[u8], now_tick: u64) -> Incoming {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Incoming::Invalid;
    };
    let mut fields = text.split('\t');
    if fields.next() != Some(mdcap_proto::VERSION) {
        return Incoming::VersionMismatch;
    }
    let (Some(sender), Some(deadline), Some(id), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Incoming::Invalid;
    };
    let (Some(sender), Ok(deadline)) = (
        sender.parse().ok().filter(|&pid: &u32| pid != 0),
        deadline.parse::<u64>(),
    ) else {
        return Incoming::Invalid;
    };
    if id == "settings" || id == "updates" {
        return if now_tick >= deadline {
            Incoming::Expired
        } else {
            Incoming::Settings {
                sender,
                updates: id == "updates",
            }
        };
    }
    let id = match id {
        "" => None,
        id => match CaptureId::parse(id) {
            Some(id) => Some(id),
            None => return Incoming::Invalid,
        },
    };
    if now_tick >= deadline {
        return Incoming::Expired;
    }
    Incoming::Open { sender, id }
}

fn tick() -> u64 {
    // SAFETY: reads the system's millisecond counter.
    unsafe { GetTickCount64() }
}

fn ack_name(pid: u32) -> String {
    format!("Local\\mdcap-ui-open-{pid}")
}

pub(super) enum Launch {
    Host {
        name: String,
        _claim: mdcap::sys::Owned,
    },
    Forwarded,
}

/// Why a launch neither became the host nor reached one.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LaunchError {
    /// The open window is another build of mdcap.
    VersionMismatch,
    /// The open window did not accept the request in time.
    NoResponse,
    Failed(String),
}

impl LaunchError {
    /// What the user is told. Nobody reads this process's standard error.
    pub fn notice(&self) -> String {
        match self {
            LaunchError::VersionMismatch => mdcap_proto::RESTART_NOTICE.into(),
            LaunchError::NoResponse => "The open mdcap window did not respond. If mdcap was \
                                        just updated, close that window and try again."
                .into(),
            LaunchError::Failed(error) => error.clone(),
        }
    }
}

/// Tell the user why no window came up. In a background (automation) run it only goes to
/// standard error, so a test never leaves a dialog on screen.
pub(super) fn notify(error: &LaunchError) {
    let text = error.notice();
    eprintln!("{text}");
    let background = std::env::var(mdshared_ui::host::BACKGROUND_ENV).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if background || matches!(error, LaunchError::Failed(_)) {
        return;
    }
    let text = mdcap::sys::wide(&text);
    // SAFETY: a modal box with live, terminated strings and no owner window.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("mdcap"),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
        );
    }
}

/// How long a launcher tries to reach or become the host.
const LAUNCH_WAIT: Duration = Duration::from_secs(5);
/// The host refuses a request this long before its launcher gives up, so an acceptance is
/// always seen by the launcher that is still waiting for it.
const ACCEPT_MARGIN_MS: u64 = 250;

/// A claim is held until the window loop is gone. A simultaneous second launch waits
/// for the receiving window, or takes over if the first process exits during startup.
pub(super) fn rendezvous(
    root: &Path,
    instance: Option<&str>,
    route: Route,
) -> Result<Launch, LaunchError> {
    let key = library_key(root, mdcap_library::library_identity);
    let name = scope_name(&key, instance);
    let mutex = format!("Local\\{name}");
    let until = Instant::now() + LAUNCH_WAIT;
    let deadline_tick = tick() + (LAUNCH_WAIT.as_millis() as u64 - ACCEPT_MARGIN_MS);
    let pid = std::process::id();
    let ack = Signal::named(&ack_name(pid)).map_err(|e| LaunchError::Failed(e.to_string()))?;
    let request = encode(pid, deadline_tick, route);
    let claim = claim_or_forward(
        || mdcap::sys::single::claim(&mutex).map_err(LaunchError::Failed),
        || forward(&name, &request, &ack),
        || Instant::now() >= until,
        || std::thread::sleep(Duration::from_millis(40)),
    )?;
    Ok(match claim {
        Some(claim) => Launch::Host {
            name,
            _claim: claim,
        },
        None => Launch::Forwarded,
    })
}

/// One attempt to hand the request to the host.
#[derive(Debug, PartialEq, Eq)]
enum Forward {
    /// The host took the request into its inbox.
    Accepted,
    /// No host window yet, or it is starting, closing or busy. Try again.
    Retry,
    /// The host is another build.
    VersionMismatch,
}

fn claim_or_forward<T>(
    mut claim: impl FnMut() -> Result<Option<T>, LaunchError>,
    mut forward: impl FnMut() -> Forward,
    expired: impl Fn() -> bool,
    mut wait: impl FnMut(),
) -> Result<Option<T>, LaunchError> {
    loop {
        if let Some(owner) = claim()? {
            return Ok(Some(owner));
        }
        match forward() {
            Forward::Accepted => return Ok(None),
            Forward::VersionMismatch => return Err(LaunchError::VersionMismatch),
            Forward::Retry => {}
        }
        if expired() {
            return Err(LaunchError::NoResponse);
        }
        wait();
    }
}

/// The meaning of the host's answer to a forwarded request. `accepted` is the host's own
/// signal, which also covers a send that timed out after the host had taken the request.
fn forward_outcome(answer: Option<usize>, accepted: bool) -> Forward {
    use mdcap::args::reply;
    match answer {
        _ if accepted => Forward::Accepted,
        Some(reply::YES) => Forward::Accepted,
        Some(reply::VERSION_MISMATCH) => Forward::VersionMismatch,
        Some(_) | None => Forward::Retry,
    }
}

fn forward(name: &str, request: &str, ack: &Signal) -> Forward {
    let title = mdcap::sys::wide(name);
    // SAFETY: searches the message-only window namespace using a live UTF-16 string.
    let Ok(target) = (unsafe {
        FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            w!("STATIC"),
            PCWSTR(title.as_ptr()),
        )
    }) else {
        return forward_outcome(None, ack.take());
    };
    let pid = mdcap::sys::single::window_pid(target);
    mdcap::sys::single::allow_foreground(pid);
    let data = COPYDATASTRUCT {
        dwData: MAGIC,
        cbData: request.len() as u32,
        lpData: request.as_ptr() as *mut _,
    };
    let mut response = 0;
    // SAFETY: SendMessageTimeout copies the data to the receiver synchronously.
    let sent = unsafe {
        SendMessageTimeoutW(
            target,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            500,
            Some(&mut response),
        )
    };
    forward_outcome((sent.0 != 0).then_some(response), ack.take())
}

/// What the window procedure reaches through the subclass: the way to wake the application
/// and the inbox it shares with it.
struct Receiver {
    proxy: Proxy<Msg>,
    inbox: Inbox,
}

pub(super) struct Endpoint {
    window: HWND,
    // The box stays alive through destruction of the subclass.
    _receiver: Box<Receiver>,
}

impl Endpoint {
    pub fn new(name: &str, proxy: Proxy<Msg>, inbox: Inbox) -> windows::core::Result<Self> {
        let title = mdcap::sys::wide(name);
        let receiver = Box::new(Receiver { proxy, inbox });
        // SAFETY: the message-only control and its subclass belong to this UI thread.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?;
            if !SetWindowSubclass(
                window,
                Some(receive),
                1,
                (&*receiver as *const Receiver) as usize,
            )
            .as_bool()
            {
                let _ = DestroyWindow(window);
                return Err(windows::core::Error::from_thread());
            }
            Ok(Self {
                window,
                _receiver: receiver,
            })
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        // SAFETY: same thread that installed the subclass, with the receiver still alive.
        unsafe {
            let _ = RemoveWindowSubclass(self.window, Some(receive), 1);
            let _ = DestroyWindow(self.window);
        }
    }
}

/// The host's answer to one request, and its effect on the inbox.
fn answer(
    incoming: Incoming,
    inbox: &Inbox,
    notify: impl FnOnce() -> bool,
) -> (usize, Option<u32>) {
    use mdcap::args::reply;
    let (sender, route) = match incoming {
        Incoming::Open { sender, id } => (sender, Route::from(id)),
        Incoming::Settings {
            sender,
            updates: false,
        } => (sender, Route::Settings),
        Incoming::Settings { sender, .. } => (sender, Route::Updates),
        Incoming::VersionMismatch => return (reply::VERSION_MISMATCH, None),
        Incoming::Expired | Incoming::Invalid => return (0, None),
    };
    if inbox.accept(route, notify) {
        (reply::YES, Some(sender))
    } else {
        (0, None)
    }
}

unsafe extern "system" fn receive(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    receiver: usize,
) -> LRESULT {
    if msg == WM_COPYDATA && lp.0 != 0 {
        // SAFETY: Windows marshals WM_COPYDATA for the duration of the call. Only the
        // installed subclass can supply the stable pointer to our receiver.
        let data = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
        if data.dwData == MAGIC && data.cbData <= 256 {
            let bytes = match data.cbData {
                0 => &[],
                _ if data.lpData.is_null() => return LRESULT(0),
                n => unsafe { std::slice::from_raw_parts(data.lpData.cast(), n as usize) },
            };
            let receiver = unsafe { &*(receiver as *const Receiver) };
            let (reply, accepted) = answer(decode(bytes, tick()), &receiver.inbox, || {
                receiver.proxy.send(Msg::Open)
            });
            // The signal reaches a launcher whose send timed out before this answer.
            if let Some(sender) = accepted
                && let Ok(ack) = Signal::named(&ack_name(sender))
            {
                let _ = ack.set();
            }
            return LRESULT(reply as isize);
        }
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

pub(super) fn hwnd(window: &impl HasWindowHandle) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
        _ => None,
    }
}

pub(super) fn activate(window: &impl HasWindowHandle) {
    let Some(hwnd) = hwnd(window) else { return };
    // SAFETY: this is the live host window owned by the calling thread.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Whether the window is minimized.
pub(super) fn minimized(window: &impl HasWindowHandle) -> bool {
    // SAFETY: this is the live host window.
    hwnd(window).is_some_and(|hwnd| unsafe { IsIconic(hwnd) }.as_bool())
}

/// Minimizes the window at once, without the system's animation, so that a capture asked for from
/// it does not show it. It is minimized and not hidden: whatever goes wrong after this, its
/// taskbar button brings it back. False when it stayed.
pub(super) fn step_aside(window: &impl HasWindowHandle, background: bool) -> bool {
    let Some(hwnd) = hwnd(window) else {
        return false;
    };
    let how = if background {
        SW_SHOWMINNOACTIVE
    } else {
        SW_MINIMIZE
    };
    animate(hwnd, false);
    // SAFETY: this is the live host window owned by the calling thread.
    unsafe {
        let _ = ShowWindow(hwnd, how);
        IsIconic(hwnd).as_bool()
    }
}

/// Waits until what is on the screen no longer shows a window that stepped aside.
pub(super) fn wait_off_screen() {
    // The first ends the frame that may still show it.
    for _ in 0..2 {
        // SAFETY: it only waits for the compositor, and fails without one.
        let _ = unsafe { DwmFlush() };
    }
}

/// Puts a minimized window back where it was. It does not take the keyboard from another program.
pub(super) fn step_back(window: &impl HasWindowHandle) {
    if let Some(hwnd) = hwnd(window) {
        put_back(hwnd);
        animate(hwnd, true);
    }
}

fn put_back(hwnd: HWND) {
    let mut place = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: this is the live host window owned by the calling thread, and the placement is
    // writable and says its size.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let maximized = GetWindowPlacement(hwnd, &mut place).is_ok()
                && place.flags.contains(WPF_RESTORETOMAXIMIZED);
            if maximized {
                // Only this command maximizes it again, and it gives it the keyboard as well.
                let quiet = in_another_program().then(NoActivation::hold);
                let _ = ShowWindow(hwnd, SW_RESTORE);
                drop(quiet);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }
}

/// Whether another program has the keyboard now.
fn in_another_program() -> bool {
    let mut owner = 0;
    // SAFETY: both only read, and an invalid window leaves `owner` at zero.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut owner)) };
    owner != 0 && owner != std::process::id()
}

/// While it is held, no window of this thread is activated.
struct NoActivation(Option<HHOOK>);

impl NoActivation {
    fn hold() -> Self {
        // SAFETY: the hook is this thread's alone, and is removed on it when this is dropped.
        // Without it the window comes back all the same, with the keyboard if Windows gives it.
        Self(unsafe {
            SetWindowsHookExW(WH_CBT, Some(refuse_activation), None, GetCurrentThreadId()).ok()
        })
    }
}

impl Drop for NoActivation {
    fn drop(&mut self) {
        if let Some(hook) = self.0.take() {
            // SAFETY: the hook was installed on this thread and is removed once.
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
    }
}

unsafe extern "system" fn refuse_activation(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HCBT_ACTIVATE as i32 {
        return LRESULT(1);
    }
    // SAFETY: passes on what the system gave.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn animate(hwnd: HWND, on: bool) {
    let off = windows::core::BOOL::from(!on);
    // SAFETY: the attribute is a BOOL, which outlives the call. Without it the window only
    // takes longer to go.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const off).cast(),
            size_of_val(&off) as u32,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_launch_uses_the_existing_main_window_inbox() {
        let open = Open::parse(&["--page".into(), "settings".into()])
            .is_some_and(|open| open.settings && open.id.is_none());
        assert!(open);
        let payload = encode(12, 100, Route::Settings);
        let inbox = Inbox::default();
        assert_eq!(
            answer(decode(payload.as_bytes(), 99), &inbox, || true),
            (mdcap::args::reply::YES, Some(12))
        );
        assert_eq!(inbox.take(), vec![Route::Settings]);
        assert_eq!(decode(payload.as_bytes(), 100), Incoming::Expired);
    }

    #[test]
    fn the_updates_page_is_asked_for_like_settings() {
        let args = ["--page", "updates"].map(OsString::from);
        let open = Open::parse(&args).unwrap();
        assert!(open.settings && open.updates);
        assert!(Open::parse(&["--page".into(), "about".into()]).is_none());
        let twice = ["--page", "updates", "--page", "settings"].map(OsString::from);
        assert!(Open::parse(&twice).is_none());
        let payload = encode(12, 100, Route::Updates);
        let inbox = Inbox::default();
        assert_eq!(
            answer(decode(payload.as_bytes(), 99), &inbox, || true),
            (mdcap::args::reply::YES, Some(12))
        );
        assert_eq!(inbox.take(), vec![Route::Updates]);
        assert_eq!(decode(payload.as_bytes(), 100), Incoming::Expired);
    }

    #[test]
    fn open_accepts_an_optional_capture_and_an_isolated_library() {
        let id = CaptureId::new(42, 0);
        let args = [
            "--open".into(),
            id.to_text().into(),
            "--library".into(),
            "custom library".into(),
            "--instance".into(),
            "live-editor".into(),
        ];
        assert_eq!(Open::parse(&[]).unwrap().id, None);
        let open = Open::parse(&args).unwrap();
        assert_eq!(open.id, Some(id));
        assert_eq!(open.library, Some(PathBuf::from("custom library")));
        assert_eq!(open.instance, Some("live-editor"));
        assert!(Open::parse(&args[..3]).is_none());
    }

    #[test]
    fn requests_carry_the_build_and_expire_with_their_launcher() {
        let id = CaptureId::new(1, 2);
        assert_eq!(
            decode(encode(9, 100, None).as_bytes(), 99),
            Incoming::Open {
                sender: 9,
                id: None
            }
        );
        assert_eq!(
            decode(encode(9, 100, Some(id)).as_bytes(), 0),
            Incoming::Open {
                sender: 9,
                id: Some(id)
            }
        );
        // At and after the launcher's deadline the request is dead.
        assert_eq!(
            decode(encode(9, 100, Some(id)).as_bytes(), 100),
            Incoming::Expired
        );
        // The form an older build sends, and any other build's token.
        assert_eq!(decode(b"9:", 0), Incoming::VersionMismatch);
        assert_eq!(decode(b"v1\t9\t100\t", 0), Incoming::VersionMismatch);
        let version = mdcap_proto::VERSION;
        for bad in [
            format!("{version}\t0\t100\t"),
            format!("{version}\t9\t100\tnot-an-id"),
            format!("{version}\t9\tsoon\t"),
            format!("{version}\t9\t100"),
            format!("{version}\t9\t100\t\textra"),
        ] {
            assert_eq!(decode(bad.as_bytes(), 0), Incoming::Invalid, "{bad:?}");
        }
        assert_eq!(decode(&[0xff], 0), Incoming::Invalid);
    }

    #[test]
    fn a_host_of_another_build_is_reported_and_never_counted_as_success() {
        use mdcap::args::reply;
        assert_eq!(forward_outcome(Some(reply::YES), false), Forward::Accepted);
        assert_eq!(
            forward_outcome(Some(reply::VERSION_MISMATCH), false),
            Forward::VersionMismatch
        );
        // Zero is what a closing host, and a host too old to read the request, both answer.
        assert_eq!(forward_outcome(Some(0), false), Forward::Retry);
        assert_eq!(forward_outcome(None, false), Forward::Retry);
        // The host's signal covers a send that timed out after acceptance.
        assert_eq!(forward_outcome(None, true), Forward::Accepted);

        let mismatch = claim_or_forward(
            || Ok(None::<()>),
            || Forward::VersionMismatch,
            || false,
            || panic!("a mismatch is not retried"),
        );
        assert_eq!(mismatch, Err(LaunchError::VersionMismatch));
        assert_eq!(
            LaunchError::VersionMismatch.notice(),
            mdcap_proto::RESTART_NOTICE
        );
        // An old host answers zero until the launcher gives up: a failure with a notice.
        let silent = claim_or_forward(|| Ok(None::<()>), || Forward::Retry, || true, || panic!());
        assert_eq!(silent, Err(LaunchError::NoResponse));
        assert!(LaunchError::NoResponse.notice().contains("updated"));
    }

    #[test]
    fn reuse_waits_for_startup_or_takes_over_after_the_owner_exits() {
        let attempts = std::cell::Cell::new(0);
        let forwarded = claim_or_forward(
            || Ok(None::<()>),
            || {
                if attempts.get() == 1 {
                    Forward::Accepted
                } else {
                    Forward::Retry
                }
            },
            || false,
            || attempts.set(attempts.get() + 1),
        );
        assert_eq!(forwarded, Ok(None));
        assert_eq!(attempts.get(), 1);
        let takeover = claim_or_forward(
            || Ok((attempts.get() == 2).then_some(())),
            || Forward::Retry,
            || false,
            || attempts.set(attempts.get() + 1),
        );
        assert_eq!(takeover, Ok(Some(())));
    }

    #[test]
    fn the_window_waits_for_capture_but_never_forever() {
        let none = Duration::ZERO;
        let show = |gate: Gate| gate.show;
        assert_eq!(show(gate(Admission::Busy, none, true, false)), Show::Defer);
        assert_eq!(show(gate(Admission::Busy, none, false, false)), Show::Defer);
        assert_eq!(
            show(gate(Admission::Admit, none, true, false)),
            Show::Reveal
        );
        assert_eq!(
            show(gate(Admission::Admit, none, false, false)),
            Show::Activate
        );
        assert_eq!(show(gate(Admission::Admit, none, false, true)), Show::Stay);
        // While a delayed capture counts down a window may open, but not one that stepped aside
        // for it.
        let counting = Admission::Counting;
        assert_eq!(show(gate(counting, none, true, false)), Show::Reveal);
        assert_eq!(show(gate(aside(counting), none, true, false)), Show::Defer);
        for other in [Admission::Admit, Admission::Busy, Admission::Unanswered] {
            assert_eq!(aside(other), other);
        }
        // A silent resident defers only for a bounded time.
        let nearly = UNANSWERED_LIMIT - Duration::from_millis(1);
        assert_eq!(
            show(gate(Admission::Unanswered, nearly, true, false)),
            Show::Defer
        );
        assert_eq!(
            gate(Admission::Unanswered, UNANSWERED_LIMIT, true, false),
            Gate {
                show: Show::Reveal,
                restart_notice: false
            }
        );
        // A resident of another build can never admit: show at once, with the notice.
        assert_eq!(
            gate(Admission::VersionMismatch, none, true, false),
            Gate {
                show: Show::Reveal,
                restart_notice: true
            }
        );
        assert!(!gate(Admission::Busy, none, true, false).restart_notice);
    }

    /// Two windows of this thread stand for the main window and for the program in front.
    #[test]
    fn a_maximized_window_comes_back_maximized_and_leaves_the_keyboard_where_it_is() {
        use windows::Win32::UI::{
            Input::KeyboardAndMouse::GetActiveWindow,
            WindowsAndMessaging::{IsZoomed, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, WS_OVERLAPPEDWINDOW},
        };
        let window = |style| {
            let (name, class) = (w!("mdcap put back test"), w!("STATIC"));
            // SAFETY: a plain window of this thread, ended below.
            unsafe {
                let ex = WINDOW_EX_STYLE(0);
                CreateWindowExW(
                    ex, class, name, style, 60, 60, 300, 200, None, None, None, None,
                )
            }
            .unwrap()
        };
        let (main, front) = (window(WS_OVERLAPPEDWINDOW), window(WS_OVERLAPPEDWINDOW));
        // SAFETY: both windows are this thread's and live until the end.
        unsafe {
            let _ = ShowWindow(main, SW_SHOWMAXIMIZED);
            let _ = ShowWindow(main, SW_MINIMIZE);
            let _ = ShowWindow(front, SW_SHOWNORMAL);
            assert!(IsIconic(main).as_bool() && GetActiveWindow() == front);
            let quiet = NoActivation::hold();
            assert!(quiet.0.is_some());
            let _ = ShowWindow(main, SW_RESTORE);
            drop(quiet);
            assert!(!IsIconic(main).as_bool() && IsZoomed(main).as_bool());
            assert!(GetActiveWindow() == front);
            // With nobody else at the keyboard it may have it.
            let _ = ShowWindow(main, SW_MINIMIZE);
            put_back(main);
            assert!(IsZoomed(main).as_bool());
            let _ = DestroyWindow(main);
            let _ = DestroyWindow(front);
        }
    }

    #[test]
    fn an_accepted_request_is_served_even_across_a_close() {
        let inbox = Inbox::default();
        let id = CaptureId::new(3, 0);
        let open = |id| Incoming::Open { sender: 7, id };
        // Accepted in the window procedure, while the application is busy in a dialog.
        assert_eq!(answer(open(Some(id)), &inbox, || true), (1, Some(7)));
        assert_eq!(answer(open(None), &inbox, || true), (1, Some(7)));
        // The host tries to close: the waiting requests come back and it stays open.
        assert_eq!(inbox.close(), [Some(id), None]);
        assert_eq!(answer(open(None), &inbox, || true), (1, Some(7)));
        assert_eq!(inbox.take(), [None]);
        // With nothing waiting the close commits, and later requests are refused so the
        // launcher takes over once the process is gone.
        assert!(inbox.close().is_empty());
        assert_eq!(
            answer(open(Some(id)), &inbox, || panic!("closed")),
            (0, None)
        );
        assert!(inbox.take().is_empty());
    }

    #[test]
    fn a_request_that_cannot_wake_the_application_is_not_accepted() {
        let inbox = Inbox::default();
        let open = Incoming::Open {
            sender: 7,
            id: None,
        };
        assert_eq!(answer(open, &inbox, || false), (0, None));
        assert!(inbox.take().is_empty());
        assert_eq!(answer(Incoming::Expired, &inbox, || panic!()), (0, None));
        assert_eq!(answer(Incoming::Invalid, &inbox, || panic!()), (0, None));
        assert_eq!(
            answer(Incoming::VersionMismatch, &inbox, || panic!()),
            (3, None)
        );
        assert!(inbox.take().is_empty());
    }

    #[test]
    fn selection_status_tracks_the_owner_after_multiple_loads() {
        let root =
            std::env::temp_dir().join(format!("mdcap-selection-status-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut status = SelectionStatus::new(&root).unwrap();
        let path = status.0.path();
        assert_eq!(
            path,
            root.join("log")
                .join(format!("main-window-{}.txt", std::process::id()))
        );
        let old = CaptureId::new(1, 0);
        let new = CaptureId::new(2, 0);
        status.publish(Some(old)).unwrap();
        status.publish(None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "selected=-\n");
        status.publish(Some(new)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("selected={new}\n")
        );
        drop(status);
        assert!(!path.exists());
        std::fs::remove_dir(root.join("log")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn reuse_scope_includes_library_and_instance() {
        let key = |volume, file| LibraryKey::Directory(volume, file);
        let main = scope_name(&key(1, 2), None);
        assert_ne!(main, scope_name(&key(2, 2), None));
        assert_ne!(main, scope_name(&key(1, 3), None));
        assert_ne!(main, scope_name(&key(1, 2), Some("isolated")));
        assert_ne!(
            scope_name(&key(1, 2), Some("A")),
            scope_name(&key(1, 2), Some("a"))
        );
    }

    #[test]
    fn the_endpoint_name_is_a_fixed_hash_every_build_computes_alike() {
        // Pinned values: a change here means two builds would no longer find each other.
        assert_eq!(
            scope_name(&LibraryKey::Directory(1, 2), None),
            format!("mdcap-main-{:016x}", {
                let mut bytes = vec![b'D'];
                bytes.extend_from_slice(&1u64.to_le_bytes());
                bytes.extend_from_slice(&2u128.to_le_bytes());
                bytes.push(0);
                bytes.extend_from_slice(b"Local\\mdcap-resident");
                bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
                    (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
                })
            })
        );
        assert_eq!(
            scope_name(&LibraryKey::Path("C:\\lib".into()), Some("t")),
            "mdcap-main-dba32a7c9fed3651"
        );
    }

    #[test]
    fn a_hidden_window_asks_quickly_at_first_and_once_a_second_during_a_recording() {
        let ms = Duration::from_millis;
        assert_eq!(defer_delay(Admission::Busy, ms(0)), ms(125));
        assert_eq!(defer_delay(Admission::Busy, ms(1_999)), ms(125));
        assert_eq!(defer_delay(Admission::Busy, ms(2_000)), ms(1_000));
        assert_eq!(defer_delay(Admission::Busy, ms(3_600_000)), ms(1_000));
        // The bounded wait for a silent resident stays quick.
        assert_eq!(defer_delay(Admission::Unanswered, ms(4_000)), ms(125));
    }

    #[test]
    fn only_the_status_of_a_gone_window_is_stale() {
        let names = [
            "main-window-10.txt",
            "main-window-11.txt",
            "main-window-12.txt",
            "main-window-.txt",
            "main-window-12.txt.bak",
            "main-window-x.txt",
            "recorder.log",
            "..\\main-window-13.txt",
        ]
        .map(String::from);
        // 10 is this window, 11 still runs, 12 is gone.
        assert_eq!(
            stale_status_names(names, 10, |pid| pid == 11),
            ["main-window-12.txt"]
        );
        assert!(runs_this_program(std::process::id()));
        assert!(!runs_this_program(0));
    }

    #[test]
    fn a_volume_without_file_ids_keys_the_library_by_its_case_preserving_path() {
        let upper = Path::new("X:\\Captures\\A");
        let lower = Path::new("X:\\Captures\\a");
        let unsupported = |_: &Path| Err(io::Error::other("unsupported"));
        let zero = |_: &Path| Ok((7, 0));
        // An unsupported query still opens the library, keyed by path.
        assert_eq!(
            library_key(upper, unsupported),
            LibraryKey::Path(upper.as_os_str().to_owned())
        );
        // A zero id never stands for a directory: two libraries on that volume stay apart.
        assert_eq!(library_key(upper, zero), library_key(upper, unsupported));
        assert_ne!(library_key(upper, zero), library_key(lower, zero));
        assert_ne!(
            scope_name(&library_key(upper, zero), None),
            scope_name(&library_key(lower, zero), None)
        );
        // A usable id wins over the spelling.
        assert_eq!(
            library_key(upper, |_| Ok((7, 9))),
            LibraryKey::Directory(7, 9)
        );
        assert_eq!(
            library_key(upper, |_| Ok((7, 9))),
            library_key(lower, |_| Ok((7, 9)))
        );
        // A path key and an id key never collide by construction.
        assert_ne!(
            scope_name(&LibraryKey::Path(OsString::new()), None),
            scope_name(&LibraryKey::Directory(0, 0), None)
        );
    }
}
