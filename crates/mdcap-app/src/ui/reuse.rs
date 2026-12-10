use super::{CaptureId, Msg};
use mdcap_capture::Signal;
use mdshared_ui::host::Proxy;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM},
        Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FileIdInfo,
            GetFileInformationByHandleEx,
        },
        System::DataExchange::COPYDATASTRUCT,
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, FindWindowExW, HWND_MESSAGE, IsIconic,
                SMTO_ABORTIFHUNG, SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, ShowWindow,
                WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA,
            },
        },
    },
    core::{PCWSTR, w},
};

const MAGIC: usize = 0x6d646375;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Open<'a> {
    pub id: Option<CaptureId>,
    pub library: Option<PathBuf>,
    pub instance: Option<&'a str>,
}

impl<'a> Open<'a> {
    pub fn parse(args: &'a [OsString]) -> Option<Self> {
        let mut open = Self {
            id: None,
            library: None,
            instance: None,
        };
        for pair in args.chunks(2) {
            let [flag, value] = pair else { return None };
            match flag.to_str()? {
                "--open" if open.id.is_none() => open.id = Some(CaptureId::parse(value.to_str()?)?),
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
        Some(open)
    }
}

fn endpoint_name(root: &Path, instance: Option<&str>) -> io::Result<String> {
    let directory = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(root)?;
    let mut identity = FILE_ID_INFO::default();
    // SAFETY: the directory handle and correctly sized output buffer outlive the query.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(directory.as_raw_handle()),
            FileIdInfo,
            (&mut identity as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(io::Error::other)?;
    Ok(scope_name(
        identity.VolumeSerialNumber,
        identity.FileId.Identifier,
        instance,
    ))
}

fn scope_name(volume: u64, file_id: [u8; 16], instance: Option<&str>) -> String {
    let mut hash = DefaultHasher::new();
    volume.hash(&mut hash);
    file_id.hash(&mut hash);
    mdcap::args::names(instance).0.hash(&mut hash);
    format!("mdcap-main-{:016x}", hash.finish())
}

pub(super) fn admitted(instance: Option<&str>) -> bool {
    use mdcap::{args::Request, sys::single};
    let (mutex, title) = mdcap::args::names(instance);
    match single::find(&title, 0) {
        Some(window) => {
            single::send_result_with_timeout(window, &Request::EditorAdmission, 75) == Some(1)
        }
        None => !single::running(&mutex),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Show {
    Defer,
    Reveal,
    Activate,
    Stay,
}

pub(super) fn show_decision(admitted: bool, hidden: bool, background: bool) -> Show {
    match (admitted, hidden, background) {
        (false, _, _) => Show::Defer,
        (true, true, _) => Show::Reveal,
        (true, false, false) => Show::Activate,
        (true, false, true) => Show::Stay,
    }
}

pub(super) struct SelectionStatus(PathBuf);

impl SelectionStatus {
    pub fn new(root: &Path) -> Self {
        Self(
            root.join("log")
                .join(format!("main-window-{}.txt", std::process::id())),
        )
    }

    pub fn publish(&self, id: Option<CaptureId>) -> io::Result<()> {
        let path = &self.0;
        let temporary = path.with_extension("tmp");
        let result = (|| {
            std::fs::create_dir_all(path.parent().expect("status has a log directory"))?;
            let id = id.map_or_else(|| "-".into(), CaptureId::to_text);
            std::fs::write(&temporary, format!("selected={id}\n"))?;
            mdcap_library::replace_file(&temporary, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
            let _ = std::fs::remove_file(path);
        }
        result
    }
}

impl Drop for SelectionStatus {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(super) struct ForwardOpen {
    pub id: Option<CaptureId>,
    ack: Signal,
}

impl ForwardOpen {
    pub fn acknowledge(self) {
        let _ = self.ack.set();
    }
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

/// A claim is held until the window loop is gone. A simultaneous second launch waits
/// for the receiving window, or takes over if the first process exits during startup.
pub(super) fn rendezvous(
    root: &Path,
    instance: Option<&str>,
    id: Option<CaptureId>,
) -> Result<Launch, String> {
    let name = endpoint_name(root, instance)
        .map_err(|e| format!("Cannot identify the library directory: {e}"))?;
    let mutex = format!("Local\\{name}");
    let until = Instant::now() + Duration::from_secs(5);
    let pid = std::process::id();
    let ack = Signal::named(&ack_name(pid)).map_err(|e| e.to_string())?;
    let claim = claim_or_forward(
        || mdcap::sys::single::claim(&mutex),
        || forward(&name, id, pid, &ack, until),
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

fn claim_or_forward<T>(
    mut claim: impl FnMut() -> Result<Option<T>, String>,
    mut forward: impl FnMut() -> bool,
    expired: impl Fn() -> bool,
    mut wait: impl FnMut(),
) -> Result<Option<T>, String> {
    loop {
        if let Some(owner) = claim()? {
            return Ok(Some(owner));
        }
        if forward() {
            return Ok(None);
        }
        if expired() {
            return Err("The mdcap window did not respond.".into());
        }
        wait();
    }
}

fn forward(name: &str, id: Option<CaptureId>, sender: u32, ack: &Signal, until: Instant) -> bool {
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
        return false;
    };
    let pid = mdcap::sys::single::window_pid(target);
    mdcap::sys::single::allow_foreground(pid);
    let bytes = format!(
        "{sender}:{}",
        id.map_or_else(String::new, CaptureId::to_text)
    );
    let data = COPYDATASTRUCT {
        dwData: MAGIC,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as *mut _,
    };
    let mut response = 0;
    let timeout = until
        .saturating_duration_since(Instant::now())
        .as_millis()
        .clamp(1, 500) as u32;
    // SAFETY: SendMessageTimeout copies the data to the receiver synchronously.
    let sent = unsafe {
        SendMessageTimeoutW(
            target,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            timeout,
            Some(&mut response),
        )
    };
    if sent.0 != 0 && response == 1 {
        let remaining = until.saturating_duration_since(Instant::now()).as_millis() as u32;
        if ack.take() {
            return true;
        }
        return matches!(
            ack.wait_timeout_or_process_exit(pid, remaining),
            Ok(Some(true))
        ) || ack.take();
    }
    ack.take()
}

pub(super) struct Endpoint {
    window: HWND,
    // The box stays alive through destruction of the subclass.
    _proxy: Box<Proxy<Msg>>,
}

impl Endpoint {
    pub fn new(name: &str, proxy: Proxy<Msg>) -> windows::core::Result<Self> {
        let title = mdcap::sys::wide(name);
        let proxy = Box::new(proxy);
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
                (&*proxy as *const Proxy<Msg>) as usize,
            )
            .as_bool()
            {
                let _ = DestroyWindow(window);
                return Err(windows::core::Error::from_thread());
            }
            Ok(Self {
                window,
                _proxy: proxy,
            })
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        // SAFETY: same thread that installed the subclass, with the proxy still alive.
        unsafe {
            let _ = RemoveWindowSubclass(self.window, Some(receive), 1);
            let _ = DestroyWindow(self.window);
        }
    }
}

fn decode(bytes: &[u8]) -> Option<(u32, Option<CaptureId>)> {
    let (pid, id) = std::str::from_utf8(bytes).ok()?.split_once(':')?;
    let pid = pid.parse().ok().filter(|&pid| pid != 0)?;
    let id = if id.is_empty() {
        None
    } else {
        Some(CaptureId::parse(id)?)
    };
    Some((pid, id))
}

unsafe extern "system" fn receive(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    proxy: usize,
) -> LRESULT {
    if msg == WM_COPYDATA && lp.0 != 0 {
        // SAFETY: Windows marshals WM_COPYDATA for the duration of the call. Only the
        // installed subclass can supply the stable pointer to our host proxy.
        let data = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
        if data.dwData == MAGIC && data.cbData <= 64 {
            let bytes = match data.cbData {
                0 => &[],
                _ if data.lpData.is_null() => return LRESULT(0),
                n => unsafe { std::slice::from_raw_parts(data.lpData.cast(), n as usize) },
            };
            if let Some((pid, id)) = decode(bytes)
                && let Ok(ack) = Signal::named(&ack_name(pid))
            {
                let proxy = unsafe { &*(proxy as *const Proxy<Msg>) };
                return LRESULT(isize::from(proxy.send(Msg::Open(ForwardOpen { id, ack }))));
            }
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn reuse_protocol_keeps_selection_for_plain_open_and_validates_capture_ids() {
        let id = CaptureId::new(1, 2);
        assert_eq!(decode(b"9:"), Some((9, None)));
        assert_eq!(
            decode(format!("9:{}", id.to_text()).as_bytes()),
            Some((9, Some(id)))
        );
        assert_eq!(decode(b"0:"), None);
        assert_eq!(decode(b"invalid"), None);
    }

    #[test]
    fn reuse_waits_for_startup_or_takes_over_after_the_owner_exits() {
        let attempts = std::cell::Cell::new(0);
        let forwarded = claim_or_forward(
            || Ok(None::<()>),
            || attempts.get() == 1,
            || false,
            || attempts.set(attempts.get() + 1),
        );
        assert_eq!(forwarded, Ok(None));
        assert_eq!(attempts.get(), 1);
        let takeover = claim_or_forward(
            || Ok((attempts.get() == 2).then_some(())),
            || false,
            || false,
            || attempts.set(attempts.get() + 1),
        );
        assert_eq!(takeover, Ok(Some(())));
        assert!(claim_or_forward(|| Ok(None::<()>), || false, || true, || panic!()).is_err());
    }

    #[test]
    fn capture_admission_is_required_to_reveal_or_activate() {
        assert_eq!(show_decision(false, true, false), Show::Defer);
        assert_eq!(show_decision(false, false, false), Show::Defer);
        assert_eq!(show_decision(true, true, false), Show::Reveal);
        assert_eq!(show_decision(true, false, false), Show::Activate);
        assert_eq!(show_decision(true, false, true), Show::Stay);
    }

    #[test]
    fn host_acceptance_is_a_separate_signal_from_message_delivery() {
        let ack = Signal::new().unwrap();
        let request = ForwardOpen {
            id: None,
            ack: ack.clone(),
        };
        assert!(!ack.take());
        request.acknowledge();
        assert!(ack.take());
        let lost = ForwardOpen {
            id: None,
            ack: ack.clone(),
        };
        drop(lost);
        assert!(!ack.take());
    }

    #[test]
    fn selection_status_tracks_the_owner_after_multiple_loads() {
        let root =
            std::env::temp_dir().join(format!("mdcap-selection-status-{}", std::process::id()));
        let status = SelectionStatus::new(&root);
        let path = status.0.clone();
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
        let main = scope_name(1, [2; 16], None);
        assert_ne!(main, scope_name(2, [2; 16], None));
        assert_ne!(main, scope_name(1, [3; 16], None));
        assert_ne!(main, scope_name(1, [2; 16], Some("isolated")));
        assert_ne!(
            scope_name(1, [2; 16], Some("A")),
            scope_name(1, [2; 16], Some("a"))
        );
    }
}
