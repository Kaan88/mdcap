//! Picker identity, capture setup and WinEvent monitoring for a followed window.

use super::{Reason, Rect, WorkerEvent, diagnostic, io_diagnostic};
use mdcap_media::{Pixel, WindowItem, WindowOptions, WindowSource, reason_for_error};
use mdcap_model::recording::ProcessIdentity;
use std::{
    cell::RefCell,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::{FILETIME, HANDLE, HWND, WAIT_OBJECT_0},
    System::{
        SystemInformation::GetTickCount64,
        Threading::{
            CreateEventW, GetProcessTimes, INFINITE, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SetEvent, WaitForSingleObject,
        },
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::{
            DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
            EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_MINIMIZESTART, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
            OBJID_WINDOW, PM_NOREMOVE, PM_REMOVE, PeekMessageW, QS_ALLINPUT, WINEVENT_OUTOFCONTEXT,
            WM_QUIT,
        },
    },
};

pub(super) struct WindowTarget {
    handle: usize,
    process: ProcessIdentity,
    item: WindowItem,
}

impl WindowTarget {
    pub(super) fn resolve(handle: u64, process: ProcessIdentity) -> Result<(Self, Rect), Reason> {
        let handle = usize::try_from(handle).map_err(|_| Reason::TargetClosed)?;
        if mdcap_capture::window_process_created(handle, process.pid) != Some(process.created_at) {
            return Err(Reason::TargetClosed);
        }
        let item = WindowItem::bind(HWND(handle as *mut _), process.pid)
            .map_err(|e| reason_for_error(&e).unwrap_or_else(|| diagnostic("bind window", e)))?;
        let target = Self {
            handle,
            process,
            item,
        };
        let bounds = target.bounds()?;
        Ok((target, bounds))
    }

    pub(super) fn bounds(&self) -> Result<Rect, Reason> {
        self.check_identity()?;
        let result = mdcap_capture::recording_window_bounds(self.handle);
        self.check_identity()?;
        let mut bounds = result.map_err(|e| diagnostic("window bounds", e))?;
        let (w, h) = self
            .item
            .size()
            .map_err(|e| reason_for_error(&e).unwrap_or_else(|| diagnostic("window size", e)))?;
        bounds.w = w as i32;
        bounds.h = h as i32;
        Ok(bounds)
    }

    pub(super) fn check_available(&self) -> Result<(), Reason> {
        self.check_identity()?;
        self.item
            .check_available()
            .map_err(|e| reason_for_error(&e).unwrap_or_else(|| diagnostic("check window", e)))
    }

    pub(super) fn prepare(
        &self,
        pointer: bool,
        canvas: Option<(u32, u32)>,
    ) -> Result<WindowSource, Reason> {
        self.check_identity()?;
        let prepared = WindowSource::prepare_bound_on_canvas(
            WindowOptions {
                hwnd: self.hwnd(),
                pid: self.process.pid,
                pointer,
                // R6's video processor accepts BGRA for aspect-preserving downscaling.
                pixel: Pixel::Bgra8,
                hide_border: true,
            },
            &self.item,
            canvas,
        );
        self.check_identity()?;
        prepared
            .map_err(|e| reason_for_error(&e).unwrap_or_else(|| diagnostic("prepare capture", e)))
    }

    pub(super) fn watch(
        &self,
        send: impl Fn(Notification) + Send + 'static,
    ) -> Result<WindowWatch, Reason> {
        WindowWatch::start(self.handle, self.process, send)
    }

    pub(super) fn wake_on_close(&self, wake: impl FnOnce() + Send + 'static) {
        self.item.wake_on_close(wake);
    }

    fn hwnd(&self) -> HWND {
        HWND(self.handle as *mut _)
    }

    fn check_identity(&self) -> Result<(), Reason> {
        if mdcap_capture::window_process_created(self.handle, self.process.pid)
            == Some(self.process.created_at)
        {
            Ok(())
        } else {
            Err(Reason::TargetClosed)
        }
    }
}

