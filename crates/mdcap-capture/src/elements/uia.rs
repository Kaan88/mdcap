use std::ffi::c_void;

use mdcap_model::geom::Rect;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, S_OK},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{Com::*, Threading::*},
        UI::{
            Accessibility::*, HiDpi::*, Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::*,
        },
    },
    core::Result,
};

use super::{
    Element, Reason,
    geometry::WindowTarget,
    verify,
    walk::{self, Budget, Edges, Stopped, Tree},
    worker::{Attempt, Outcome},
};
use crate::desktop::{extended_frame, stack_unchanged, surface_plain, window_cloaked};

/// Walks one eligible window and returns the controls whose pixels are still the frozen
/// ones. Every observation made here can only take something away: the window's frame,
/// shape and the windows in front of it are compared with the freeze before the walk and
/// again after the fresh pixel copy.
pub(super) fn query(
    target: &WindowTarget,
    attempt: &Attempt,
    verification: &verify::Verification,
    bounds: Rect,
    fixture: Option<(usize, u32)>,
) -> Outcome {
    let hwnd = HWND(target.identity.0 as *mut c_void);
    let state = || window_state(target.identity, target.frame);
    // Whatever the reason, a window that is no longer where it was is reported as moved.
    let nothing = |reason| match state() {
        State::Moved => Outcome::Moved,
        _ => Outcome::Nothing(reason),
    };
    let timed_out = || attempt.time_left().is_none();
    if timed_out() {
        return Outcome::Nothing(Reason::Timeout);
    }
    let still_offered = || {
        state() == State::Same
            && surface_plain(hwnd)
            && stack_unchanged(hwnd, target.frame, bounds, &target.above, || {
                attempt.time_left().is_some()
            }) == Some(true)
    };
    if !still_offered() {
        return nothing(Reason::Changed);
    }
    if fixture != Some(target.identity) && !may_query(target.identity.1) {
        return nothing(Reason::Protected);
    }
    let elements = match read(hwnd, target.frame, &target.visible, attempt) {
        Ok(elements) if elements.is_empty() => return nothing(Reason::NoControls),
        Ok(elements) => elements,
        Err(stopped) => {
            return nothing(match stopped {
                Stopped::Budget => Reason::Budget,
                Stopped::Depth => Reason::Depth,
                Stopped::Skipped => Reason::Skipped,
                Stopped::Overflow => Reason::Overflow,
                Stopped::EmptyContainer => Reason::Sizeless,
                Stopped::Ended if timed_out() => Reason::Timeout,
                Stopped::Ended => Reason::Provider,
            });
        }
    };
    match verification.validate(&target.visible, elements, attempt, still_offered) {
        Some(elements) if !elements.is_empty() => Outcome::Elements(elements),
        _ if timed_out() => Outcome::Nothing(Reason::Timeout),
        _ if !still_offered() => nothing(Reason::Changed),
        _ => nothing(Reason::Unverified),
    }
}

/// Releases this thread's UI Automation client and leaves its COM apartment. The
/// provider thread calls it as its last act, so that no COM object is left for the
/// thread-local destructor, which would run under the loader lock.
pub(super) fn close_session() {
    drop(SESSION.take());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// The same window, shown at the frame the freeze recorded.
    Same,
    /// In place, but disabled: its controls are not asked for.
    Disabled,
    /// Gone, hidden, minimized, cloaked, owned by another process or at another frame.
    Moved,
}

pub(super) fn window_state((handle, expected): (usize, u32), frame: Rect) -> State {
    let hwnd = HWND(handle as *mut c_void);
    let mut pid = 0;
    // SAFETY: The handle is borrowed and the process ID output is writable stack storage.
    let (shown, enabled) = unsafe {
        (
            GetWindowThreadProcessId(hwnd, Some(&mut pid)) != 0
                && pid == expected
                && IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool(),
            IsWindowEnabled(hwnd).as_bool(),
        )
    };
    if !shown || window_cloaked(hwnd) != Some(false) || extended_frame(hwnd) != Some(frame) {
        State::Moved
    } else if enabled {
        State::Same
    } else {
        State::Disabled
    }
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

/// COM and the UI Automation client of one provider thread, set up on its first window
/// and kept for the windows that follow.
struct Session {
    automation: IUIAutomation2,
    walker: IUIAutomationTreeWalker,
    cache: IUIAutomationCacheRequest,
    // Declared last: the interfaces above are released before the apartment is left.
    _mta: Mta,
}

struct Mta;

impl Drop for Mta {
    fn drop(&mut self) {
        // SAFETY: A successful initialization on this thread precedes this guard.
        unsafe { CoUninitialize() };
    }
}

impl Session {
    fn open() -> Result<Self> {
        // SAFETY: The provider thread owns this COM apartment and creates no windows. The
        // DPI context applies to this thread only and dies with it. UIA reports bounding
        // rectangles in physical screen coordinates for this context.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let mta = Mta;
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let automation: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let walker = automation.ControlViewWalker()?;
            let cache = automation.CreateCacheRequest()?;
            cache.SetTreeScope(TreeScope_Element)?;
            cache.SetTreeFilter(&automation.ControlViewCondition()?)?;
            cache.SetAutomationElementMode(AutomationElementMode_Full)?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            cache.AddProperty(UIA_IsOffscreenPropertyId)?;
            Ok(Self {
                automation,
                walker,
                cache,
                _mta: mta,
            })
        }
    }
}

