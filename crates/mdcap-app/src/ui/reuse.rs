use super::{CaptureId, Msg};
use mdshared_ui::host::Proxy;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::OsString,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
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

fn endpoint_name(root: &Path, instance: Option<&str>) -> String {
    let mut hash = DefaultHasher::new();
    root.to_string_lossy().to_lowercase().hash(&mut hash);
    instance.map(str::to_ascii_lowercase).hash(&mut hash);
    format!("mdcap-main-{:016x}", hash.finish())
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
    let name = endpoint_name(root, instance);
    let mutex = format!("Local\\{name}");
    let until = Instant::now() + Duration::from_secs(5);
    let claim = claim_or_forward(
        || mdcap::sys::single::claim(&mutex),
        || forward(&name, id, until),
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

fn forward(name: &str, id: Option<CaptureId>, until: Instant) -> bool {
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
    let bytes = id.map_or_else(String::new, CaptureId::to_text);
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
    sent.0 != 0 && response == 1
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

fn decode(bytes: &[u8]) -> Option<Option<CaptureId>> {
    if bytes.is_empty() {
        Some(None)
    } else {
        CaptureId::parse(std::str::from_utf8(bytes).ok()?).map(Some)
    }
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
            if let Some(id) = decode(bytes) {
                let proxy = unsafe { &*(proxy as *const Proxy<Msg>) };
                return LRESULT(isize::from(proxy.send(Msg::Open(id))));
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
        assert_eq!(decode(b""), Some(None));
        assert_eq!(decode(id.to_text().as_bytes()), Some(Some(id)));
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
    fn reuse_scope_includes_library_and_instance() {
        let root = Path::new(r"C:\Library");
        let main = endpoint_name(root, None);
        assert_eq!(main, endpoint_name(Path::new(r"c:\library"), None));
        assert_ne!(main, endpoint_name(root, Some("isolated")));
        assert_ne!(main, endpoint_name(Path::new(r"C:\Other"), None));
    }
}
