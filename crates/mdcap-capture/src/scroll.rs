//! The system's side of a scrolling capture: the region copied again and again, the few keys
//! that work without focus, and wheel turns for one window.

use mdcap_model::geom::{Pt, Rect};
use std::{ffi::c_void, ptr, slice};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, WPARAM},
        Graphics::Gdi::*,
        System::Threading::GetCurrentProcessId,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{Error, Result},
};

/// One region of the desktop, copied into the same bitmap each time.
///
/// The copy is GDI's, as the frozen picture is: it needs no graphics device, starts at once
/// and gives the pixels the compositor shows. mdcap's own windows are left out of it, because
/// each of them is excluded from captures or is not made at all. The pointer is not in it
/// either. Windows that present in HDR come out as wrong as they do in the frozen picture.
///
/// Make and use it on one thread.
pub struct RegionCopy {
    rect: Rect,
    screen: HDC,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *const u32,
    len: usize,
    settled: Vec<u32>,
}

impl RegionCopy {
    /// Prepares the bitmap for a region in desktop device pixels.
    pub fn new(rect: Rect) -> Result<Self> {
        let len = usize::try_from(rect.w)
            .ok()
            .zip(usize::try_from(rect.h).ok())
            .and_then(|(w, h)| w.checked_mul(h))
            .filter(|&len| len > 0 && len.checked_mul(4).is_some())
            .ok_or_else(|| Error::new(E_INVALIDARG, "Empty region"))?;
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
        // SAFETY: The section matches the size just checked. Every object made here is
        // released on each failure path, or by Drop once it is in `copy`.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(Error::from_thread());
            }
            let dc = CreateCompatibleDC(Some(screen));
            if dc.is_invalid() {
                let error = Error::from_thread();
                ReleaseDC(None, screen);
                return Err(error);
            }
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = match CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    let _ = DeleteDC(dc);
                    ReleaseDC(None, screen);
                    return Err(error);
                }
            };
            Ok(Self {
                rect,
                screen,
                dc,
                bitmap,
                old: SelectObject(dc, bitmap.into()),
                bits: bits.cast(),
                len,
                settled: Vec::with_capacity(len),
            })
        }
    }

    fn blit(&self) -> Result<()> {
        let r = self.rect;
        // SAFETY: The DCs and the section are this value's own. GdiFlush ends the write to the
        // section before its caller reads `self.bits`.
        unsafe {
            // Without CAPTUREBLT: the compositor's picture has layered windows in it anyway,
            // and with the flag Windows hides and shows the pointer for every copy.
            BitBlt(
                self.dc,
                0,
                0,
                r.w,
                r.h,
                Some(self.screen),
                r.x,
                r.y,
                SRCCOPY,
            )?;
            GdiFlush().ok()
        }
    }

    /// Copies what the region shows now: XRGB words, rows from the top.
    ///
    /// When the picture changed since the previous copy, re-checks across a short pause so an
    /// unbuffered GDI paint or software compositor blit caught halfway through can finish.
    pub fn take(&mut self) -> Result<&[u32]> {
        self.blit()?;
        // SAFETY: `self.bits` points to `self.len` initialized `u32` pixels in the DIB section,
        // and `&mut self` ensures no concurrent `blit` while the slice is borrowed.
        let first = unsafe { slice::from_raw_parts(self.bits, self.len) };
        if self.settled.is_empty() || first != self.settled.as_slice() {
            if self.settled.is_empty() {
                self.settled.extend_from_slice(first);
            } else {
                self.settled.copy_from_slice(first);
            }
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_millis(2));
                self.blit()?;
                let next = unsafe { slice::from_raw_parts(self.bits, self.len) };
                if next == self.settled.as_slice() {
                    break;
                }
                self.settled.copy_from_slice(next);
            }
        }
        Ok(unsafe { slice::from_raw_parts(self.bits, self.len) })
    }
}

impl Drop for RegionCopy {
    fn drop(&mut self) {
        // SAFETY: These objects were made by `new` on this thread and are released once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
            ReleaseDC(None, self.screen);
        }
    }
}

/// Why a wheel turn was not made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelError {
    /// Another window is at the point now, or the window is gone.
    Window,
    /// The window belongs to a program with more rights, which takes no messages from here.
    Refused,
}

