//! Non-activating Win32 windows and message delivery. The caller owns the model and drawing.

use crate::{Capture, Clock};
use mdcap_model::geom::{Pt, Rect};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU32, Ordering},
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{Dwm::DwmFlush, Gdi::*};
use windows::Win32::System::{LibraryLoader::GetModuleHandleW, Threading::*};
use windows::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
use windows::core::{Error, PCWSTR, Result, w};

const IMAGE: PCWSTR = w!("mdcap frozen display");
const SHADE: PCWSTR = w!("mdcap selection shade");
const TILE: PCWSTR = w!("mdcap drawn control");
const WAKE: u32 = WM_APP + 1;
thread_local! {
    static CLOSE_REQUESTED: Cell<bool> = const { Cell::new(false) };
    static WHEEL_BOUNDS: RefCell<Vec<(Rect, HWND)>> = const { RefCell::new(Vec::new()) };
}
static ACTIVATIONS: AtomicU32 = AtomicU32::new(0);

/// Returns the number of focus and active-window messages delivered to capture windows.
pub fn activation_count() -> u32 {
    ACTIVATIONS.load(Ordering::Relaxed)
}

/// Checks for a native close before starting background capture work.
pub fn close_requested() -> bool {
    CLOSE_REQUESTED.get()
}

/// The parts of the native key input used by the aiming model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Close or clear the selection.
    Escape,
    /// Close without stepping back through the selection.
    Close,
    /// A registered key that is only used as a held modifier.
    Swallow,
    /// A shortcut reserved for a future feature.
    Unavailable(&'static str),
    /// Confirm with Copy.
    Copy,
    /// Save the selection and put the resulting file path on the clipboard.
    CopyFile,
    /// Confirm with Save.
    Save,
    /// Pick a display or the whole desktop.
    Full,
    /// Pick the window at the pointer.
    Window,
    /// Move or resize in device pixels. The boolean selects resize.
    Nudge(i32, i32, bool),
    /// Enter one character of an exact size.
    Size(char),
    /// Remove the last size character.
    Backspace,
    /// Confirm a typed size, or Copy when there is no size in progress.
    Enter,
}

/// Modifier state sampled with a pointer message.
#[derive(Clone, Copy, Debug, Default)]
pub struct Modifiers {
    /// Constrain a drag to a square.
    pub shift: bool,
    /// Suspend snapping.
    pub ctrl: bool,
    /// Move the current rectangle instead of resizing it.
    pub space: bool,
}

/// An interface event in desktop device pixels, or a wake with no input attached.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// The pointer moved, with the current button state.
    Move(Pt, Modifiers, bool),
    /// The primary button was pressed.
    Down(Pt, Modifiers),
    /// The primary button was released.
    Up(Pt, Modifiers),
    /// The secondary button was released.
    Right,
    /// One registered key was pressed.
    Key(Key),
    /// The desktop changed or the window requested close.
    Close,
    /// No input, such as a worker completion or a timed wait ending.
    Wake,
}

/// Wakes the interface thread when a worker has returned its result.
#[derive(Clone, Copy)]
pub struct Wake(u32);

impl Wake {
    /// Ensures the interface has a queue and returns a sender usable from a worker.
    pub fn current() -> Self {
        // SAFETY: PeekMessage initializes the current queue. No message is removed.
        unsafe {
            let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
            Self(GetCurrentThreadId())
        }
    }

