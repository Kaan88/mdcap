use std::{ffi::c_void, time::Duration};

use mdcap_model::geom::Rect;
use windows::{
    Win32::{
        Foundation::{CloseHandle, E_ABORT, HANDLE, HWND, RECT, S_OK},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{Com::*, Threading::*},
        UI::{
            Accessibility::*, HiDpi::*, Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::*,
        },
    },
    core::{Error, Result},
};

use super::{
    Element,
    geometry::{WindowTarget, append_pieces, area, cut_region},
    verify,
    worker::Attempt,
};
use crate::desktop::{extended_frame, window_cloaked};

pub(super) fn query(
    target: &WindowTarget,
    attempt: &Attempt,
    verification: &verify::Verification,
    fixture: Option<(usize, u32)>,
) -> Option<Vec<Element>> {
    let (handle, pid) = target.identity;
    let hwnd = HWND(handle as *mut c_void);
    attempt.time_left()?;
    let frame_is_current = || same_window(hwnd, pid, target.frame);
    if !frame_is_current() || (fixture != Some(target.identity) && !may_query(pid)) {
        return None;
    }
    let elements = read(hwnd, target.frame, &target.visible, attempt).ok()?;
    verification.validate(&target.visible, elements, attempt, frame_is_current)
}

fn same_window(hwnd: HWND, expected: u32, frame: Rect) -> bool {
    let mut pid = 0;
    // SAFETY: The handle is borrowed and the process ID output is writable stack storage.
    (unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid)) != 0
            && pid == expected
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && IsWindowEnabled(hwnd).as_bool()
    }) && window_cloaked(hwnd) == Some(false)
        && extended_frame(hwnd) == Some(frame)
}

fn may_query(pid: u32) -> bool {
    // SAFETY: This is the process ID of the caller and requires no handle.
    if pid == unsafe { GetCurrentProcessId() } {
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
        let Some(root_clip) = clipped_rect(root.CachedBoundingRectangle()?, frame) else {
            return Ok(Vec::new());
        };
        let mut walk = Walk {
            walker,
            cache,
            attempt,
            left: attempt.limits.max_nodes_per_window,
            elements: Vec::new(),
        };
        walk.children(&root, root_clip, visible, 1)?;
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
    attempt: &'a Attempt,
    left: usize,
    elements: Vec<Element>,
}

impl Walk<'_> {
    fn full(&self) -> bool {
        self.left == 0 || self.elements.len() >= self.attempt.piece_limit
    }

    fn children(
        &mut self,
        parent: &IUIAutomationElement,
        parent_clip: Rect,
        visible: &[Rect],
        depth: usize,
    ) -> Result<()> {
        if self.full() || depth > self.attempt.limits.max_depth {
            return Ok(());
        }
        time_left(self.attempt)?;
        // SAFETY: The UIA objects belong to this MTA. Navigation caches only the next node,
        // keeping provider responses bounded even when a window has a very wide tree.
        let mut siblings = Vec::new();
        let mut bounds = Vec::new();
        unsafe {
            let mut next = optional(
                self.walker
                    .GetFirstChildElementBuildCache(parent, &self.cache),
            )?;
            while let Some(element) = next {
                time_left(self.attempt)?;
                self.left -= 1;
                if !element.CachedIsOffscreen()?.as_bool()
                    && let Some(rect) =
                        clipped_rect(element.CachedBoundingRectangle()?, parent_clip)
                {
                    siblings.push(element.clone());
                    bounds.push(rect);
                }
                if self.full() {
                    // An unfinished sibling group has unknown overlaps.
                    return Ok(());
                }
                time_left(self.attempt)?;
                next = optional(
                    self.walker
                        .GetNextSiblingElementBuildCache(&element, &self.cache),
                )?;
            }
        }
        for (index, element) in siblings.iter().enumerate() {
            time_left(self.attempt)?;
            let Some(cuts) = sibling_cuts(index, &bounds) else {
                continue;
            };
            let rect = bounds[index];
            append_pieces(
                &mut self.elements,
                rect,
                depth,
                visible,
                self.attempt.piece_limit,
            );
            if cuts.is_empty() {
                self.children(element, rect, visible, depth + 1)?;
            } else if let Some(unambiguous) = cut_region(visible.to_vec(), cuts)
                && !unambiguous.is_empty()
            {
                self.children(element, rect, &unambiguous, depth + 1)?;
            }
            if self.full() {
                break;
            }
        }
        Ok(())
    }
}