/// The one window that gets wheel turns: the one at a point when this was made.
///
/// A turn is a message to that window and not input to the system, so it can reach no other
/// window, wherever the pointer and the focus are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WheelTarget {
    window: isize,
    at: Pt,
}

impl WheelTarget {
    /// The window shown at a desktop position, or `None` when there is none or it is mdcap's: a
    /// window of this process, or a pin, which another one holds and would zoom.
    pub fn at(at: Pt) -> Option<Self> {
        let window = window_at(at)?;
        let mut process = 0;
        // SAFETY: These calls only read, and accept a handle that is no longer valid.
        let own = unsafe {
            GetWindowThreadProcessId(HWND(window as *mut c_void), Some(&mut process));
            GetCurrentProcessId()
        };
        (process != 0 && process != own || cfg!(feature = "test-hooks"))
            .then_some(())
            .filter(|()| !crate::pins::is_pin(HWND(window as *mut c_void)))
            .map(|()| Self { window, at })
    }

    /// Turns the wheel one notch down over the window, if it is still the one at the point.
    pub fn turn_down(&self) -> std::result::Result<(), WheelError> {
        if window_at(self.at) != Some(self.window) {
            return Err(WheelError::Window);
        }
        let notch = -(WHEEL_DELTA as i32);
        let wheel = WPARAM(((notch as u32) << 16) as usize);
        let place = LPARAM(
            ((self.at.y as u32 & 0xffff) << 16 | (self.at.x as u32 & 0xffff)) as i32 as isize,
        );
        // SAFETY: Posts plain values. A handle that has gone since is refused by the call.
        unsafe {
            PostMessageW(
                Some(HWND(self.window as *mut c_void)),
                WM_MOUSEWHEEL,
                wheel,
                place,
            )
        }
        .map_err(|error| {
            if error.code() == ERROR_ACCESS_DENIED.to_hresult() {
                WheelError::Refused
            } else {
                WheelError::Window
            }
        })
    }
}

/// The deepest window at a point. Windows that let the pointer through are looked through.
fn window_at(at: Pt) -> Option<isize> {
    // SAFETY: A read-only query about a point.
    let window = unsafe { WindowFromPoint(POINT { x: at.x, y: at.y }) };
    (!window.is_invalid()).then_some(window.0 as isize)
}

#[cfg(feature = "test-hooks")]
pub use fixture::ScrollingWindow;

