//! The windows of pins and the hidden one their process is found by. They never take focus.
//! The caller owns the model, the drawing and what an event means.
//!
//! **Input without focus.** Moves, presses and the wheel reach the window under the pointer.
//! Escape would go to the active program, so while the pointer is over a pin, and only then, a
//! low-level keyboard hook takes a plain Escape. A registered hotkey would do the same but keep
//! the key from the capture overlay, which registers it too: an overlay that opened over a
//! hovered pin could then not be closed with Escape. The hook asks which window is under the
//! pointer at the key itself, so an overlay in front of the pin gets its Escape. Windows does
//! not call the hook while an elevated window is active; the pin's button and menu still work.
//!
//! **The menu** is a native popup of a window that is not active. Windows closes such a menu
//! only on a choice, so a press elsewhere and Escape close it through the same kind of hook,
//! which lives as long as the menu.

use crate::overlay::{Hwnd, Tile, activated, present};
use mdcap_model::geom::Pt;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
};
use windows::Win32::Foundation::*;
use windows::Win32::System::{
    DataExchange::COPYDATASTRUCT,
    LibraryLoader::GetModuleHandleW,
    SystemServices::MK_CONTROL,
    Threading::{GetCurrentProcessId, GetCurrentThreadId},
};
use windows::Win32::UI::{
    HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    Input::KeyboardAndMouse::*,
    WindowsAndMessaging::*,
};
use windows::core::{PCWSTR, Result, w};

const PIN: PCWSTR = w!("mdcap pin");
const WM_MOUSELEAVE: u32 = 0x02a3;
const WAKE: u32 = WM_APP + 1;
const ESCAPE: u32 = WM_APP + 2;

/// Whether a window is a pin, of whichever process.
pub(crate) fn is_pin(hwnd: HWND) -> bool {
    let mut class = [0u16; 16];
    // SAFETY: writes at most the buffer; a handle that has gone gives no name.
    let length = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    // SAFETY: the name is a constant with a terminator.
    class[..length] == *unsafe { PIN.as_wide() }
}

/// Whether the topmost window at a desktop point is a pin that takes the mouse.
pub fn pin_at(at: Pt) -> bool {
    // SAFETY: a read-only question about a point.
    is_pin(unsafe { WindowFromPoint(POINT { x: at.x, y: at.y }) })
}

/// What happened to a pin or its process. Pins are named by the number they were opened with,
/// and points are device pixels of the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinEvent {
    /// The pointer is over the pin, or drags it.
    Move(u32, Pt),
    /// The pointer left the pin.
    Leave(u32),
    /// The primary button went down.
    Down(u32, Pt),
    /// The primary button came up.
    Up(u32, Pt),
    /// The second press of a double click. Its release follows as `Up`.
    Double(u32, Pt),
    /// The press ended without a release: another window took the mouse.
    Lost(u32),
    /// The secondary button came up.
    Menu(u32, Pt),
    /// The wheel turned by this much; 120 is one notch. The flag is the Ctrl key.
    Wheel(u32, i32, bool, Pt),
    /// Escape with the pointer over the pin.
    Escape(u32),
    /// The displays or the taskbar changed.
    Displays,
    /// Two numbers were posted to the hidden window.
    Order(usize, isize),
    /// The hidden window was asked to close.
    Quit,
    /// A worker finished something.
    Wake,
}

type Accept = Box<dyn FnMut(usize, &[u8]) -> usize>;

thread_local! {
    static EVENTS: RefCell<VecDeque<PinEvent>> = const { RefCell::new(VecDeque::new()) };
    /// The pin under the pointer, with the hooks that live while there is one.
    static OVER: RefCell<Option<(HWND, Vec<Hook>)>> = const { RefCell::new(None) };
    static ACCEPT: RefCell<Option<Accept>> = const { RefCell::new(None) };
    static TASKBAR: Cell<u32> = const { Cell::new(0) };
}