thread_local! {
    static SESSION: std::cell::RefCell<Option<Session>> = const { std::cell::RefCell::new(None) };
}

struct Provider<'a> {
    session: &'a Session,
    attempt: &'a Attempt,
}

impl Tree for Provider<'_> {
    type Node = IUIAutomationElement;

    fn first_child(&self, parent: &Self::Node) -> std::result::Result<Option<Self::Node>, Stopped> {
        self.attempt.time_left().ok_or(Stopped::Ended)?;
        // SAFETY: The UIA objects belong to this MTA. Navigation caches only the next node,
        // keeping provider responses bounded even when a window has a very wide tree.
        let child = unsafe {
            self.session
                .walker
                .GetFirstChildElementBuildCache(parent, &self.session.cache)
        };
        optional(child).map_err(|_| Stopped::Ended)
    }

    fn next_sibling(&self, node: &Self::Node) -> std::result::Result<Option<Self::Node>, Stopped> {
        self.attempt.time_left().ok_or(Stopped::Ended)?;
        // SAFETY: As for the first child.
        let sibling = unsafe {
            self.session
                .walker
                .GetNextSiblingElementBuildCache(node, &self.session.cache)
        };
        optional(sibling).map_err(|_| Stopped::Ended)
    }

    fn bounds(&self, node: &Self::Node) -> std::result::Result<Option<Edges>, Stopped> {
        // SAFETY: Both properties were cached with the node by this MTA's request.
        unsafe {
            if node
                .CachedIsOffscreen()
                .map_err(|_| Stopped::Ended)?
                .as_bool()
            {
                return Ok(None);
            }
            let native = node.CachedBoundingRectangle().map_err(|_| Stopped::Ended)?;
            Ok(Some(Edges {
                left: native.left,
                top: native.top,
                right: native.right,
                bottom: native.bottom,
            }))
        }
    }
}

fn read(
    hwnd: HWND,
    frame: Rect,
    visible: &[Rect],
    attempt: &Attempt,
) -> std::result::Result<Vec<Element>, Stopped> {
    attempt.time_left().ok_or(Stopped::Ended)?;
    SESSION.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(Session::open().map_err(|_| Stopped::Ended)?);
        }
        let session = slot.as_ref().ok_or(Stopped::Ended)?;
        let left = attempt.time_left().ok_or(Stopped::Ended)?;
        let millis = left.as_millis().max(1) as u32;
        // SAFETY: The client and the root belong to this thread's apartment.
        let root = unsafe {
            session
                .automation
                .SetConnectionTimeout(millis)
                .and_then(|()| session.automation.SetTransactionTimeout(millis))
                .and_then(|()| {
                    session
                        .automation
                        .ElementFromHandleBuildCache(hwnd, &session.cache)
                })
        }
        .map_err(|_| Stopped::Ended)?;
        attempt.time_left().ok_or(Stopped::Ended)?;
        walk::collect(
            &Provider { session, attempt },
            &root,
            frame,
            visible,
            Budget {
                max_depth: attempt.limits.max_depth,
                nodes: attempt.limits.max_nodes_per_window,
                pieces: attempt.piece_limit,
                keep_going: &|| attempt.time_left().is_some(),
            },
        )
    })
}

fn optional(element: Result<IUIAutomationElement>) -> Result<Option<IUIAutomationElement>> {
    match element {
        Ok(element) => Ok(Some(element)),
        // The generated binding represents a successful null child/sibling as Error::empty.
        Err(error) if error.code() == S_OK => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use windows::{Win32::Foundation::E_ABORT, core::Error};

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
    fn a_window_that_does_not_exist_counts_as_moved() {
        assert_eq!(
            window_state((usize::MAX - 7, 1), Rect::new(0, 0, 10, 10)),
            State::Moved
        );
    }
}