/// A window that shows a page and scrolls it, for the test of the real path.
#[cfg(feature = "test-hooks")]
mod fixture {
    use super::*;
    use std::{
        cell::RefCell,
        sync::{
            Arc,
            atomic::{AtomicIsize, AtomicUsize, Ordering},
            mpsc,
        },
        thread::JoinHandle,
    };
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, LRESULT},
            System::LibraryLoader::GetModuleHandleW,
        },
        core::w,
    };

    const SCROLL_TO: u32 = WM_APP + 7;
    /// How far one notch of the wheel scrolls.
    const NOTCH: usize = 90;

    struct State {
        page: Vec<u32>,
        width: usize,
        height: usize,
        top: Arc<AtomicUsize>,
    }

    thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

    /// A topmost popup of this process on a thread of its own. It never becomes active, and it
    /// is part of screen copies.
    pub struct ScrollingWindow {
        window: Arc<AtomicIsize>,
        top: Arc<AtomicUsize>,
        thread: Option<JoinHandle<()>>,
    }

    impl ScrollingWindow {
        /// Shows the first rows of `page`, XRGB rows as wide as `rect`.
        pub fn show(rect: Rect, page: Vec<u32>) -> Self {
            let window = Arc::new(AtomicIsize::new(0));
            let top = Arc::new(AtomicUsize::new(0));
            let (ready, shown) = mpsc::channel();
            let (own, place) = (Arc::clone(&window), Arc::clone(&top));
            let thread = std::thread::spawn(move || {
                STATE.set(Some(State {
                    page,
                    width: rect.w as usize,
                    height: rect.h as usize,
                    top: place,
                }));
                // SAFETY: The window, its class and its queue are this thread's own.
                unsafe {
                    let _ =
                        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
                    let class = w!("mdcap scrolling test window");
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(proc),
                        hInstance: instance,
                        lpszClassName: class,
                        ..Default::default()
                    });
                    let window = CreateWindowExW(
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                        class,
                        w!("Scrolling test"),
                        WS_POPUP,
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        None,
                        None,
                        Some(instance),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                    let _ = UpdateWindow(window);
                    own.store(window.0 as isize, Ordering::Release);
                    let _ = ready.send(());
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, None, 0, 0).as_bool() {
                        DispatchMessageW(&message);
                    }
                    let _ = UnregisterClassW(class, Some(instance));
                }
            });
            shown.recv().expect("the test window");
            Self {
                window,
                top,
                thread: Some(thread),
            }
        }

        /// The page's row at the top of the window.
        pub fn top(&self) -> usize {
            self.top.load(Ordering::Acquire)
        }

        /// Scrolls to a row, as dragging the scroll bar does. Answers once it is drawn.
        pub fn scroll_to(&self, top: usize) {
            self.send(SCROLL_TO, top);
            crate::wait_for_composition();
        }

        fn send(&self, message: u32, value: usize) {
            let window = HWND(self.window.load(Ordering::Acquire) as *mut c_void);
            // SAFETY: The window lives until this value is dropped; the message holds a number.
            unsafe { SendMessageW(window, message, Some(WPARAM(value)), None) };
        }
    }

    impl Drop for ScrollingWindow {
        fn drop(&mut self) {
            self.send(WM_CLOSE, 0);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    unsafe extern "system" fn proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let scroll = |to: &dyn Fn(usize) -> usize| {
            STATE.with_borrow(|state| {
                let Some(state) = state else { return };
                let last = state.page.len() / state.width - state.height;
                state.top.store(
                    to(state.top.load(Ordering::Acquire)).min(last),
                    Ordering::Release,
                );
            });
            // SAFETY: The window belongs to this thread. The whole of it is drawn again.
            unsafe {
                let _ = InvalidateRect(Some(window), None, false);
                let _ = UpdateWindow(window);
            }
            LRESULT(0)
        };
        match message {
            SCROLL_TO => scroll(&|_| w.0),
            WM_MOUSEWHEEL => {
                let down = ((w.0 >> 16) as u16 as i16) < 0;
                scroll(&|top| {
                    if down {
                        top + NOTCH
                    } else {
                        top.saturating_sub(NOTCH)
                    }
                })
            }
            WM_PAINT => {
                STATE.with_borrow(|state| {
                    let Some(state) = state else { return };
                    let top = state.top.load(Ordering::Acquire);
                    let rows = &state.page[top * state.width..][..state.height * state.width];
                    let info = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: state.width as i32,
                            biHeight: -(state.height as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    // SAFETY: The rows match the header and are only read. The paint is ended.
                    unsafe {
                        let mut paint = PAINTSTRUCT::default();
                        let dc = BeginPaint(window, &mut paint);
                        SetDIBitsToDevice(
                            dc,
                            0,
                            0,
                            state.width as u32,
                            state.height as u32,
                            0,
                            0,
                            0,
                            state.height as u32,
                            rows.as_ptr().cast(),
                            &info,
                            DIB_RGB_COLORS,
                        );
                        let _ = GdiFlush();
                        let _ = EndPaint(window, &paint);
                    }
                });
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_DESTROY => {
                // SAFETY: Ends this thread's own loop.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // SAFETY: The arguments are passed on as Windows gave them.
            _ => unsafe { DefWindowProcW(window, message, w, l) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_region_is_refused() {
        for rect in [
            Rect::default(),
            Rect::new(0, 0, -4, 4),
            Rect::new(0, 0, 4, 0),
        ] {
            assert!(RegionCopy::new(rect).is_err());
        }
    }

    #[test]
    fn a_target_whose_window_is_no_longer_at_the_point_gets_nothing() {
        let target = WheelTarget {
            window: 1,
            at: Pt::new(-30_000, -30_000),
        };
        assert_eq!(target.turn_down(), Err(WheelError::Window));
        assert_eq!(WheelTarget::at(Pt::new(-30_000, -30_000)), None);
    }
}
