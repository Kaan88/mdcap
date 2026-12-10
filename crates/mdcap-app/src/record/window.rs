//! Picker identity and capture setup for a followed window.

use super::{Reason, Rect, diagnostic};
use mdcap_media::{Pixel, WindowItem, WindowOptions, WindowSource, reason_for_error};
use mdcap_model::recording::ProcessIdentity;
use windows::Win32::Foundation::HWND;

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
        let target = Self { handle, process, item };
        let bounds = target.bounds()?;
        Ok((target, bounds))
    }

    pub(super) fn bounds(&self) -> Result<Rect, Reason> {
        self.check_identity()?;
        let result = mdcap_capture::recording_window_bounds(self.handle);
        self.check_identity()?;
        let mut bounds = result.map_err(|e| diagnostic("window bounds", e))?;
        let (w, h) = self.item.size()
            .map_err(|e| reason_for_error(&e).unwrap_or_else(|| diagnostic("window size", e)))?;
        bounds.w = w as i32;
        bounds.h = h as i32;
        Ok(bounds)
    }

    pub(super) fn prepare(&self, pointer: bool) -> Result<WindowSource, Reason> {
        self.check_identity()?;
        let prepared = WindowSource::prepare_bound(WindowOptions {
            hwnd: self.hwnd(),
            pid: self.process.pid,
            pointer,
            // R6's video processor accepts BGRA for aspect-preserving downscaling.
            pixel: Pixel::Bgra8,
            hide_border: true,
        }, &self.item);
        self.check_identity()?;
        prepared
            .map_err(|e| reason_for_error(&e).unwrap_or_else(|| diagnostic("prepare capture", e)))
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