/// Queues an event. A message another thread or the system sends is delivered inside the wait
/// itself, which then goes on waiting, so the first event also posts a message to end it.
fn push(event: PinEvent) {
    let first = EVENTS.with_borrow_mut(|events| {
        events.push_back(event);
        events.len() == 1
    });
    if first {
        // SAFETY: a message without data to this thread's own queue.
        unsafe {
            let _ = PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

struct Hook(HHOOK);

impl Hook {
    fn install(kind: WINDOWS_HOOK_ID, procedure: HOOKPROC) -> Result<Self> {
        // SAFETY: a low-level hook runs on this installing thread, which pumps messages.
        unsafe {
            SetWindowsHookExW(kind, procedure, Some(GetModuleHandleW(None)?.into()), 0).map(Self)
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: the unique owned hook, removed on its installing thread.
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

/// The hidden window other processes find: it takes requests, orders and the system's
/// broadcasts.
pub struct PinHost(Hwnd);

impl PinHost {
    /// Opens it on this thread with this class and title. `accept` answers a request (its
    /// `dwData` and bytes, at most `limit` of them) inside the sender's call, so it must not
    /// wait for anything.
    pub fn open(
        class: &str,
        title: &str,
        order: u32,
        limit: usize,
        accept: impl FnMut(usize, &[u8]) -> usize + 'static,
    ) -> Result<Self> {
        let text = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
        let (class, title) = (text(class), text(title));
        // SAFETY: the class, the window and the state belong to this thread.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            TASKBAR.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            ORDER.set((order, limit));
            ACCEPT.replace(Some(Box::new(accept)));
            let instance = GetModuleHandleW(None)?.into();
            register(PCWSTR(class.as_ptr()), Some(host_proc), WNDCLASS_STYLES(0))?;
            // A top-level window, because a message-only one gets no broadcasts. Never shown.
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
            .map(|hwnd| Self(Hwnd(hwnd)))
        }
    }

    /// A handle a worker can use to wake [`pin_events`], also while a menu is open.
    pub fn waker(&self) -> PinWaker {
        PinWaker(self.0.0.0 as isize)
    }
}

impl Drop for PinHost {
    fn drop(&mut self) {
        ACCEPT.replace(None);
    }
}

thread_local! {
    /// The order message's number and the largest request.
    static ORDER: Cell<(u32, usize)> = const { Cell::new((0, 0)) };
}

/// Wakes the thread of a [`PinHost`].
#[derive(Clone, Copy, Debug)]
pub struct PinWaker(isize);

impl PinWaker {
    /// Posts [`PinEvent::Wake`]. After the host is gone this does nothing.
    pub fn wake(self) {
        // SAFETY: a message without data, to a window of this process.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.0 as *mut _)), WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Waits for input and returns what came of it, oldest first; possibly nothing. All messages
/// that wait are taken at once, so a fast wheel is one step of drawing.
pub fn pin_events() -> Result<Vec<PinEvent>> {
    let waiting = EVENTS.with_borrow(|events| !events.is_empty());
    // SAFETY: a plain message loop step on this thread's queue.
    unsafe {
        let mut msg = MSG::default();
        if !waiting {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread()),
                0 => push(PinEvent::Quit),
                _ => {
                    DispatchMessageW(&msg);
                }
            }
        }
        for _ in 0..256 {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            DispatchMessageW(&msg);
        }
    }
    Ok(EVENTS.with_borrow_mut(|events| events.drain(..).collect()))
}

/// One pin's window: topmost, layered with per-pixel alpha, never activated, and in no
/// taskbar or Alt+Tab list.
pub struct PinWindow(pub(crate) Hwnd);

impl PinWindow {
    /// Creates it hidden.
    pub fn open(serial: u32, title: &str) -> Result<Self> {
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        // SAFETY: the window belongs to this thread; its number is kept in its user data.
        unsafe {
            register(PIN, Some(pin_proc), CS_DBLCLKS)?;
            let hwnd = Hwnd(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                PIN,
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?);
            SetWindowLongPtrW(hwnd.0, GWLP_USERDATA, serial as isize);
            Ok(Self(hwnd))
        }
    }

    /// Shows these pixels at their rectangle, with one opacity for the whole pin.
    pub fn show(&self, tile: &Tile<'_>, alpha: u8) -> Result<()> {
        // SAFETY: the window is live and the pixels are copied before this returns.
        unsafe { present(self.0.0, tile, alpha) }
    }

    /// Moves the window without drawing it again.
    pub fn move_to(&self, at: Pt) -> Result<()> {
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: the window belongs to this thread.
        unsafe { SetWindowPos(self.0.0, None, at.x, at.y, 0, 0, flags) }
    }

    /// Puts the pin in front of the other topmost windows, without activating it.
    pub fn raise(&self) {
        let flags = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE;
        // SAFETY: the window belongs to this thread.
        unsafe {
            let _ = SetWindowPos(self.0.0, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        }
    }

    /// Lets the mouse through to whatever is under the pin, or takes it again.
    pub fn through(&self, on: bool) {
        // SAFETY: the window belongs to this thread; only the one style bit changes.
        unsafe {
            let bit = WS_EX_TRANSPARENT.0 as isize;
            let style = GetWindowLongPtrW(self.0.0, GWL_EXSTYLE);
            let next = if on { style | bit } else { style & !bit };
            if next != style {
                SetWindowLongPtrW(self.0.0, GWL_EXSTYLE, next);
            }
        }
        if on {
            forget(self.0.0);
        }
    }

    /// Leaves the pin out of screen copies and recordings, mdcap's and everyone else's, or
    /// lets it be in them, as a new one is.
    pub fn exclude(&self, on: bool) -> Result<()> {
        let affinity = if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        // SAFETY: the window belongs to this process.
        unsafe { SetWindowDisplayAffinity(self.0.0, affinity) }
    }

    /// Shows a menu at this point and returns the chosen item's id, or 0. It runs its own
    /// message loop; events that come meanwhile are kept for [`pin_events`].
    pub fn menu(&self, at: Pt, items: &[PinMenuItem]) -> Result<u32> {
        let mouse = Hook::install(WH_MOUSE_LL, Some(menu_mouse))?;
        let keys = Hook::install(WH_KEYBOARD_LL, Some(menu_key))?;
        // SAFETY: the menu is built, shown and destroyed here, on the thread of its owner.
        let chosen = unsafe {
            let menu = CreatePopupMenu()?;
            let built = fill(menu, items);
            let chosen = built.map(|()| {
                TrackPopupMenuEx(
                    menu,
                    (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0,
                    at.x,
                    at.y,
                    self.0.0,
                    None,
                )
            });
            let _ = DestroyMenu(menu);
            chosen?
        };
        drop((mouse, keys));
        Ok(chosen.0 as u32)
    }

    /// The window's handle, for tests that ask Windows about it.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn raw(&self) -> isize {
        self.0.0.0 as isize
    }
}

impl Drop for PinWindow {
    fn drop(&mut self) {
        forget(self.0.0);
    }
}

/// One line of a pin's menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinMenuItem {
    /// An item with its id (not 0), its words and whether it is ticked.
    Entry(u32, &'static str, bool),
    Separator,
    /// A submenu.
    Sub(&'static str, Vec<PinMenuItem>),
}

unsafe fn fill(menu: HMENU, items: &[PinMenuItem]) -> Result<()> {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    for item in items {
        // SAFETY: the strings outlive the calls, and a submenu belongs to its parent once
        // appended.
        unsafe {
            match item {
                PinMenuItem::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?,
                PinMenuItem::Entry(id, text, ticked) => {
                    let flags = if *ticked { MF_CHECKED } else { MF_UNCHECKED };
                    let text = wide(text);
                    AppendMenuW(menu, flags, *id as usize, PCWSTR(text.as_ptr()))?;
                }
                PinMenuItem::Sub(text, items) => {
                    let sub = CreatePopupMenu()?;
                    let text = wide(text);
                    if let Err(error) = fill(sub, items).and_then(|()| {
                        AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(text.as_ptr()))
                    }) {
                        let _ = DestroyMenu(sub);
                        return Err(error);
                    }
                }
            }
        }
    }
    Ok(())
}

unsafe fn register(class: PCWSTR, procedure: WNDPROC, style: WNDCLASS_STYLES) -> Result<()> {
    // SAFETY: the class names and the module outlive the process's windows.
    unsafe {
        let class = WNDCLASSW {
            style,
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: class,
            lpfnWndProc: procedure,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

fn serial(hwnd: HWND) -> u32 {
    // SAFETY: reads a number this module stored in its own window.
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32 }
}

/// The pointer is over this pin: hears of its leaving and takes Escape until then.
fn enter(hwnd: HWND) {
    if OVER.with_borrow(|over| over.as_ref().is_some_and(|(at, _)| *at == hwnd)) {
        return;
    }
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: a request for one message to this thread's own window.
    if unsafe { TrackMouseEvent(&mut track) }.is_err() {
        // Without the leave message the hooks would never go again.
        return;
    }
    let mut hooks: Vec<_> = Hook::install(WH_KEYBOARD_LL, Some(pin_key))
        .into_iter()
        .collect();
    // With "Scroll inactive windows when hovering over them" off, the wheel goes to the active
    // program and never reaches a pin.
    let mut routing = 2u32;
    // SAFETY: the query writes one DWORD.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEWHEELROUTING,
            0,
            Some((&raw mut routing).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if asked.is_ok() && routing == 0 {
        hooks.extend(Hook::install(WH_MOUSE_LL, Some(pin_wheel)));
    }
    let left = OVER.replace(Some((hwnd, hooks)));
    if let Some((other, _)) = left {
        push(PinEvent::Leave(serial(other)));
    }
}

/// The pointer is no longer over this pin.
fn forget(hwnd: HWND) {
    let over = OVER.with_borrow_mut(|over| over.take_if(|(at, _)| *at == hwnd));
    drop(over);
}

/// The pin that is the frontmost window under the pointer.
fn under(at: POINT) -> Option<HWND> {
    // SAFETY: a hit test that sends nothing to other programs' windows.
    let hit = unsafe { WindowFromPoint(at) };
    OVER.with_borrow(|over| over.as_ref().map(|(at, _)| *at))
        .filter(|over| *over == hit)
}

fn pointer() -> POINT {
    let mut at = POINT::default();
    // SAFETY: writes one point.
    unsafe {
        let _ = GetCursorPos(&mut at);
    }
    at
}

/// Whether a hook call is a plain Escape going down.
unsafe fn plain_escape(code: i32, w: WPARAM, l: LPARAM) -> bool {
    if code != HC_ACTION as i32 || w.0 as u32 != WM_KEYDOWN {
        return false;
    }
    // SAFETY: WH_KEYBOARD_LL supplies this structure with HC_ACTION for the callback's time.
    let key = unsafe { (*(l.0 as *const KBDLLHOOKSTRUCT)).vkCode };
    key == u32::from(VK_ESCAPE.0)
        && [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
            .into_iter()
            // SAFETY: reads the state of one key.
            .all(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } >= 0)
}

unsafe extern "system" fn pin_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: the arguments are the hook's own, passed on unchanged.
    unsafe {
        if plain_escape(code, w, l)
            && let Some(hwnd) = under(pointer())
        {
            let _ = PostMessageW(Some(hwnd), ESCAPE, WPARAM(0), LPARAM(0));
            return LRESULT(1);
        }
        CallNextHookEx(None, code, w, l)
    }
}

unsafe extern "system" fn pin_wheel(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: WH_MOUSE_LL supplies this structure with HC_ACTION; otherwise only passed on.
    unsafe {
        if code == HC_ACTION as i32 && w.0 as u32 == WM_MOUSEWHEEL {
            let mouse = &*(l.0 as *const MSLLHOOKSTRUCT);
            if let Some(hwnd) = under(mouse.pt) {
                let control = GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0;
                let keys = if control { MK_CONTROL.0 as usize } else { 0 };
                let point = (mouse.pt.x as u16 as isize) | ((mouse.pt.y as u16 as isize) << 16);
                let turned = (mouse.mouseData & 0xffff_0000) as usize;
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_MOUSEWHEEL,
                    WPARAM(turned | keys),
                    LPARAM(point),
                );
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}

unsafe extern "system" fn menu_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: as in `pin_key`; the menu is this thread's.
    unsafe {
        if plain_escape(code, w, l) {
            let _ = EndMenu();
            return LRESULT(1);
        }
        CallNextHookEx(None, code, w, l)
    }
}

unsafe extern "system" fn menu_mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    let pressed = matches!(
        w.0 as u32,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    );
    // SAFETY: WH_MOUSE_LL supplies this structure with HC_ACTION; the menu is this thread's.
    unsafe {
        if code == HC_ACTION as i32 && pressed {
            let hit = WindowFromPoint((*(l.0 as *const MSLLHOOKSTRUCT)).pt);
            let mut class = [0u16; 16];
            let length = GetClassNameW(hit, &mut class).max(0) as usize;
            let mut pid = 0;
            GetWindowThreadProcessId(hit, Some(&mut pid));
            let ours = pid == GetCurrentProcessId()
                && class[..length].iter().copied().eq("#32768".encode_utf16());
            if !ours {
                // The press still goes where it was aimed.
                let _ = EndMenu();
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}

fn split(l: isize) -> Pt {
    Pt::new(i32::from(l as i16), i32::from((l >> 16) as i16))
}

unsafe extern "system" fn pin_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Where the pointer was when the message was made. The window may have moved since, so a
    // client point would be wrong during a drag.
    // SAFETY: reads this thread's current message.
    let at = || split(unsafe { GetMessagePos() } as i32 as isize);
    let of = || serial(hwnd);
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ACTIVATE | WM_SETFOCUS => activated(),
        // Alt+F4 cannot reach a window without focus; a close from outside is not the user's.
        WM_CLOSE => {}
        WM_MOUSEMOVE => {
            enter(hwnd);
            push(PinEvent::Move(of(), at()));
        }
        WM_MOUSELEAVE => {
            forget(hwnd);
            push(PinEvent::Leave(of()));
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            // SAFETY: this thread's window takes the mouse until the button comes up.
            unsafe { SetCapture(hwnd) };
            push(if msg == WM_LBUTTONDOWN {
                PinEvent::Down(of(), at())
            } else {
                PinEvent::Double(of(), at())
            });
        }
        WM_LBUTTONUP => {
            push(PinEvent::Up(of(), at()));
            // SAFETY: gives up this thread's own capture.
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        // Also after our own release, when there is no press left to lose.
        WM_CAPTURECHANGED => push(PinEvent::Lost(of())),
        WM_RBUTTONUP => push(PinEvent::Menu(of(), at())),
        WM_MOUSEWHEEL => push(PinEvent::Wheel(
            of(),
            i32::from((w.0 >> 16) as i16),
            w.0 & MK_CONTROL.0 as usize != 0,
            split(l.0),
        )),
        ESCAPE => push(PinEvent::Escape(of())),
        // SAFETY: USER supplied these arguments on the owning thread.
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
    LRESULT(0)
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let (order, limit) = ORDER.get();
    match msg {
        WM_COPYDATA if l.0 != 0 => {
            // SAFETY: Windows keeps the marshalled structure and its bytes for this call.
            let (kind, bytes) = unsafe {
                let data = &*(l.0 as *const COPYDATASTRUCT);
                if data.cbData as usize > limit || data.lpData.is_null() {
                    return LRESULT(0);
                }
                (
                    data.dwData,
                    std::slice::from_raw_parts(data.lpData.cast::<u8>(), data.cbData as usize),
                )
            };
            let answer = ACCEPT
                .with_borrow_mut(|accept| accept.as_mut().map_or(0, |accept| accept(kind, bytes)));
            // The caller looks at what it accepted when its wait returns.
            push(PinEvent::Wake);
            return LRESULT(answer as isize);
        }
        WM_CLOSE => push(PinEvent::Quit),
        WM_DISPLAYCHANGE => push(PinEvent::Displays),
        WAKE => push(PinEvent::Wake),
        _ if msg == order => push(PinEvent::Order(w.0, l.0)),
        _ if msg == TASKBAR.get() => push(PinEvent::Displays),
        // SAFETY: USER supplied these arguments on the owning thread.
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::geom::Rect;

    fn style(window: &PinWindow) -> u32 {
        // SAFETY: reads a style of this thread's window.
        unsafe { GetWindowLongPtrW(HWND(window.raw() as *mut _), GWL_EXSTYLE) as u32 }
    }

    #[test]
    fn a_pin_window_never_activates_and_lets_the_mouse_through_only_when_told() {
        let window = PinWindow::open(7, "Orders").unwrap();
        let hwnd = HWND(window.raw() as *mut _);
        let always = WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0;
        assert_eq!(style(&window) & always, always);
        assert_eq!(style(&window) & WS_EX_TRANSPARENT.0, 0);
        window.through(true);
        assert_ne!(style(&window) & WS_EX_TRANSPARENT.0, 0);
        window.through(false);
        assert_eq!(style(&window) & WS_EX_TRANSPARENT.0, 0);
        let mut affinity = 0;
        // SAFETY: queries and messages to this thread's own window.
        unsafe {
            GetWindowDisplayAffinity(hwnd, &mut affinity).unwrap();
            assert_eq!(affinity, WDA_NONE.0);
            window.exclude(true).unwrap();
            GetWindowDisplayAffinity(hwnd, &mut affinity).unwrap();
            assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
            window.exclude(false).unwrap();
            GetWindowDisplayAffinity(hwnd, &mut affinity).unwrap();
            assert_eq!(affinity, WDA_NONE.0);
            let answer = SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None);
            assert_eq!(answer.0, MA_NOACTIVATE as isize);
        }
        window
            .show(
                &Tile {
                    rect: Rect::new(-9000, -9000, 2, 1),
                    bgra: &[0; 8],
                },
                255,
            )
            .unwrap();
        window.raise();
        window.move_to(Pt::new(-8000, -9000)).unwrap();
        assert!(is_pin(hwnd) && !is_pin(HWND::default()));
        let mut rect = RECT::default();
        // SAFETY: reads this thread's window.
        unsafe { GetWindowRect(hwnd, &mut rect) }.unwrap();
        assert_eq!((rect.left, rect.top, rect.right), (-8000, -9000, -7998));
    }

    #[test]
    fn messages_become_events_of_the_pin_they_were_sent_to() {
        let window = PinWindow::open(12, "").unwrap();
        let hwnd = HWND(window.raw() as *mut _);
        let send = |msg, w: usize, l: isize| {
            // SAFETY: synchronous messages to this thread's own window.
            unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(LPARAM(l))) };
        };
        EVENTS.with_borrow_mut(VecDeque::clear);
        let turned = ((-120i16) as u16 as usize) << 16;
        send(WM_MOUSEWHEEL, turned | MK_CONTROL.0 as usize, 5 | (9 << 16));
        send(ESCAPE, 0, 0);
        send(WM_CLOSE, 0, 0);
        send(WM_CAPTURECHANGED, 0, 0);
        assert_eq!(
            pin_events().unwrap(),
            [
                PinEvent::Wheel(12, -120, true, Pt::new(5, 9)),
                PinEvent::Escape(12),
                PinEvent::Lost(12),
            ]
        );
        assert_eq!(split(0xfff0_ffff_u32 as i32 as isize), Pt::new(-1, -16));
    }

    #[test]
    fn the_host_takes_requests_orders_and_broadcasts() {
        let order = WM_APP + 0x50;
        let title = format!("mdcap pins test {}", std::process::id());
        let host = PinHost::open("mdcap pin host test", &title, order, 8, |kind, bytes| {
            kind + bytes.len()
        })
        .unwrap();
        let hwnd = host.0.0;
        EVENTS.with_borrow_mut(VecDeque::clear);
        let ask = |bytes: &[u8]| {
            let data = COPYDATASTRUCT {
                dwData: 40,
                cbData: bytes.len() as u32,
                lpData: bytes.as_ptr() as *mut _,
            };
            let data = LPARAM(&raw const data as isize);
            // SAFETY: the data outlives the synchronous message to this thread's window.
            unsafe { SendMessageW(hwnd, WM_COPYDATA, None, Some(data)) }.0
        };
        assert_eq!(ask(b"ab"), 42);
        // Longer than agreed: refused without being read.
        assert_eq!(ask(b"123456789"), 0);
        // The answered one also ends the wait for events.
        assert_eq!(pin_events().unwrap(), [PinEvent::Wake]);
        // SAFETY: messages to this thread's own window.
        unsafe {
            PostMessageW(Some(hwnd), order, WPARAM(3), LPARAM(8)).unwrap();
            PostMessageW(Some(hwnd), WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0)).unwrap();
            PostMessageW(Some(hwnd), TASKBAR.get(), WPARAM(0), LPARAM(0)).unwrap();
        }
        host.waker().wake();
        // SAFETY: as above.
        unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
        assert_eq!(
            pin_events().unwrap(),
            [
                PinEvent::Order(3, 8),
                PinEvent::Displays,
                PinEvent::Displays,
                PinEvent::Wake,
                PinEvent::Quit,
            ]
        );
    }
}
