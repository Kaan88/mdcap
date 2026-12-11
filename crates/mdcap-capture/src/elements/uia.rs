use std::{ffi::c_void, time::Duration};

use mdcap_model::geom::Rect;
use windows::{
    Win32::{
        Foundation::{CloseHandle, E_ABORT, HANDLE, HWND, RECT, S_OK},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{Com::*, Threading::*},
        UI::{Accessibility::*, HiDpi::*, WindowsAndMessaging::*},
    },
    core::{Error, Result},
};

use super::{Element, geometry::append_pieces, worker::Attempt};
use crate::Window;

pub(super) fn query(window: Window, visible: &[Rect], attempt: &Attempt) -> Option<Vec<Element>> {
    let hwnd = HWND(window.identity.0 as *mut c_void);
    attempt.time_left()?;
    if !may_query(hwnd, window.identity.1) {
        return None;
    }
    let elements = read(hwnd, window.rect, visible, attempt).ok()?;
    same_window(hwnd, window.identity.1).then_some(elements)
}

fn same_window(hwnd: HWND, expected: u32) -> bool {
    let mut pid = 0;
    // SAFETY: The handle is borrowed and the process ID output is writable stack storage.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid)) != 0
            && pid == expected
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
    }
}

fn may_query(hwnd: HWND, pid: u32) -> bool {
    // SAFETY: This is the process ID of the caller and requires no handle.
    if pid == unsafe { GetCurrentProcessId() } || !same_window(hwnd, pid) {
        return false;
    }
    is_unelevated(pid).is_ok_and(|unelevated| unelevated)
}

fn is_unelevated(pid: u32) -> Result<bool> {
    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: The successful open transferred this handle to the guard.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    // SAFETY: Both handles are owned after a successful open and are closed by their guards.
    // The token query receives a correctly sized buffer for TokenElevation.
    unsafe {
        let process = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
        let mut token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut token)?;
        let token = OwnedHandle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )?;
        Ok(elevation.TokenIsElevated == 0)
    }
}

fn read(hwnd: HWND, frame: Rect, visible: &[Rect], attempt: &Attempt) -> Result<Vec<Element>> {
    struct Mta;
    impl Drop for Mta {
        fn drop(&mut self) {
            // SAFETY: A successful initialization on this thread precedes this guard.
            unsafe { CoUninitialize() };
        }
    }

    // SAFETY: The provider thread owns this COM apartment and creates no windows. Thread DPI
    // context also dies with it. UIA reports bounding rectangles in physical screen coordinates.
    unsafe {
        time_left(attempt)?;
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _mta = Mta;
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let left = time_left(attempt)?;
        let millis = left.as_millis().max(1) as u32;
        automation.SetConnectionTimeout(millis)?;
        automation.SetTransactionTimeout(millis)?;
        let walker = automation.ControlViewWalker()?;
        let cache = automation.CreateCacheRequest()?;
        cache.SetTreeScope(TreeScope_Element)?;
        cache.SetTreeFilter(&automation.ControlViewCondition()?)?;
        cache.SetAutomationElementMode(AutomationElementMode_Full)?;
        cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
        cache.AddProperty(UIA_IsOffscreenPropertyId)?;
        time_left(attempt)?;
        let root = automation.ElementFromHandleBuildCache(hwnd, &cache)?;
        let mut walk = Walk {
            walker,
            cache,
            frame,
            visible,
            attempt,
            left: attempt.limits.max_nodes_per_window,
            elements: Vec::new(),
        };
        walk.children(&root, 1)?;
        time_left(attempt)?;
        Ok(walk.elements)
    }
}

fn time_left(attempt: &Attempt) -> Result<Duration> {
    attempt.time_left().ok_or_else(|| Error::from(E_ABORT))
}

struct Walk<'a> {
    walker: IUIAutomationTreeWalker,
    cache: IUIAutomationCacheRequest,
    frame: Rect,
    visible: &'a [Rect],
    attempt: &'a Attempt,
    left: usize,
    elements: Vec<Element>,
}

impl Walk<'_> {
    fn full(&self) -> bool {
        self.left == 0 || self.elements.len() >= self.attempt.piece_limit
    }

    fn children(&mut self, parent: &IUIAutomationElement, depth: usize) -> Result<()> {
        if self.full() || depth > self.attempt.limits.max_depth {
            return Ok(());
        }
        time_left(self.attempt)?;
        // SAFETY: The UIA objects belong to this MTA. Navigation caches only the next node,
        // keeping provider responses bounded even when a window has a very wide tree.
        unsafe {
            let mut next = optional(
                self.walker
                    .GetFirstChildElementBuildCache(parent, &self.cache),
            )?;
            while let Some(element) = next {
                time_left(self.attempt)?;
                self.left -= 1;
                if !element.CachedIsOffscreen()?.as_bool()
                    && let Some(rect) = clipped_rect(element.CachedBoundingRectangle()?, self.frame)
                {
                    append_pieces(
                        &mut self.elements,
                        rect,
                        depth,
                        self.visible,
                        self.attempt.piece_limit,
                    );
                }
                // A non-pickable container can still have visible children.
                self.children(&element, depth + 1)?;
                if self.full() {
                    break;
                }
                time_left(self.attempt)?;
                next = optional(
                    self.walker
                        .GetNextSiblingElementBuildCache(&element, &self.cache),
                )?;
            }
        }
        Ok(())
    }
}