pub(super) struct WindowWatch {
    stop: Arc<OwnedHandle>,
    done: mpsc::Receiver<()>,
    destroyed: Arc<AtomicBool>,
}

pub(super) enum Notification {
    MinimizedAt(u64),
    Closed,
    MonitorFailed(Reason),
}

pub(in super::super) fn ticks() -> u64 {
    // SAFETY: This query has no pointer arguments and uses the WinEvent uptime clock.
    unsafe { GetTickCount64() }
}

fn event_ticks(wrapped: u32, now: u64) -> u64 {
    now.saturating_sub(u64::from((now as u32).wrapping_sub(wrapped)))
}

struct Callback {
    handle: usize,
    destroyed: Arc<AtomicBool>,
    send: Box<dyn Fn(Notification)>,
}

thread_local! {
    static CALLBACK: RefCell<Option<Callback>> = const { RefCell::new(None) };
}

impl WindowWatch {
    fn start(
        handle: usize,
        identity: ProcessIdentity,
        send: impl Fn(Notification) + Send + 'static,
    ) -> Result<Self, Reason> {
        let destroyed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&destroyed);
        let (ready, started) = mpsc::sync_channel(0);
        let (finished, done) = mpsc::channel();
        // SAFETY: The unnamed event handle is owned by both ends until the thread exits.
        let stop = unsafe {
            let stop = CreateEventW(None, true, false, None)
                .map_err(|e| diagnostic("create window monitor stop event", e))?;
            Arc::new(OwnedHandle::from_raw_handle(stop.0))
        };
        let thread_stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("record-window".into())
            .spawn(move || {
                CALLBACK.replace(Some(Callback {
                    handle,
                    destroyed: flag,
                    send: Box::new(send),
                }));
                // SAFETY: The message queue and out-of-context hooks belong to this thread.
                unsafe {
                    let mut msg = MSG::default();
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    let mut hooks = Vec::new();
                    let mut hook_error = None;
                    for (event, process) in hook_events(identity.pid) {
                        let hook = SetWinEventHook(
                            event,
                            event,
                            None,
                            Some(win_event),
                            process,
                            0,
                            WINEVENT_OUTOFCONTEXT,
                        );
                        if hook.is_invalid() {
                            hook_error.get_or_insert_with(windows::core::Error::from_thread);
                        } else {
                            hooks.push(hook);
                        }
                    }
                    // Some WGC items only signal Closed after a session starts. Waiting
                    // on the target process handles exits even before any media exists.
                    let process = match open_target_process(identity) {
                        Ok(process) => Some(process),
                        Err(reason) => {
                            eprintln!(
                                "record: window process wait unavailable for PID {}: {reason:?}",
                                identity.pid
                            );
                            None
                        }
                    };
                    if ready.send(()).is_ok() {
                        if let Some(error) = hook_error {
                            publish(Notification::MonitorFailed(diagnostic(
                                "hook window events",
                                error,
                            )));
                        }
                        let mut handles = vec![HANDLE(thread_stop.as_raw_handle())];
                        if let Some(process) = &process {
                            handles.push(HANDLE(process.as_raw_handle()));
                        }
                        match pump(&handles, &mut msg) {
                            Ok(true) => publish(Notification::Closed),
                            Ok(false) => {}
                            Err(reason) => publish(Notification::MonitorFailed(reason)),
                        }
                    }
                    for hook in hooks {
                        let _ = UnhookWinEvent(hook);
                    }
                }
                let _ = finished.send(());
            })
            .map_err(|e| io_diagnostic("start window monitor", e))?;
        started
            .recv_timeout(Duration::from_secs(1))
            .map_err(|e| diagnostic("start window monitor", e))?;
        Ok(Self {
            stop,
            done,
            destroyed,
        })
    }

    pub(super) fn destroyed(&self) -> bool {
        self.destroyed.load(Ordering::Acquire)
    }
}

