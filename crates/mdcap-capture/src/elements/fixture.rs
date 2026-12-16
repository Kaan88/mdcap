//! Windows the laptop test owns: one plain popup with three buttons and a click-through
//! cover. Nothing here looks at, moves or sends input to any other window.

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::DwmFlush,
            Gdi::{
                COLOR_WINDOW, GetSysColorBrush, RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_UPDATENOW,
                RedrawWindow,
            },
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentProcessId},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::w,
};

use std::time::Duration;

use mdcap_model::geom::Rect;

use super::{
    ElementFreeze,
    walk::{Edges, clipped_rect},
};
use crate::{
    Capture, Clock, Metadata,
    desktop::{extended_frame, fixture_windows},
};

/// What happens to the fixture between the freeze and the scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    /// One button moves. The fixture window's stacking is as frozen.
    Still,
    /// One button moves, and a new window of the fixture's appears in front of the
    /// fixture window, clear of the visible button.
    WindowInFront,
}

/// The fixture as frozen. Its windows and the frozen bitmap live until the check returns.
pub struct LiveFixture<'a> {
    /// The frozen GDI copy of the fixture window's frame, and nothing outside it.
    pub capture: &'a Capture,
    /// Metadata whose only window pick is the fixture window.
    pub metadata: &'a Metadata,
    /// The freeze to hand to the production scan. The fixture window is the one window
    /// of this process whose controls the scan will read.
    pub freeze: ElementFreeze,
    /// The fixture window's frame.
    pub window: Rect,
    /// The button that is visible and unchanged: the only control that may be offered.
    pub visible: Rect,
    /// The button under the click-through cover.
    pub covered: Rect,
    /// The cover itself, which the freeze recorded in front of the fixture window.
    pub cover: Rect,
    /// Whether the scan may offer controls at all in this scenario.
    pub controls: bool,
    /// Which run this is, for the test's messages.
    pub scenario: Scenario,
    /// Where the third button was at the freeze, and where it has been moved to since.
    pub moved: (Rect, Rect),
}

/// Builds the fixture, freezes it, moves one button and runs `check` on this thread.
pub fn with_live_fixture(scenario: Scenario, check: impl FnOnce(LiveFixture<'_>)) {
    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: The window procedure forwards Windows-owned message arguments unchanged.
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    struct Fixture {
        hwnd: HWND,
        instance: HINSTANCE,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // SAFETY: The fixture and registered class are owned on this thread. Destroying
            // the window destroys its buttons and its owned cover.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(w!("mdcap UIA test fixture"), Some(self.instance));
            }
        }
    }

    // SAFETY: The HWNDs and message queue are created and owned on this test thread. The
    // scan receives only a borrowed numeric HWND and performs read-only UIA queries.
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
            Edges {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            }
        };
        let top = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, top).unwrap();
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
        SetLayeredWindowAttributes(label, COLORREF(0), 230, LWA_ALPHA).unwrap();
        SetWindowPos(label, Some(HWND_TOP), 0, 0, 0, 0, top).unwrap();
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
        let visible = clipped_rect(native_rect(stable), frame).unwrap();
        let hidden = clipped_rect(hidden, frame).unwrap();
        let moved_from = clipped_rect(native_rect(moving), frame).unwrap();
        let frozen = Capture::take_rect(clock, frame).unwrap();
        frozen.flush(clock).unwrap();
        let (windows, stacking) = fixture_windows(frame, &[label, hwnd]);
        let identity = (hwnd.0 as usize, GetCurrentProcessId());
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].identity, identity);
        assert_eq!(stacking.windows.len(), 2);
        assert_eq!(stacking.windows[0].identity.0, label.0 as usize);
        assert_eq!(stacking.windows[0].rect.intersect(hidden), Some(hidden));
        assert!(!stacking.windows[0].plain);
        assert!(stacking.windows[1].plain);
        let cover = stacking.windows[0].rect;
        let metadata = Metadata {
            pointer: Default::default(),
            cursor: None,
            displays: crate::displays().unwrap(),
            windows,
            stacking,
            source: Default::default(),
            metadata_us: [0; 3],
        };
        // The fixture tests the scan, not the budget: give the geometry all the time it needs.
        let mut freeze =
            ElementFreeze::new(clock, frozen.share(), &metadata, Duration::from_secs(1))
                .expect("the fixture's window geometry within a second");
        freeze.fixture = Some(identity);

        // After the freeze and before any scan, one button moves.
        let nowhere = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        SetWindowPos(moving, None, 154, 128, 0, 0, nowhere).unwrap();
        repaint();
        let moved_to = clipped_rect(native_rect(moving), frame).unwrap();
        assert_ne!(moved_from, moved_to);
        let mut newcomer = None;
        if scenario == Scenario::WindowInFront {
            // Owned by the fixture window, so it sits in front of it and dies with it.
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
                w!("Element test newcomer"),
                WS_POPUP,
                24 + 270,
                24 + 16,
                90,
                60,
                Some(hwnd),
                None,
                Some(instance),
                None,
            )
            .unwrap();
            SetWindowPos(window, Some(HWND_TOP), 0, 0, 0, 0, top).unwrap();
            DwmFlush().unwrap();
            let mut placed = RECT::default();
            GetWindowRect(window, &mut placed).unwrap();
            assert!(placed.left >= visible.right() && placed.right <= frame.right());
            newcomer = Some(crate::desktop::physical(placed));
        }
        // The facts every rule reads, so that a failed run says which one decided.
        let record = metadata.stacking.windows[1];
        eprintln!(
            "element fixture {scenario:?}: window frame={frame:?} plain={} clip={:?} \
             recorded_frame={:?} cover={cover:?} visible={visible:?} covered={hidden:?} \
             moved={moved_from:?}->{moved_to:?} displays={:?} sdr_outputs={:?} newcomer={newcomer:?}",
            record.plain,
            record.clip,
            record.frame,
            metadata
                .displays
                .iter()
                .map(|display| display.rect)
                .collect::<Vec<_>>(),
            crate::warm::Warm::sdr_outputs(|| true),
        );
        check(LiveFixture {
            capture: &frozen,
            metadata: &metadata,
            freeze,
            window: frame,
            visible,
            covered: hidden,
            cover,
            controls: scenario == Scenario::Still,
            scenario,
            moved: (moved_from, moved_to),
        });
        if !old_dpi.0.is_null() {
            SetThreadDpiAwarenessContext(old_dpi);
        }
    }
}