fn optional(element: Result<IUIAutomationElement>) -> Result<Option<IUIAutomationElement>> {
    match element {
        Ok(element) => Ok(Some(element)),
        // The generated binding represents a successful null child/sibling as Error::empty.
        Err(error) if error.code() == S_OK => Ok(None),
        Err(error) => Err(error),
    }
}

fn clipped_rect(native: RECT, frame: Rect) -> Option<Rect> {
    // Intersect edges before subtracting, so even bad provider coordinates cannot overflow.
    let x = native.left.max(frame.x);
    let y = native.top.max(frame.y);
    let w = native.right.min(frame.right()).checked_sub(x)?;
    let h = native.bottom.min(frame.bottom()).checked_sub(y)?;
    (w > 0 && h > 0).then_some(Rect::new(x, y, w, h))
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread, time::Instant};

    use windows::{
        Win32::{
            Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
        },
        core::w,
    };

    use super::*;

    #[test]
    fn a_successful_null_element_ends_navigation_and_hresult_failures_propagate() {
        assert!(optional(Err(Error::empty())).unwrap().is_none());
        assert_eq!(
            optional(Err(Error::from(E_ABORT))).unwrap_err().code(),
            E_ABORT
        );
    }

    #[test]
    fn native_bounds_are_clipped_in_physical_pixels_and_invalid_edges_are_rejected() {
        let frame = Rect::new(-200, -80, 170, 80);
        let native = RECT {
            left: i32::MIN,
            top: -50,
            right: -40,
            bottom: i32::MAX,
        };
        assert_eq!(
            clipped_rect(native, frame),
            Some(Rect::new(-200, -50, 160, 50))
        );
        assert_eq!(
            clipped_rect(
                RECT {
                    right: -200,
                    ..native
                },
                frame
            ),
            None
        );
        assert_eq!(clipped_rect(RECT { top: 1, ..native }, frame), None);
        assert_eq!(
            clipped_rect(
                RECT {
                    left: -50,
                    ..native
                },
                frame
            ),
            Some(Rect::new(-50, -50, 10, 50))
        );
    }

    #[test]
    #[ignore = "requires a visible fixture on the laptop's unlocked interactive desktop"]
    fn live_own_window_control_rectangles() {
        unsafe extern "system" fn window_proc(
            hwnd: HWND,
            msg: u32,
            w: WPARAM,
            l: LPARAM,
        ) -> LRESULT {
            // SAFETY: The window procedure forwards Windows-owned message arguments unchanged.
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }

        struct Fixture {
            hwnd: HWND,
            instance: HINSTANCE,
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                // SAFETY: The fixture and registered class are owned on this thread.
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                    let _ = UnregisterClassW(w!("mdcap UIA test fixture"), Some(self.instance));
                }
            }
        }

        // SAFETY: The HWNDs and message queue are created and owned on this test thread. The
        // worker receives only a borrowed numeric HWND and performs read-only UIA queries.
        unsafe {
            let old_dpi = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
            let class = w!("mdcap UIA test fixture");
            assert_ne!(
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    lpszClassName: class,
                    ..Default::default()
                }),
                0
            );
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
                w!("Element test"),
                WS_OVERLAPPEDWINDOW,
                24,
                24,
                300,
                170,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap();
            let _fixture = Fixture { hwnd, instance };
            let button = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                w!("Visible button"),
                WS_CHILD | WS_VISIBLE,
                12,
                14,
                90,
                35,
                Some(hwnd),
                None,
                Some(instance),
                None,
            )
            .unwrap();
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .unwrap();
            let mut frame = RECT::default();
            let mut expected = RECT::default();
            GetWindowRect(hwnd, &mut frame).unwrap();
            GetWindowRect(button, &mut expected).unwrap();
            let frame = Rect::new(
                frame.left,
                frame.top,
                frame.right - frame.left,
                frame.bottom - frame.top,
            );
            let expected = clipped_rect(expected, frame).unwrap();
            assert!(!may_query(hwnd, GetCurrentProcessId()));

            let (send, receive) = mpsc::channel();
            let handle = hwnd.0 as usize;
            let attempt = Attempt::for_fixture();
            let deadline = Instant::now() + Duration::from_secs(6);
            thread::spawn(move || {
                let result = read(HWND(handle as *mut c_void), frame, &[frame], &attempt);
                let _ = send.send(result);
            });
            let elements = loop {
                if let Ok(result) = receive.try_recv() {
                    break result.expect("fixture UIA walk");
                }
                assert!(Instant::now() < deadline, "UIA fixture timed out");
                let mut message = MSG::default();
                while PeekMessageW(&mut message, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                thread::sleep(Duration::from_millis(1));
            };
            if !old_dpi.0.is_null() {
                SetThreadDpiAwarenessContext(old_dpi);
            }
            assert!(
                elements.iter().any(|element| element.rect == expected),
                "{elements:?}"
            );
        }
    }
}