fn sibling_cuts(index: usize, bounds: &[Rect]) -> Option<Vec<Rect>> {
    let rect = bounds[index];
    let mut cuts = Vec::new();
    for (other_index, &other) in bounds.iter().enumerate() {
        if other_index != index
            && let Some(overlap) = rect.intersect(other)
        {
            if area(rect) <= area(other) {
                return None;
            }
            // The larger sibling remains a fallback control here. Its descendants must stay
            // clear of the overlap because the provider's sibling order has no paint meaning.
            cuts.push(overlap);
        }
    }
    Some(cuts)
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

#[cfg(feature = "test-hooks")]
pub use tests::with_live_fixture;

#[cfg(any(test, feature = "test-hooks"))]
mod tests {
    use std::{sync::mpsc::TryRecvError, thread, time::Instant};

    use windows::{
        Win32::{
            Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM},
            Graphics::{
                Dwm::DwmFlush,
                Gdi::{
                    COLOR_WINDOW, GetSysColorBrush, RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_UPDATENOW,
                    RedrawWindow,
                },
            },
            System::LibraryLoader::GetModuleHandleW,
        },
        core::w,
    };

    use super::*;
    use crate::{
        Capture, Clock, Metadata,
        desktop::fixture_windows,
        elements::{ElementFreeze, ElementScan, ScanLimits},
    };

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
    fn cumulative_viewports_clip_children_and_unordered_overlap_suppresses_smaller_siblings() {
        let viewport = Rect::new(-20, 10, 100, 60);
        let parent = RECT {
            left: -50,
            top: 0,
            right: 60,
            bottom: 50,
        };
        let parent = clipped_rect(parent, viewport).unwrap();
        let row = RECT {
            left: -10,
            top: 44,
            right: 80,
            bottom: 80,
        };
        assert_eq!(clipped_rect(row, parent), Some(Rect::new(-10, 44, 70, 6)));

        let wide = Rect::new(0, 0, 80, 40);
        let button = Rect::new(12, 7, 20, 12);
        let separate = Rect::new(81, 0, 10, 10);
        let siblings = [wide, button, separate];
        assert_eq!(sibling_cuts(0, &siblings), Some(vec![button]));
        assert_eq!(sibling_cuts(1, &siblings), None);
        assert_eq!(sibling_cuts(2, &siblings), Some(Vec::new()));
        assert_eq!(sibling_cuts(0, &[button, button]), None);
    }

    #[test]
    #[ignore = "requires a visible fixture on the laptop's unlocked interactive desktop"]
    fn live_own_window_control_rectangles() {
        with_live_fixture(|_, _, _, _| {});
    }

    /// Runs the native occlusion and movement assertions and hands the verified index to
    /// the app test while all fixture windows and the frozen bitmap are still alive.
    pub fn with_live_fixture(
        check_overlay: impl FnOnce(&Capture, &Metadata, crate::elements::ElementIndex, Rect),
    ) {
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
                    hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                    ..Default::default()
                }),
                0
            );
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
                w!("Element test"),
                WS_POPUP,
                24,
                24,
                380,
                190,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap();
            let _fixture = Fixture { hwnd, instance };
            let button = |title, x, y| {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    title,
                    WS_CHILD | WS_VISIBLE,
                    x,
                    y,
                    94,
                    36,
                    Some(hwnd),
                    None,
                    Some(instance),
                    None,
                )
                .unwrap()
            };
            let stable = button(w!("Visible"), 16, 16);
            let covered = button(w!("Covered"), 16, 70);
            let moving = button(w!("Moving"), 16, 128);
            let native_rect = |handle| {
                let mut rect = RECT::default();
                GetWindowRect(handle, &mut rect).unwrap();
                rect
            };
            SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .unwrap();
            let hidden = native_rect(covered);
            let label = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                w!("STATIC"),
                w!("Click-through cover"),
                WS_POPUP,
                hidden.left - 2,
                hidden.top - 2,
                98,
                40,
                Some(hwnd),
                None,
                Some(instance),
                None,
            )
            .unwrap();
            SetLayeredWindowAttributes(
                label,
                windows::Win32::Foundation::COLORREF(0),
                230,
                LWA_ALPHA,
            )
            .unwrap();
            SetWindowPos(
                label,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .unwrap();
            let repaint = || {
                assert!(
                    RedrawWindow(
                        Some(hwnd),
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW
                    )
                    .as_bool()
                );
                DwmFlush().unwrap();
            };
            repaint();
            let clock = Clock::new().unwrap();
            let frame = extended_frame(hwnd).expect("fixture DWM frame");
            let expected = clipped_rect(native_rect(stable), frame).unwrap();
            let hidden = clipped_rect(hidden, frame).unwrap();
            let original_moving = clipped_rect(native_rect(moving), frame).unwrap();
            let frozen = Capture::take_rect(clock, frame).unwrap();
            frozen.flush(clock).unwrap();
            let (windows, visual) = fixture_windows(frame, &[label, hwnd]);
            let identity = (hwnd.0 as usize, GetCurrentProcessId());
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0].identity, identity);
            assert_eq!(visual.len(), 2);
            assert_eq!(visual[0].identity.0, label.0 as usize);
            assert_eq!(visual[0].rect.intersect(hidden), Some(hidden));
            let metadata = Metadata {
                pointer: Default::default(),
                cursor: None,
                displays: crate::displays().unwrap(),
                windows,
                source: Default::default(),
                metadata_us: [0; 3],
            };
            let freeze = ElementFreeze::new(
                clock,
                crate::elements::Reference::Gdi(frozen.share()),
                &metadata,
                &visual,
            );
            let mut index = freeze.index();

            SetWindowPos(
                moving,
                None,
                154,
                128,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
            repaint();
            let moved = clipped_rect(native_rect(moving), frame).unwrap();
            assert_ne!(original_moving, moved);
            assert!(!may_query(identity.1));
            let scan = ElementScan::start_fixture(
                &freeze,
                ScanLimits {
                    per_window: Duration::from_millis(750),
                    overall: Duration::from_secs(1),
                    ..ScanLimits::default()
                },
                identity,
            )
            .unwrap();
            assert_eq!(scan.freeze_id(), index.freeze_id());
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut offered = Vec::new();
            loop {
                match scan.try_recv() {
                    Ok(batch) => {
                        assert_eq!(batch.window_identity(), identity);
                        assert_eq!(batch.freeze_id(), scan.freeze_id());
                        offered.extend(
                            batch
                                .elements()
                                .iter()
                                .map(|element| (element.rect, element.depth)),
                        );
                        assert!(index.apply(batch));
                    }
                    Err(TryRecvError::Disconnected) => break,
                    Err(TryRecvError::Empty) => {}
                }
                assert!(Instant::now() < deadline, "fixture scan timed out");
                let mut message = MSG::default();
                while PeekMessageW(&mut message, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(offered, [(expected, 1)]);
            let top_left = |rect: Rect| mdcap_model::geom::Pt::new(rect.x, rect.y);
            assert_eq!(index.element_at(top_left(expected)).unwrap().rect, expected);
            assert!(index.element_at(top_left(hidden)).is_none());
            assert!(index.element_at(top_left(moved)).is_none());
            assert!(index.element_at(top_left(original_moving)).is_none());
            assert!(index.window_at(top_left(moved)).is_some());
            check_overlay(&frozen, &metadata, index, expected);
            if !old_dpi.0.is_null() {
                SetThreadDpiAwarenessContext(old_dpi);
            }
        }
    }
}
