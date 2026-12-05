//! Short native hover experiment, using the pointer where the user left it.

use mdcap_model::geom::{Pt, Rect};
use std::{
    cell::RefCell,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{Error, Result, w},
};

const WM_MOUSEHOVER: u32 = 0x02a1;
const WM_MOUSELEAVE: u32 = 0x02a3;

type HoverEvents = (Instant, Vec<(u128, u32)>);

thread_local! {
    static TRACKED: RefCell<Option<HoverEvents>> = const { RefCell::new(None) };
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if matches!(msg, WM_MOUSEMOVE | WM_MOUSELEAVE | WM_MOUSEHOVER) {
        TRACKED.with_borrow_mut(|slot| {
            if let Some((start, events)) = slot {
                events.push((start.elapsed().as_millis(), msg));
            }
        });
        if msg == WM_MOUSEMOVE {
            // SAFETY: The message was sent to this test window by USER.
            unsafe {
                let _ = track(hwnd);
            }
        }
    }
    // SAFETY: These arguments came from USER.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

unsafe fn track(hwnd: HWND) -> Result<()> {
    // SAFETY: The supplied HWND is the owned test fixture.
    unsafe {
        TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_HOVER | TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 65,
        })
    }
}

unsafe extern "system" fn cover_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // SAFETY: Forwards the native window message unchanged.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: Destroy the test window on its owning thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// Reports native hover and leave messages for normal and click-through covers.
pub fn hover_probe() -> Result<Vec<String>> {
    let mut report = Vec::new();
    // SAFETY: All HWNDs and their message pump belong to this test thread.
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let fixture_name = w!("mdcap hover witness");
        let cover_name = w!("mdcap hover cover");
        for (name, procedure) in [
            (fixture_name, Some(window_proc as WindowProc)),
            (cover_name, Some(cover_proc as WindowProc)),
        ] {
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: name,
                lpfnWndProc: procedure,
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(6 as *mut _),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_thread());
            }
        }
        for (label, ex) in [
            ("normal", WINDOW_EX_STYLE(0)),
            ("transparent-layered", WS_EX_LAYERED | WS_EX_TRANSPARENT),
            ("transparent-plain", WS_EX_TRANSPARENT),
        ] {
            let mut pos = POINT::default();
            GetCursorPos(&mut pos)?;
            let bounds = Rect::new(pos.x - 36, pos.y - 36, 72, 72);
            let make = |name, style| {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | style,
                    name,
                    name,
                    WS_POPUP,
                    bounds.x,
                    bounds.y,
                    bounds.w,
                    bounds.h,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .map(Window)
            };
            let fixture = make(fixture_name, WINDOW_EX_STYLE(0))?;
            TRACKED.replace(Some((Instant::now(), Vec::new())));
            let _ = ShowWindow(fixture.0, SW_SHOWNOACTIVATE);
            if WindowFromPoint(pos) != fixture.0 {
                report.push(format!("style={label} skipped: fixture had no native hit"));
                drop(fixture);
                TRACKED.replace(None);
                continue;
            }
            track(fixture.0)?;
            observe(105);
            let cover = make(cover_name, ex)?;
            if ex.contains(WS_EX_LAYERED) {
                SetLayeredWindowAttributes(cover.0, COLORREF(0), 100, LWA_ALPHA)?;
            }
            let _ = ShowWindow(cover.0, SW_SHOWNOACTIVATE);
            let hit = WindowFromPoint(pos);
            let hit_while_covered = hit == fixture.0;
            let hit_is_cover = hit == cover.0;
            let show = TRACKED.with_borrow(|slot| slot.as_ref().unwrap().0.elapsed().as_millis());
            observe(135);
            drop(cover);
            let close = TRACKED.with_borrow(|slot| slot.as_ref().unwrap().0.elapsed().as_millis());
            observe(135);
            let mut end = POINT::default();
            GetCursorPos(&mut end)?;
            let same_position = Pt::new(end.x, end.y) == Pt::new(pos.x, pos.y);
            let (_, events) = TRACKED.replace(None).unwrap();
            let events = events
                .into_iter()
                .map(|(time, msg)| {
                    let msg = match msg {
                        WM_MOUSEHOVER => "hover",
                        WM_MOUSELEAVE => "leave",
                        _ => "move",
                    };
                    format!("{time}:{msg}")
                })
                .collect::<Vec<_>>()
                .join(",");
            report.push(format!("style={label} show_ms={show} close_ms={close} hit_under_cover={hit_while_covered} hit_is_cover={hit_is_cover} same_position={same_position} events={events}"));
        }
    }
    Ok(report)
}

type WindowProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

fn observe(ms: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(ms) {
        crate::flip::pump();
        thread::sleep(Duration::from_millis(5));
    }
}