    /// Posts a wake to the owner. A wake after exit can be discarded.
    pub fn post(self) {
        // SAFETY: This posts only an application message with no borrowed pointers.
        unsafe {
            let _ = PostThreadMessageW(self.0, WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

/// A small premultiplied BGRA image to show at a device-pixel position.
pub struct Tile<'a> {
    /// Bounds in desktop device pixels.
    pub rect: Rect,
    /// Four bytes per pixel, top-down, with premultiplied alpha.
    pub bgra: &'a [u8],
}

struct Hwnd(HWND);
impl Drop for Hwnd {
    fn drop(&mut self) {
        // SAFETY: The handle belongs to this interface thread and is destroyed once.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct Surface {
    rect: Rect,
    image: Hwnd,
    shade: Hwnd,
}

/// A click-through notification window, independent of the capture overlay.
pub struct Notice(Hwnd);

impl Notice {
    /// Opens the pill at the supplied device-pixel rectangle without taking focus.
    pub fn new(tile: &Tile<'_>) -> Result<Self> {
        // SAFETY: Called on the interface thread. `present` copies the supplied pixels.
        unsafe {
            classes()?;
            let window = make(TILE, tile.rect, WS_EX_LAYERED | WS_EX_TRANSPARENT)?;
            present(window.0, tile, 255)?;
            Ok(Self(window))
        }
    }

    /// Presents the same pill with a new global opacity on the owning thread.
    pub fn opacity(&self, tile: &Tile<'_>, opacity: u8) -> Result<()> {
        // SAFETY: The HWND is live; `present` does not retain the supplied buffer.
        unsafe { present(self.0.0, tile, opacity) }
    }
}

/// Small, non-activating capture-test window included in screen copies.
pub struct Witness {
    window: Hwnd,
    rect: Rect,
    pixels: Vec<u8>,
}

impl Witness {
    /// Creates a visible solid square that can be changed without sending input.
    pub fn new(rect: Rect) -> Result<Self> {
        if rect.is_empty() || rect.w > 128 || rect.h > 128 {
            return Err(Error::new(E_INVALIDARG, "Invalid witness size"));
        }
        // SAFETY: The test fixture owns a small window on its calling thread.
        let window = unsafe {
            classes()?;
            let window = make(TILE, rect, WS_EX_LAYERED | WS_EX_TRANSPARENT)?;
            SetWindowDisplayAffinity(window.0, WDA_NONE)?;
            window
        };
        let mut witness = Self {
            window,
            rect,
            pixels: vec![0; rect.w as usize * rect.h as usize * 4],
        };
        witness.colour(false)?;
        Ok(witness)
    }

    /// Changes the square between two opaque colours.
    pub fn colour(&mut self, alternate: bool) -> Result<()> {
        let colour = if alternate {
            [235, 30, 35, 255]
        } else {
            [45, 225, 45, 255]
        };
        for pixel in self.pixels.as_chunks_mut::<4>().0 {
            *pixel = colour;
        }
        // SAFETY: UpdateLayeredWindow copies this borrowed buffer on the owner thread.
        unsafe {
            present(
                self.window.0,
                &Tile {
                    rect: self.rect,
                    bgra: &self.pixels,
                },
                255,
            )
        }
    }
}

struct Keys {
    ids: Vec<i32>,
    warnings: Vec<String>,
}
impl Drop for Keys {
    fn drop(&mut self) {
        // SAFETY: The registrations belong to the current thread and are no longer needed.
        unsafe {
            for id in &self.ids {
                let _ = UnregisterHotKey(None, *id);
            }
        }
    }
}

struct Wheel(HHOOK);

impl Wheel {
    fn install(bounds: Vec<(Rect, HWND)>) -> Result<Self> {
        // SAFETY: A low-level mouse hook runs on this installing thread, and is removed by Drop.
        let hook = unsafe {
            SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(wheel_hook),
                Some(GetModuleHandleW(None)?.into()),
                0,
            )?
        };
        WHEEL_BOUNDS.replace(bounds);
        Ok(Self(hook))
    }
}

impl Drop for Wheel {
    fn drop(&mut self) {
        WHEEL_BOUNDS.replace(Vec::new());
        // SAFETY: This is the unique owned hook and is removed on its installing thread.
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

fn over_overlay<T: Copy>(bounds: &[(Rect, T)], at: Pt) -> Option<T> {
    bounds
        .iter()
        .find_map(|(rect, target)| rect.contains(at).then_some(*target))
}

unsafe extern "system" fn wheel_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && matches!(w.0 as u32, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
        // SAFETY: WH_MOUSE_LL supplies MSLLHOOKSTRUCT with HC_ACTION until this callback returns.
        let point = unsafe { (*(l.0 as *const MSLLHOOKSTRUCT)).pt };
        if let Some(target) =
            WHEEL_BOUNDS.with_borrow(|bounds| over_overlay(bounds, Pt::new(point.x, point.y)))
        {
            // SAFETY: These are our own live image windows. No input is forwarded to other programs.
            unsafe {
                let _ = PostMessageW(Some(target), w.0 as u32, WPARAM(0), LPARAM(0));
            }
            return LRESULT(1);
        }
    }
    // SAFETY: Forward the unchanged native hook arguments to the next hook.
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// The frozen overlay. Its windows borrow the capture's pixels until this object is dropped.
pub struct Overlay<'a> {
    surfaces: Vec<Surface>,
    controls: Vec<Hwnd>,
    keys: Option<Keys>,
    wheel: Option<Wheel>,
    _capture: &'a Capture,
    /// Class, image window, upload, shade window, shade setup, keys, wheel, show and DWM costs in microseconds.
    pub presentation_us: [u32; 9],
}

impl<'a> Overlay<'a> {
    /// Shows each frozen display and its dimming plane together without activation.
    pub fn open(capture: &'a Capture, displays: &[Rect], clock: Clock) -> Result<Self> {
        // SAFETY: The windows borrow a live capture DC, and none are made visible until the batch.
        unsafe {
            let mut timings = [0; 9];
            let mut mark = clock.now();
            let mut lap = |slot: usize| {
                let now = clock.now();
                timings[slot] += clock.us(mark, now);
                mark = now;
            };
            classes()?;
            lap(0);
            CLOSE_REQUESTED.set(false);
            let mut surfaces = Vec::new();
            for &rect in displays {
                let image = make(IMAGE, rect, WS_EX_LAYERED)?;
                lap(1);
                // Give USER the opaque pixels while the image window is still hidden.
                UpdateLayeredWindow(
                    image.0,
                    None,
                    Some(&POINT {
                        x: rect.x,
                        y: rect.y,
                    }),
                    Some(&SIZE {
                        cx: rect.w,
                        cy: rect.h,
                    }),
                    Some(capture.dc),
                    Some(&POINT {
                        x: rect.x - capture.rect.x,
                        y: rect.y - capture.rect.y,
                    }),
                    COLORREF(0),
                    None,
                    ULW_OPAQUE,
                )?;
                if IsWindowVisible(image.0).as_bool() {
                    return Err(Error::new(
                        E_FAIL,
                        "Frozen image became visible during preparation",
                    ));
                }
                lap(2);
                let shade = make(SHADE, rect, WS_EX_LAYERED | WS_EX_TRANSPARENT)?;
                lap(3);
                SetLayeredWindowAttributes(shade.0, COLORREF(0), 82, LWA_ALPHA)?;
                lap(4);
                surfaces.push(Surface { rect, image, shade });
            }
            if surfaces.is_empty() {
                return Err(Error::new(E_FAIL, "No active display for the overlay"));
            }
            let mut batch = BeginDeferWindowPos(2 * surfaces.len() as i32)?;
            for surface in &surfaces {
                for hwnd in [&surface.image, &surface.shade] {
                    batch = DeferWindowPos(
                        batch,
                        hwnd.0,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    )?;
                }
            }
            EndDeferWindowPos(batch)?;
            lap(7);
            DwmFlush()?;
            lap(8);
            Ok(Self {
                surfaces,
                controls: Vec::new(),
                keys: None,
                wheel: None,
                _capture: capture,
                presentation_us: timings,
            })
        }
    }

    /// Installs temporary hotkeys and wheel routing after the first frame is presented.
    pub fn enable_input(&mut self, real_keys: bool, sample_keys: bool, clock: Clock) -> Result<()> {
        let start = clock.now();
        // SAFETY: Registrations are tied to the owner thread and removed by Keys.
        let keys = (real_keys || sample_keys).then(|| unsafe { register() });
        self.presentation_us[5] = clock.us(start, clock.now());
        self.keys = keys.filter(|_| real_keys);
        let start = clock.now();
        self.wheel = real_keys
            .then(|| Wheel::install(self.surfaces.iter().map(|s| (s.rect, s.image.0)).collect()))
            .transpose()?;
        self.presentation_us[6] = clock.us(start, clock.now());
        Ok(())
    }

    /// Takes hotkey registration warnings for the library log.
    pub fn take_key_warnings(&mut self) -> Vec<String> {
        self.keys
            .as_mut()
            .map_or_else(Vec::new, |keys| std::mem::take(&mut keys.warnings))
    }

    /// Cuts a bright rectangle out of the shade on every display it intersects.
    pub fn selection(&self, rect: Option<Rect>) -> Result<()> {
        for surface in &self.surfaces {
            let local = rect
                .and_then(|r| r.intersect(surface.rect))
                .map(|r| r.translate(-surface.rect.x, -surface.rect.y));
            // SAFETY: Regions remain local to this thread, or transfer to the HWND on success.
            unsafe {
                shade_region(surface, local)?;
            }
        }
        Ok(())
    }

    /// Shows small click-through control images in order and hides any old unused ones.
    pub fn controls(&mut self, images: &[Tile<'_>], alpha: u8) -> Result<()> {
        // SAFETY: Transfers each borrowed image into a temporary DIB used synchronously by USER.
        unsafe {
            for (i, image) in images.iter().enumerate() {
                if i == self.controls.len() {
                    self.controls
                        .push(make(TILE, image.rect, WS_EX_LAYERED | WS_EX_TRANSPARENT)?);
                }
                present(self.controls[i].0, image, alpha)?;
            }
            for unused in &self.controls[images.len()..] {
                let _ = ShowWindow(unused.0, SW_HIDE);
            }
        }
        Ok(())
    }

    /// Hides capture windows immediately and releases all temporary hotkeys.
    pub fn hide(&mut self) {
        // SAFETY: These HWNDs remain owned by this thread. Hiding does not activate them.
        unsafe {
            for surface in &self.surfaces {
                let _ = ShowWindow(surface.shade.0, SW_HIDE);
                let _ = ShowWindow(surface.image.0, SW_HIDE);
            }
            for hwnd in &self.controls {
                let _ = ShowWindow(hwnd.0, SW_HIDE);
            }
        }
        self.keys = None;
        self.wheel = None;
    }
}

/// Waits for a native message or the supplied deadline in milliseconds. `None` waits indefinitely.
pub fn next_event(timeout: Option<u32>) -> Result<Event> {
    // SAFETY: Messages are dispatched on the owner thread. Coordinates are copied out by value.
    unsafe {
        if CLOSE_REQUESTED.replace(false) {
            return Ok(Event::Close);
        }
        let mut message = MSG::default();
        if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if MsgWaitForMultipleObjectsEx(
                None,
                timeout.unwrap_or(INFINITE),
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            ) == WAIT_FAILED
            {
                return Err(Error::from_thread());
            }
            if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                return Ok(if CLOSE_REQUESTED.replace(false) {
                    Event::Close
                } else {
                    Event::Wake
                });
            }
        }
        if CLOSE_REQUESTED.replace(false) {
            return Ok(Event::Close);
        }
        let point = Pt::new(message.pt.x, message.pt.y);
        let mods = || Modifiers {
            shift: message.wParam.0 & 4 != 0,
            ctrl: GetAsyncKeyState(VK_CONTROL.0 as i32) < 0,
            space: GetAsyncKeyState(VK_SPACE.0 as i32) < 0,
        };
        Ok(match message.message {
            WM_MOUSEMOVE => Event::Move(point, mods(), message.wParam.0 & 1 != 0),
            WM_LBUTTONDOWN => Event::Down(point, mods()),
            WM_LBUTTONUP => Event::Up(point, mods()),
            WM_RBUTTONUP => Event::Right,
            WM_HOTKEY => BINDINGS
                .get(message.wParam.0)
                .map_or(Event::Wake, |b| Event::Key(b.2)),
            WM_QUIT | WM_CLOSE | WM_DISPLAYCHANGE => Event::Close,
            WAKE => Event::Wake,
            _ => {
                DispatchMessageW(&message);
                Event::Wake
            }
        })
    }
}

unsafe fn classes() -> Result<()> {
    // SAFETY: Class names and procedures have process lifetime. Black is a borrowed stock brush.
    unsafe {
        let module = GetModuleHandleW(None)?.into();
        let cross = LoadCursorW(None, IDC_CROSS)?;
        for (name, cursor, brush) in [
            (IMAGE, cross, HBRUSH::default()),
            (
                SHADE,
                HCURSOR::default(),
                HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ),
            (TILE, HCURSOR::default(), HBRUSH::default()),
        ] {
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: module,
                hCursor: cursor,
                hbrBackground: brush,
                lpszClassName: name,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_thread());
            }
        }
    }
    Ok(())
}

unsafe fn make(class: PCWSTR, rect: Rect, ex: WINDOW_EX_STYLE) -> Result<Hwnd> {
    // SAFETY: Class has already been registered. Layout is in physical pixels on this thread.
    unsafe {
        let hwnd = Hwnd(CreateWindowExW(
            ex | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            PCWSTR::null(),
            WS_POPUP,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?);
        SetWindowDisplayAffinity(hwnd.0, WDA_EXCLUDEFROMCAPTURE)?;
        Ok(hwnd)
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ACTIVATE | WM_SETFOCUS => {
            ACTIVATIONS.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_CLOSE | WM_DISPLAYCHANGE => {
            CLOSE_REQUESTED.set(true);
            // SAFETY: This posts a wake to the current GUI thread without borrowed data.
            unsafe {
                let _ = PostThreadMessageW(GetCurrentThreadId(), WAKE, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => LRESULT(0),
        // SAFETY: USER supplied these arguments on the owning thread.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

unsafe fn shade_region(surface: &Surface, hole: Option<Rect>) -> Result<()> {
    // SAFETY: Created regions are checked before use. USER owns the outer region only on success.
    unsafe {
        let outer = CreateRectRgn(0, 0, surface.rect.w, surface.rect.h);
        if outer.is_invalid() {
            return Err(Error::from_thread());
        }
        if let Some(hole) = hole {
            let inner = CreateRectRgn(hole.x, hole.y, hole.right(), hole.bottom());
            if inner.is_invalid() {
                let _ = DeleteObject(outer.into());
                return Err(Error::from_thread());
            }
            let kind = CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
            let _ = DeleteObject(inner.into());
            if kind == RGN_ERROR {
                let _ = DeleteObject(outer.into());
                return Err(Error::from_thread());
            }
        }
        if SetWindowRgn(surface.shade.0, Some(outer), true) == 0 {
            let _ = DeleteObject(outer.into());
            return Err(Error::from_thread());
        }
    }
    Ok(())
}

unsafe fn present(hwnd: HWND, image: &Tile<'_>, alpha: u8) -> Result<()> {
    let r = image.rect;
    if r.is_empty()
        || (r.w as usize)
            .checked_mul(r.h as usize)
            .and_then(|n| n.checked_mul(4))
            != Some(image.bgra.len())
    {
        return Err(Error::new(E_INVALIDARG, "Invalid overlay image"));
    }
    // SAFETY: The DIB matches the validated buffer. UpdateLayeredWindow copies synchronously.
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: r.w,
                biHeight: -r.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(Error::from_thread());
        }
        let result = (|| {
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(dc, bitmap.into());
            if old.is_invalid() {
                let _ = DeleteObject(bitmap.into());
                return Err(Error::from_thread());
            }
            ptr::copy_nonoverlapping(image.bgra.as_ptr(), bits.cast(), image.bgra.len());
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let result = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT { x: r.x, y: r.y }),
                Some(&SIZE { cx: r.w, cy: r.h }),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            result?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Ok(())
        })();
        let _ = DeleteDC(dc);
        result
    }
}

const BINDINGS: &[(u16, u32, Key)] = &[
    (VK_ESCAPE.0, 0, Key::Escape),
    (VK_RETURN.0, 0, Key::Enter),
    (VK_C.0, MOD_CONTROL.0, Key::Copy),
    (VK_C.0, MOD_CONTROL.0 | MOD_SHIFT.0, Key::CopyFile),
    (VK_S.0, MOD_CONTROL.0, Key::Save),
    (VK_F.0, 0, Key::Full),
    (VK_W.0, 0, Key::Window),
    (VK_BACK.0, 0, Key::Backspace),
    (VK_LEFT.0, 0, Key::Nudge(-1, 0, false)),
    (VK_RIGHT.0, 0, Key::Nudge(1, 0, false)),
    (VK_UP.0, 0, Key::Nudge(0, -1, false)),
    (VK_DOWN.0, 0, Key::Nudge(0, 1, false)),
    (VK_LEFT.0, MOD_SHIFT.0, Key::Nudge(-1, 0, true)),
    (VK_RIGHT.0, MOD_SHIFT.0, Key::Nudge(1, 0, true)),
    (VK_UP.0, MOD_SHIFT.0, Key::Nudge(0, -1, true)),
    (VK_DOWN.0, MOD_SHIFT.0, Key::Nudge(0, 1, true)),
    (VK_LEFT.0, MOD_CONTROL.0, Key::Nudge(-10, 0, false)),
    (VK_RIGHT.0, MOD_CONTROL.0, Key::Nudge(10, 0, false)),
    (VK_UP.0, MOD_CONTROL.0, Key::Nudge(0, -10, false)),
    (VK_DOWN.0, MOD_CONTROL.0, Key::Nudge(0, 10, false)),
    (
        VK_LEFT.0,
        MOD_CONTROL.0 | MOD_SHIFT.0,
        Key::Nudge(-10, 0, true),
    ),
    (
        VK_RIGHT.0,
        MOD_CONTROL.0 | MOD_SHIFT.0,
        Key::Nudge(10, 0, true),
    ),
    (
        VK_UP.0,
        MOD_CONTROL.0 | MOD_SHIFT.0,
        Key::Nudge(0, -10, true),
    ),
    (
        VK_DOWN.0,
        MOD_CONTROL.0 | MOD_SHIFT.0,
        Key::Nudge(0, 10, true),
    ),
    (VK_SPACE.0, 0, Key::Swallow),
    (VK_SPACE.0, MOD_SHIFT.0, Key::Swallow),
    (VK_SPACE.0, MOD_CONTROL.0, Key::Swallow),
    (VK_SPACE.0, MOD_SHIFT.0 | MOD_CONTROL.0, Key::Swallow),
    (VK_F4.0, MOD_ALT.0, Key::Close),
    (VK_ESCAPE.0, MOD_SHIFT.0, Key::Unavailable("Discard")),
    (VK_TAB.0, 0, Key::Unavailable("Live capture")),
    (VK_L.0, 0, Key::Unavailable("Last region")),
    (VK_O.0, 0, Key::Unavailable("Freeform")),
    (VK_S.0, 0, Key::Unavailable("Scrolling")),
    (VK_P.0, 0, Key::Unavailable("Pointer layer")),
    (VK_A.0, 0, Key::Unavailable("Window alone and arrow")),
    (VK_C.0, 0, Key::Unavailable("Copy colour")),
    (VK_R.0, 0, Key::Unavailable("Rectangle annotation")),
    (VK_E.0, 0, Key::Unavailable("Ellipse")),
    (VK_D.0, 0, Key::Unavailable("Pen")),
    (VK_H.0, 0, Key::Unavailable("Highlighter")),
    (VK_T.0, 0, Key::Unavailable("Text annotation")),
    (VK_N.0, 0, Key::Unavailable("Step marker")),
    (VK_B.0, 0, Key::Unavailable("Callout")),
    (VK_G.0, 0, Key::Unavailable("Spotlight")),
    (VK_M.0, 0, Key::Unavailable("Magnifier")),
    (VK_U.0, 0, Key::Unavailable("Measure")),
    (VK_I.0, 0, Key::Unavailable("Colour picker")),
    (VK_K.0, 0, Key::Unavailable("Crop tool")),
    (VK_DELETE.0, 0, Key::Unavailable("Delete annotation")),
    (
        VK_S.0,
        MOD_CONTROL.0 | MOD_SHIFT.0,
        Key::Unavailable("Save as"),
    ),
    (VK_P.0, MOD_CONTROL.0, Key::Unavailable("Pin")),
    (VK_T.0, MOD_CONTROL.0, Key::Unavailable("Recognise text")),
    (VK_E.0, MOD_CONTROL.0, Key::Unavailable("Edit")),
    (VK_A.0, MOD_CONTROL.0, Key::Unavailable("Select text")),
    (VK_Z.0, MOD_CONTROL.0, Key::Unavailable("Undo")),
    (VK_Y.0, MOD_CONTROL.0, Key::Unavailable("Redo")),
    (VK_A.0, MOD_SHIFT.0, Key::Unavailable("Line")),
    (
        VK_F.0,
        MOD_SHIFT.0,
        Key::Unavailable("Full screen shortcut"),
    ),
    (VK_I.0, MOD_SHIFT.0, Key::Unavailable("Set drawing colour")),
    (VK_X.0, MOD_SHIFT.0, Key::Unavailable("Redact")),
    (VK_X.0, 0, Key::Size('x')),
    (VK_0.0, 0, Key::Size('0')),
    (VK_1.0, 0, Key::Size('1')),
    (VK_2.0, 0, Key::Size('2')),
    (VK_3.0, 0, Key::Size('3')),
    (VK_4.0, 0, Key::Size('4')),
    (VK_5.0, 0, Key::Size('5')),
    (VK_6.0, 0, Key::Size('6')),
    (VK_7.0, 0, Key::Size('7')),
    (VK_8.0, 0, Key::Size('8')),
    (VK_9.0, 0, Key::Size('9')),
];

unsafe fn register() -> Keys {
    let mut result = Keys {
        ids: Vec::new(),
        warnings: Vec::new(),
    };
    for (i, &(vk, mods, key)) in BINDINGS.iter().enumerate() {
        let no_repeat = if matches!(key, Key::Nudge(..)) {
            0
        } else {
            MOD_NOREPEAT.0
        };
        // SAFETY: The thread owns its hotkey queue, and Keys removes each successful registration.
        match unsafe {
            RegisterHotKey(
                None,
                i as i32,
                HOT_KEY_MODIFIERS(mods | no_repeat),
                u32::from(vk),
            )
        } {
            Ok(()) => result.ids.push(i as i32),
            Err(error) => {
                result.warnings.push(format!(
                    "Overlay key {key:?} (virtual key {vk}) is unavailable: {error}"
                ));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_sent_closes_become_model_events_without_relying_on_posted_windows_messages() {
        let _ = Wake::current();
        for message in [WM_DISPLAYCHANGE, WM_CLOSE] {
            // SAFETY: The two branches ignore HWND and use only the calling thread's queue.
            unsafe {
                window_proc(HWND::default(), message, WPARAM(0), LPARAM(0));
            }
            assert!(close_requested());
            assert!(matches!(next_event(Some(0)).unwrap(), Event::Close));
            assert!(!close_requested());
            assert!(matches!(next_event(Some(0)).unwrap(), Event::Wake));
        }
    }

    #[test]
    fn wheel_is_reserved_over_the_overlay_and_not_between_displays() {
        let bounds = [
            (Rect::new(-100, 0, 100, 100), 0),
            (Rect::new(0, 50, 100, 100), 1),
        ];
        assert_eq!(over_overlay(&bounds, Pt::new(-1, 0)), Some(0));
        assert_eq!(over_overlay(&bounds, Pt::new(0, 50)), Some(1));
        assert_eq!(over_overlay(&bounds, Pt::new(0, 49)), None);
        assert_eq!(over_overlay::<i32>(&[], Pt::new(-1, 0)), None);
    }

    #[test]
    fn overlay_reserves_unavailable_shortcuts_as_well_as_space_and_alt_f4() {
        let key = |vk: VIRTUAL_KEY, mods: u32| {
            BINDINGS
                .iter()
                .find(|entry| entry.0 == vk.0 && entry.1 == mods)
                .map(|entry| entry.2)
        };
        assert_eq!(key(VK_SPACE, 0), Some(Key::Swallow));
        assert_eq!(key(VK_F4, MOD_ALT.0), Some(Key::Close));
        for vk in [VK_TAB, VK_L, VK_O, VK_S, VK_P, VK_A, VK_C, VK_DELETE] {
            assert!(matches!(key(vk, 0), Some(Key::Unavailable(_))));
        }
        for vk in [VK_P, VK_T, VK_E, VK_Z, VK_Y] {
            assert!(matches!(key(vk, MOD_CONTROL.0), Some(Key::Unavailable(_))));
        }
        for vk in [VK_F, VK_ESCAPE] {
            assert!(matches!(key(vk, MOD_SHIFT.0), Some(Key::Unavailable(_))));
        }
        assert!(matches!(
            key(VK_S, MOD_CONTROL.0 | MOD_SHIFT.0),
            Some(Key::Unavailable(_))
        ));
        for vk in VK_1.0..=VK_9.0 {
            assert!(matches!(key(VIRTUAL_KEY(vk), 0), Some(Key::Size(_))));
        }
    }

    #[test]
    fn the_key_table_never_registers_the_same_combination_twice() {
        let keys: std::collections::HashSet<_> =
            BINDINGS.iter().map(|(vk, mods, _)| (vk, mods)).collect();
        assert_eq!(keys.len(), BINDINGS.len());
        assert_eq!(activation_count(), 0);
        Wake::current().post();
        assert!(matches!(next_event(Some(0)).unwrap(), Event::Wake));
    }
}