impl Drop for WindowWatch {
    fn drop(&mut self) {
        // SAFETY: The event remains owned while the hook thread unwinds.
        if unsafe { SetEvent(HANDLE(self.stop.as_raw_handle())) }.is_ok()
            && self.done.recv_timeout(Duration::from_millis(250))
                != Err(mpsc::RecvTimeoutError::Timeout)
        {
            return;
        }
        eprintln!("record: window monitor did not acknowledge shutdown");
    }
}

fn open_target_process(identity: ProcessIdentity) -> Result<OwnedHandle, Reason> {
    // SAFETY: OpenProcess returns an owned handle, retained for both the identity check and wait.
    let process = unsafe {
        let handle = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            identity.pid,
        )
        .map_err(|e| diagnostic("open target process", e))?;
        OwnedHandle::from_raw_handle(handle.0)
    };
    let created_at = process_creation_time(&process)
        .map_err(|e| diagnostic("query target process creation time", e))?;
    if created_at != identity.created_at {
        return Err(Reason::TargetClosed);
    }
    Ok(process)
}

fn process_creation_time(process: &impl AsRawHandle) -> windows::core::Result<u64> {
    let [mut born, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: The borrowed process handle stays live and the output pointers are valid.
    unsafe {
        GetProcessTimes(
            HANDLE(process.as_raw_handle()),
            &mut born,
            &mut exited,
            &mut kernel,
            &mut user,
        )?;
    }
    Ok((u64::from(born.dwHighDateTime) << 32) | u64::from(born.dwLowDateTime))
}

fn hook_events(pid: u32) -> [(u32, u32); 4] {
    [
        (EVENT_SYSTEM_MINIMIZESTART, 0),
        (EVENT_OBJECT_CLOAKED, 0),
        (EVENT_OBJECT_HIDE, pid),
        (EVENT_OBJECT_DESTROY, pid),
    ]
}

fn pump(handles: &[HANDLE], msg: &mut MSG) -> Result<bool, Reason> {
    // SAFETY: This thread owns the queue and keeps both event and process handles alive.
    unsafe {
        loop {
            let wait = MsgWaitForMultipleObjectsEx(
                Some(handles),
                INFINITE,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
            if wait == WAIT_OBJECT_0 {
                return Ok(false);
            }
            if handles.len() == 2 && wait.0 == WAIT_OBJECT_0.0 + 1 {
                return Ok(true);
            }
            if wait.0 != WAIT_OBJECT_0.0 + handles.len() as u32 {
                return Err(diagnostic(
                    "wait for window events",
                    windows::core::Error::from_thread(),
                ));
            }
            while PeekMessageW(msg, None, 0, 0, PM_REMOVE).as_bool() {
                if WaitForSingleObject(handles[0], 0) == WAIT_OBJECT_0 {
                    return Ok(false);
                }
                if handles.len() == 2 && WaitForSingleObject(handles[1], 0) == WAIT_OBJECT_0 {
                    return Ok(true);
                }
                if msg.message == WM_QUIT {
                    return Err(diagnostic(
                        "wait for window events",
                        "Monitor received WM_QUIT",
                    ));
                }
                DispatchMessageW(msg);
            }
        }
    }
}

fn publish(event: Notification) {
    CALLBACK.with_borrow(|slot| {
        if let Some(callback) = slot {
            (callback.send)(event);
        }
    });
}

fn classify(
    event: u32,
    target: usize,
    handle: usize,
    object: i32,
    child: i32,
) -> Option<WorkerEvent> {
    if handle != target || object != OBJID_WINDOW.0 || child != 0 {
        return None;
    }
    match event {
        EVENT_SYSTEM_MINIMIZESTART | EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED => {
            Some(WorkerEvent::TargetMinimized)
        }
        EVENT_OBJECT_DESTROY => Some(WorkerEvent::TargetClosed),
        // A restore only makes a future explicit Resume possible.
        EVENT_SYSTEM_MINIMIZEEND | EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED => None,
        _ => None,
    }
}

unsafe extern "system" fn win_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    time: u32,
) {
    CALLBACK.with_borrow(|slot| {
        if let Some(callback) = slot
            && !callback.destroyed.load(Ordering::Relaxed)
            && let Some(event) = classify(event, callback.handle, hwnd.0 as usize, object, child)
        {
            let event = if event == WorkerEvent::TargetClosed {
                callback.destroyed.store(true, Ordering::Release);
                Notification::Closed
            } else {
                Notification::MinimizedAt(event_ticks(time, ticks()))
            };
            (callback.send)(event);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r16b_monitor_hooks_only_pause_and_close_edges() {
        assert_eq!(
            hook_events(37),
            [
                (EVENT_SYSTEM_MINIMIZESTART, 0),
                (EVENT_OBJECT_CLOAKED, 0),
                (EVENT_OBJECT_HIDE, 37),
                (EVENT_OBJECT_DESTROY, 37),
            ]
        );
        assert_eq!(event_ticks(u32::MAX, (1 << 32) + 2), u64::from(u32::MAX));
    }

    #[test]
    fn r16b_monitor_stop_event_joins_the_idle_pump() {
        let (pid, created_at) = mdcap_capture::process_identity().unwrap();
        let watch =
            WindowWatch::start(usize::MAX, ProcessIdentity { pid, created_at }, |_| {}).unwrap();
        // SAFETY: The event is kept alive by the monitor.
        unsafe { SetEvent(HANDLE(watch.stop.as_raw_handle())) }.unwrap();
        assert!(watch.done.recv_timeout(Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn r16b_monitor_process_exit_wakes_without_any_matching_window() {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/c", "pause"])
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (send, received) = mpsc::channel();
        let identity = ProcessIdentity {
            pid: child.id(),
            created_at: process_creation_time(&child).unwrap(),
        };
        let watch = WindowWatch::start(usize::MAX, identity, move |event| {
            let _ = send.send(event);
        });
        let killed = child.kill();
        let reaped = child.wait();
        let _watch = watch.unwrap();
        killed.unwrap();
        reaped.unwrap();
        match received.recv_timeout(Duration::from_secs(2)) {
            Ok(Notification::Closed) => {}
            Ok(Notification::MonitorFailed(reason)) => panic!("{reason:?}"),
            Ok(Notification::MinimizedAt(_)) => panic!("no window matched"),
            Err(error) => panic!("process exit did not wake the monitor: {error}"),
        }
    }

    #[test]
    fn r16b_process_wait_rejects_a_mismatched_creation_time() {
        let (pid, created_at) = mdcap_capture::process_identity().unwrap();
        assert!(open_target_process(ProcessIdentity { pid, created_at }).is_ok());
        assert!(matches!(
            open_target_process(ProcessIdentity {
                pid,
                created_at: created_at ^ 1
            }),
            Err(Reason::TargetClosed)
        ));
    }

    #[test]
    fn only_the_target_window_minimizes_and_restore_leaves_it_paused() {
        for event in [
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_OBJECT_HIDE,
            EVENT_OBJECT_CLOAKED,
        ] {
            assert_eq!(
                classify(event, 1, 1, OBJID_WINDOW.0, 0),
                Some(WorkerEvent::TargetMinimized)
            );
            assert_eq!(classify(event, 1, 2, OBJID_WINDOW.0, 0), None);
            assert_eq!(classify(event, 1, 1, OBJID_WINDOW.0, 1), None);
            assert_eq!(classify(event, 1, 1, -4, 0), None);
        }
        for event in [
            EVENT_SYSTEM_MINIMIZEEND,
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_UNCLOAKED,
        ] {
            assert_eq!(classify(event, 1, 1, OBJID_WINDOW.0, 0), None);
        }
        assert_eq!(
            classify(EVENT_OBJECT_DESTROY, 1, 1, OBJID_WINDOW.0, 0),
            Some(WorkerEvent::TargetClosed)
        );
        assert_eq!(
            classify(EVENT_OBJECT_DESTROY, 1, 2, OBJID_WINDOW.0, 0),
            None
        );
    }
}
