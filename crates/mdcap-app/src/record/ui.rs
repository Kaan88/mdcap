//! Recorder-owned, capture-excluded controls. This thread and its timer exist only during a take.
use mdcap_model::{
    geom::Rect,
    recording::{Status, Target},
};
use std::{
    cell::RefCell,
    io,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Stop,
    Discard,
    Answer(bool),
}

type Callback = Box<dyn Fn(Action) + Send>;
struct State {
    target: Target,
    status: Arc<Mutex<Status>>,
    callback: Callback,
    bar: HWND,
    edges: Vec<HWND>,
    scale: i32,
    confirm_visible: bool,
}
thread_local! { static STATE: RefCell<Option<State>> = const { RefCell::new(None) }; }

pub(super) struct Controls {
    status: Arc<Mutex<Status>>,
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}
impl Controls {
    pub(super) fn start(
        target: Target,
        status: Status,
        callback: impl Fn(Action) + Send + 'static,
    ) -> io::Result<Self> {
        let status = Arc::new(Mutex::new(status));
        let shared = status.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("record-controls".into())
            .spawn(move || {
                let result = unsafe { run(target, shared, Box::new(callback), &tx) };
                if let Err(error) = result {
                    let _ = tx.try_send(Err(error.to_string()));
                }
            })?;
        match rx.recv() {
            Ok(Ok(hwnd)) => Ok(Self {
                status,
                hwnd,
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
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
    }
}
impl Drop for Controls {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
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
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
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
fn action_at(x: i32, scale: i32, confirm: bool) -> Option<Action> {
    let x = x * 96 / scale.max(1);
    if (450..535).contains(&x) {
        Some(if confirm {
            Action::Answer(true)
        } else {
            Action::Stop
        })
    } else if (535..650).contains(&x) {
        Some(if confirm {
            Action::Answer(false)
        } else {
            Action::Discard
        })
    } else {
        None
    }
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
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != process.pid {
                return None;
            }
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).ok()?;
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
        return (clamp_x(display.x + (display.w - w) / 2), display.y + gap);
    }
    let below = r.y + r.h + gap;
    let above = r.y - gap - h;
    let y = if below + h <= display.y + display.h {
        below
    } else if above >= display.y {
        above
    } else {
        (display.y + display.h - h).max(display.y)
    };
    (clamp_x(r.x), y)
}
unsafe fn create(class: PCWSTR, transparent: bool) -> windows::core::Result<HWND> {
    unsafe {
        let mut ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        if transparent {
            ex |= WS_EX_TRANSPARENT;
        }
        let hwnd = CreateWindowExW(
            ex,
            class,
            class,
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
        Ok(hwnd)
    }
}
unsafe fn run(
    target: Target,
    status: Arc<Mutex<Status>>,
    callback: Callback,
    tx: &mpsc::SyncSender<Result<isize, String>>,
) -> windows::core::Result<()> {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(None)?.into();
        for (name, proc) in [
            (
                w!("mdcap-record-bar"),
                Some(bar_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            ),
            (
                w!("mdcap-record-edge"),
                Some(edge_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            ),
        ] {
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: name,
                lpfnWndProc: proc,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread());
            }
        }
        let bar = create(w!("mdcap-record-bar"), false)?;
        let mut edges = Vec::new();
        if !matches!(target, Target::Display(_)) {
            for _ in 0..4 {
                match create(w!("mdcap-record-edge"), true) {
                    Ok(edge) => edges.push(edge),
                    Err(e) => {
                        for edge in edges {
                            let _ = DestroyWindow(edge);
                        }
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
            confirm_visible: false,
        }));
        place();
        if SetTimer(Some(bar), 1, 1000, None) == 0 {
            cleanup();
            return Err(windows::core::Error::from_thread());
        }
        let _ = ShowWindow(bar, SW_SHOWNOACTIVATE);
        STATE.with_borrow(|s| {
            if let Some(s) = s {
                for edge in &s.edges {
                    let _ = ShowWindow(*edge, SW_SHOWNOACTIVATE);
                }
            }
        });
        let _ = tx.send(Ok(bar.0 as isize));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        cleanup();
        Ok(())
    }
}
unsafe fn cleanup() {
    unsafe {
        STATE.with_borrow_mut(|s| {
            if let Some(s) = s.take() {
                let _ = KillTimer(Some(s.bar), 1);
                for edge in s.edges {
                    let _ = DestroyWindow(edge);
                }
                let _ = DestroyWindow(s.bar);
            }
        });
    }
}
unsafe fn place() {
    unsafe {
        STATE.with_borrow_mut(|slot| {
            let Some(s) = slot else { return };
            let Some((r, display)) = bounds(s.target) else {
                return;
            };
            let dpi = display.dpi.max(96) as i32;
            s.scale = dpi;
            let unit = |v: i32| (v * dpi + 48) / 96;
            let (w, h) = (unit(650), unit(44));
            let (x, y) = bar_position(s.target, r, display.rect, w, h, unit(8));
            let _ = SetWindowPos(
                s.bar,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            let t = unit(2).max(1);
            for (hwnd, (x, y, w, h)) in s.edges.iter().zip([
                (r.x - t, r.y - t, r.w + 2 * t, t),
                (r.x - t, r.y + r.h, r.w + 2 * t, t),
                (r.x - t, r.y, t, r.h),
                (r.x + r.w, r.y, t, r.h),
            ]) {
                let _ = SetWindowPos(
                    *hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        });
    }
}
unsafe extern "system" fn edge_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let brush = CreateSolidBrush(COLORREF(0x003f3fe8));
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            FillRect(dc, &r, brush);
            let _ = DeleteObject(brush.into());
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
                place();
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                STATE.with_borrow(|slot| {
                    if let Some(s) = slot
                        && let Some(action) = action_at(
                            (l.0 as u32 & 0xffff) as i16 as i32,
                            s.scale,
                            s.confirm_visible,
                        )
                    {
                        (s.callback)(action);
                    }
                });
                return LRESULT(0);
            }
            WM_PAINT => {
                paint(hwnd);
                return LRESULT(0);
            }
            WM_CLOSE => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        let bg = CreateSolidBrush(COLORREF(0x00222222));
        FillRect(dc, &r, bg);
        let _ = DeleteObject(bg.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00ffffff));
        STATE.with_borrow_mut(|slot| {
            if let Some(s) = slot {
                let status = s.status.lock().unwrap_or_else(|e| e.into_inner());
                s.confirm_visible = status.discard_confirmation.is_some();
                let unit = |v| v * s.scale / 96;
                let font = CreateFontW(
                    -unit(13),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    DEFAULT_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                let previous = SelectObject(dc, font.into());
                let text = format!(
                    "{}    {}    Drops {}    Saved {}    Sound {}",
                    format_time(status.elapsed_100ns),
                    format_size(status.durable.bytes),
                    status.dropped_frames,
                    format_time(status.durable.end_100ns),
                    status
                        .sound_level
                        .map_or("--".to_string(), |n| format!("{n}%"))
                );
                SetTextColor(dc, COLORREF(0x003f3fe8));
                let mut dot = RECT {
                    left: unit(10),
                    top: 0,
                    right: unit(28),
                    bottom: r.bottom,
                };
                draw(dc, "●", &mut dot);
                SetTextColor(dc, COLORREF(0x00ffffff));
                let mut left = RECT {
                    left: unit(28),
                    top: 0,
                    right: unit(445),
                    bottom: r.bottom,
                };
                draw(dc, &text, &mut left);
                let labels = if s.confirm_visible {
                    ["Confirm", "Cancel"]
                } else {
                    ["Stop", "Discard"]
                };
                for (i, label) in labels.iter().enumerate() {
                    let x = if i == 0 { 450 } else { 535 };
                    let mut boxr = RECT {
                        left: unit(x),
                        top: unit(4),
                        right: unit(if i == 0 { 530 } else { 645 }),
                        bottom: r.bottom - unit(4),
                    };
                    let brush =
                        CreateSolidBrush(COLORREF(if i == 0 { 0x0030309d } else { 0x00444444 }));
                    FillRect(dc, &boxr, brush);
                    let _ = DeleteObject(brush.into());
                    boxr.left += unit(8);
                    draw(dc, label, &mut boxr);
                }
                let _ = SelectObject(dc, previous);
                let _ = DeleteObject(font.into());
            }
        });
        let _ = EndPaint(hwnd, &ps);
    }
}
unsafe fn draw(dc: HDC, text: &str, rect: &mut RECT) {
    unsafe {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(
            dc,
            &mut wide,
            rect,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatting() {
        assert_eq!(format_time(0), "00:00");
        assert_eq!(format_time(36_610_000_000), "1:01:01");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1048576), "1.0 MB");
    }
    #[test]
    fn buttons_confirm_and_cancel() {
        assert_eq!(action_at(460, 96, false), Some(Action::Stop));
        assert_eq!(action_at(550, 96, false), Some(Action::Discard));
        assert_eq!(action_at(690, 144, true), Some(Action::Answer(true)));
        assert_eq!(action_at(550, 96, true), Some(Action::Answer(false)));
        assert_eq!(action_at(100, 96, true), None);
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
    }
}
