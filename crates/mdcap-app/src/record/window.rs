//! Picker identity, capture setup and WinEvent monitoring for a followed window.

use super::{Reason, Rect, WorkerEvent, diagnostic, io_diagnostic};
use mdcap_media::{Pixel, WindowItem, WindowOptions, WindowSource, reason_for_error};
use mdcap_model::recording::ProcessIdentity;
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::{
            DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
            EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_MINIMIZESTART, GetMessageW, MSG, OBJID_WINDOW, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, WINEVENT_OUTOFCONTEXT, WM_QUIT,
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
        send: impl Fn(WorkerEvent) + Send + 'static,
    ) -> Result<WindowWatch, Reason> {
        WindowWatch::start(self.handle, self.process.pid, send)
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
    thread_id: u32,
    destroyed: Arc<AtomicBool>,
}

struct Callback {
    handle: usize,
    destroyed: Arc<AtomicBool>,
    send: Box<dyn Fn(WorkerEvent)>,
}

thread_local! {
    static CALLBACK: RefCell<Option<Callback>> = const { RefCell::new(None) };
}

impl WindowWatch {
    fn start(
        handle: usize,
        pid: u32,
        send: impl Fn(WorkerEvent) + Send + 'static,
    ) -> Result<Self, Reason> {
        let destroyed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&destroyed);
        let (ready, started) = mpsc::sync_channel(0);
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
                    let result = [
                        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                        (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
                        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
                    ]
                    .into_iter()
                    .try_for_each(|(first, last)| {
                        let hook = SetWinEventHook(
                            first,
                            last,
                            None,
                            Some(win_event),
                            pid,
                            0,
                            WINEVENT_OUTOFCONTEXT,
                        );
                        if hook.is_invalid() {
                            return Err(windows::core::Error::from_thread());
                        }
                        hooks.push(hook);
                        Ok(())
                    });
                    let installed = result.is_ok();
                    if ready.send(result.map(|()| GetCurrentThreadId())).is_ok() && installed {
                        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                            DispatchMessageW(&msg);
                        }
                    }
                    for hook in hooks {
                        let _ = UnhookWinEvent(hook);
                    }
                }
            })
            .map_err(|e| io_diagnostic("start window monitor", e))?;
        let thread_id = started
            .recv_timeout(Duration::from_secs(1))
            .map_err(|e| diagnostic("start window monitor", e))?
            .map_err(|e| diagnostic("hook window events", e))?;
        Ok(Self {
            thread_id,
            destroyed,
        })
    }

    pub(super) fn destroyed(&self) -> bool {
        self.destroyed.load(Ordering::Acquire)
    }
}

impl Drop for WindowWatch {
    fn drop(&mut self) {
        // SAFETY: The queue exists before start returns. Teardown happens on the hook thread.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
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
    _: u32,
) {
    CALLBACK.with_borrow(|slot| {
        if let Some(callback) = slot
            && !callback.destroyed.load(Ordering::Relaxed)
            && let Some(event) = classify(event, callback.handle, hwnd.0 as usize, object, child)
        {
            if event == WorkerEvent::TargetClosed {
                callback.destroyed.store(true, Ordering::Release);
            }
            (callback.send)(event);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
