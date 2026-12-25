//! Non-activating Win32 windows and message delivery. The caller owns the model and drawing.

use crate::{Capture, Clock};
use mdcap_model::geom::{Pt, Rect};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr,
    rc::Rc,
    sync::atomic::{AtomicU32, Ordering},
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{Dwm::DwmFlush, Gdi::*};
use windows::Win32::System::{LibraryLoader::GetModuleHandleW, Threading::*};
use windows::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
use windows::core::{Error, PCWSTR, Result, w};

/// Returns the desktop work area for a display in device pixels.
pub fn work_area(display: Rect) -> Rect {
    // SAFETY: The monitor query only writes to this initialized local buffer.
    unsafe {
        let monitor = MonitorFromPoint(
            POINT {
                x: display.x,
                y: display.y,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            crate::desktop::physical(info.rcWork)
                .intersect(display)
                .unwrap_or(display)
        } else {
            display
        }
    }
}

/// Offers an existing file to the shell's drag loop. Use an STA or uninitialized thread.
/// Returns `Ok(false)` when the mouse button was already released before staging finished.
pub fn drag_file(path: &std::path::Path) -> Result<bool> {
    drag_files(&[path])
}

/// Offers existing files to the shell's drag loop, all in one drag. Run on the source window's
/// thread for interactive drags so OLE receives mouse release and Escape.
pub fn drag_files(paths: &[&std::path::Path]) -> Result<bool> {
    use windows::Win32::System::Ole::{
        DROPEFFECT_COPY, IDropSource, OleInitialize, OleUninitialize,
    };
    use windows::Win32::UI::Shell::SHDoDragDrop;
    // SAFETY: All shell objects are created and released on this thread. OleInitialize
    // also succeeds on an existing STA and must be balanced even then.
    unsafe {
        OleInitialize(None)?;
        let result = file_data(paths).and_then(|data| {
            // Staging a large PNG can outlast the gesture. Never enter a modal drag
            // loop after the release: no further button-up is guaranteed to arrive.
            let primary = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
                VK_RBUTTON
            } else {
                VK_LBUTTON
            };
            if GetAsyncKeyState(i32::from(primary.0)) >= 0 {
                return Ok(false);
            }
            SHDoDragDrop(None, &data, None::<&IDropSource>, DROPEFFECT_COPY).map(|_| true)
        });
        OleUninitialize();
        result
    }
}

/// The absolute path as the shell and other programs take it: `\\?\C:\x`, which a canonical
/// library path is, becomes `C:\x`, and `\\?\UNC\server\share` becomes `\\server\share`.
pub fn plain_path(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    use std::path::{Component, Prefix};
    let path = std::path::absolute(path)?;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Ok(path);
    };
    let start = match prefix.kind() {
        Prefix::VerbatimDisk(letter) => format!(r"{}:\", char::from(letter)),
        Prefix::VerbatimUNC(server, share) => format!(
            r"\\{}\{}\",
            server.to_string_lossy(),
            share.to_string_lossy()
        ),
        _ => return Ok(path),
    };
    let mut plain = std::path::PathBuf::from(start);
    plain.extend(parts.filter(|part| !matches!(part, Component::RootDir)));
    Ok(plain)
}

/// The shell's own data object for these files, as Explorer makes one for a selection.
fn file_data(paths: &[&std::path::Path]) -> Result<windows::Win32::System::Com::IDataObject> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        System::Com::{CoTaskMemFree, IBindCtx},
        UI::Shell::{
            BHID_DataObject, Common::ITEMIDLIST, IShellItem, SHCreateItemFromParsingName,
            SHCreateShellItemArrayFromIDLists, SHGetIDListFromObject,
        },
    };
    struct Lists(Vec<*const ITEMIDLIST>);
    impl Drop for Lists {
        fn drop(&mut self) {
            for list in &self.0 {
                // SAFETY: each list came from the shell, which leaves it to the caller to free.
                unsafe { CoTaskMemFree(Some(list.cast())) };
            }
        }
    }
    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        let path = plain_path(path).map_err(|error| Error::new(E_INVALIDARG, error.to_string()))?;
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the terminated name outlives the call, in the caller's apartment.
        items.push(unsafe {
            SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR(name.as_ptr()),
                None::<&IBindCtx>,
            )?
        });
    }
    if let [item] = items.as_slice() {
        // SAFETY: the item is alive and belongs to this apartment.
        return unsafe { item.BindToHandler(None::<&IBindCtx>, &BHID_DataObject) };
    }
    let mut lists = Lists(Vec::with_capacity(items.len()));
    for item in &items {
        // SAFETY: as above; the list is freed by `Lists`.
        lists.0.push(unsafe { SHGetIDListFromObject(item)? });
    }
    // SAFETY: the lists live until the array has copied them.
    unsafe {
        SHCreateShellItemArrayFromIDLists(&lists.0)?
            .BindToHandler(None::<&IBindCtx>, &BHID_DataObject)
    }
}

const IMAGE: PCWSTR = w!("mdcap frozen display");
const SHADE: PCWSTR = w!("mdcap selection shade");
const TILE: PCWSTR = w!("mdcap drawn control");
const WAKE: u32 = WM_APP + 1;
thread_local! {
    static INPUT_TICK: Cell<u32> = const { Cell::new(0) };
    static CLOSE_REQUESTED: Cell<bool> = const { Cell::new(false) };
    static WHEEL_BOUNDS: RefCell<Vec<(Rect, HWND)>> = const { RefCell::new(Vec::new()) };
}
static ACTIVATIONS: AtomicU32 = AtomicU32::new(0);

/// Returns the number of focus and active-window messages delivered to capture windows.
pub fn activation_count() -> u32 {
    ACTIVATIONS.load(Ordering::Relaxed)
}

/// Counts a focus or activation message, which no window of ours should ever get.
pub(crate) fn activated() {
    ACTIVATIONS.fetch_add(1, Ordering::Relaxed);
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
    /// Explicitly throw away the capture.
    Discard,
    /// Repeat the last region.
    LastRegion,
    /// Copy the loupe's centre colour.
    Colour,
    /// Switch between the frozen picture and the live desktop.
    Live,
    /// A registered key that is only used as a held modifier.
    Swallow,
    /// A shortcut reserved for a future feature. It is swallowed and does nothing in the
    /// screenshot overlay; the recording picker reads S, R, P and T from it.
    Unavailable(&'static str),
    /// Confirm with Copy.
    Copy,
    /// Save the selection and put the resulting file path on the clipboard.
    CopyFile,
    Edit,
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
    /// Names these pixels: a window that shows them already is left alone. 0 names nothing.
    pub serial: u64,
}

/// How much of black the dimming plane has, of 255: 45 %.
pub const SHADE_ALPHA: u8 = 115;

/// The pointer's shape over the overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerShape {
    /// The system's thin cross, until the overlay's own lines are there.
    #[default]
    Cross,
    /// None: a crosshair is drawn in its place.
    Hidden,
    Arrow,
    Move,
    /// Along an edge or a corner that is dragged.
    Vertical,
    Horizontal,
    /// From the upper left to the lower right, and the other way.
    Falling,
    Rising,
    Text,
}

thread_local! {
    static CURSOR: Cell<PointerShape> = const { Cell::new(PointerShape::Cross) };
}

/// Shows a cursor over the overlay's windows from now on. USER asks again at each move.
pub fn set_pointer_shape(cursor: PointerShape) {
    if CURSOR.replace(cursor) != cursor {
        // SAFETY: Only sets this thread's cursor, which shows while the pointer is over its
        // windows.
        unsafe { show_cursor(cursor) };
    }
}

unsafe fn show_cursor(cursor: PointerShape) {
    let name = match cursor {
        PointerShape::Cross => IDC_CROSS,
        PointerShape::Arrow => IDC_ARROW,
        PointerShape::Move => IDC_SIZEALL,
        PointerShape::Vertical => IDC_SIZENS,
        PointerShape::Horizontal => IDC_SIZEWE,
        PointerShape::Falling => IDC_SIZENWSE,
        PointerShape::Rising => IDC_SIZENESW,
        PointerShape::Text => IDC_IBEAM,
        PointerShape::Hidden => {
            // SAFETY: No handle hides the cursor over this thread's windows.
            unsafe { SetCursor(None) };
            return;
        }
    };
    // SAFETY: The system's own cursors are shared and never freed.
    unsafe {
        if let Ok(handle) = LoadCursorW(None, name) {
            SetCursor(Some(handle));
        }
    }
}

pub(crate) struct Hwnd(pub(crate) HWND);
impl Drop for Hwnd {
    fn drop(&mut self) {
        crate::spoken::forget(self.0);
        // SAFETY: The handle belongs to this interface thread and is destroyed once.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub(crate) struct Surface {
    rect: Rect,
    pub(crate) image: Hwnd,
    shade: Hwnd,
    pub(crate) live_input: Option<Hwnd>,
}

/// The top-down BGRA bytes of one display's replacement picture. The overlay keeps them for
/// as long as it shows them, so whoever asks what is on screen gets the bytes that were
/// uploaded and not a copy somebody else remembered.
pub type Raster = Rc<dyn AsRef<[u8]>>;

/// What one display of the overlay is known to show.
#[derive(Clone)]
pub enum Shown {
    /// The picture taken at the key.
    Original,
    /// A replacement picture: exactly these bytes.
    Raster(Raster),
    /// Nothing is known: an upload failed, and so did putting the key-time picture back.
    /// Nothing may be shared from this display until a picture is presented again.
    Unknown,
}

impl Shown {
    fn known(&self) -> bool {
        !matches!(self, Shown::Unknown)
    }
}

/// Shows a replacement picture (`Some`) or the key-time picture (`None`) on one display.
type Upload<'a> = dyn FnMut(usize, Option<&[u8]>) -> Result<()> + 'a;

/// Uploads `pictures` to the displays they name and records, per display, what the window
/// shows afterwards. `upload(index, Some(bytes))` shows a replacement on that display and
/// `upload(index, None)` shows the key-time picture.
///
/// A display's record is the outcome of the last upload to it and nothing else: it becomes
/// [`Shown::Unknown`] before an upload starts and is set again only from that upload's
/// result. When any upload fails, every display the call named gets the key-time picture
/// back, so one call never leaves a mix of old and new pictures; a display where that fails
/// too stays unknown.
fn track(
    shown: &mut [Shown],
    rects: &[Rect],
    pictures: Vec<(Rect, Raster)>,
    upload: &mut Upload<'_>,
) -> Result<()> {
    let targets: Vec<(usize, Raster)> = pictures
        .into_iter()
        .filter_map(|(rect, raster)| Some((rects.iter().position(|r| *r == rect)?, raster)))
        .collect();
    let mut failed = None;
    for (index, raster) in &targets {
        shown[*index] = Shown::Unknown;
        match upload(*index, Some((**raster).as_ref())) {
            Ok(()) => shown[*index] = Shown::Raster(Rc::clone(raster)),
            Err(error) => {
                failed = Some(error);
                break;
            }
        }
    }
    let Some(error) = failed else {
        return Ok(());
    };
    for (index, _) in &targets {
        shown[*index] = Shown::Unknown;
        if upload(*index, None).is_ok() {
            shown[*index] = Shown::Original;
        }
    }
    Err(error)
}

fn sample(rect: Rect, bgra: &[u8], at: Pt) -> Option<u32> {
    rect.contains(at).then_some(())?;
    let i = ((at.y - rect.y) as usize * rect.w as usize + (at.x - rect.x) as usize) * 4;
    Some(u32::from_le_bytes(bgra.get(i..i + 4)?.try_into().ok()?) & 0xff_ffff)
}

/// A bitmap that stays alive between frames, selected into its own device context.
struct Canvas {
    rect: Rect,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

impl Canvas {
    fn new(rect: Rect) -> Result<Self> {
        if rect.is_empty()
            || (rect.w as usize)
                .checked_mul(rect.h as usize)
                .and_then(|n| n.checked_mul(4))
                .is_none()
        {
            return Err(Error::new(E_INVALIDARG, "Invalid overlay image"));
        }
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
        // SAFETY: The section matches the validated size; every object is released on each
        // failure path and by Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(Error::from_thread());
            }
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = match CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    let _ = DeleteDC(dc);
                    return Err(error);
                }
            };
            let old = SelectObject(dc, bitmap.into());
            if old.is_invalid() || bits.is_null() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return Err(Error::from_thread());
            }
            Ok(Self {
                rect,
                dc,
                bitmap,
                old,
                bits: bits.cast(),
            })
        }
    }

    /// The bytes of one row between two columns.
    fn row(&mut self, y: i32, x: i32, width: i32) -> &mut [u8] {
        let r = self.rect;
        assert!(y >= 0 && y < r.h && x >= 0 && width >= 0 && x + width <= r.w);
        // SAFETY: The section holds `w * h * 4` bytes and the range was just checked. The
        // exclusive borrow of `self` keeps the slice unique.
        unsafe {
            std::slice::from_raw_parts_mut(
                self.bits.add((y as usize * r.w as usize + x as usize) * 4),
                width as usize * 4,
            )
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: These objects were created by `new` on this thread and are released once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The annotation layer over the frozen selection, for [`Overlay::controls_with_preview`].
pub struct PreviewLayer<'a> {
    /// The selection in desktop device pixels.
    pub rect: Rect,
    /// The part that changed since the last call, in the layer's own pixels. `None` when
    /// nothing did.
    pub dirty: Option<Rect>,
    /// Writes premultiplied BGRA for one row: the row, its first column, and the bytes of
    /// the columns that follow it.
    pub rows: &'a mut dyn FnMut(i32, i32, &mut [u8]),
}

/// Hidden image and shade windows reserved for the standby timing experiment.
pub struct HiddenSurfaces(Vec<Surface>);

impl HiddenSurfaces {
    /// Creates the display windows on this thread without uploading pixels or showing them.
    pub fn prepare(displays: &[Rect]) -> Result<Self> {
        // SAFETY: Registration uses this executable's module and static class names.
        unsafe { classes()? };
        CLOSE_REQUESTED.set(false);
        // SAFETY: These HWNDs are created hidden on their owning interface thread.
        let surfaces = displays
            .iter()
            .copied()
            .map(|rect| unsafe {
                Ok(Surface {
                    rect,
                    image: make(IMAGE, rect, WS_EX_LAYERED)?,
                    shade: make(SHADE, rect, WS_EX_LAYERED | WS_EX_TRANSPARENT)?,
                    live_input: None,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self(surfaces))
    }
}

/// A click-through notification window, independent of the capture overlay.
pub struct Notice(pub(crate) Hwnd);

impl Notice {
    /// Opens the pill at the supplied device-pixel rectangle without taking focus.
    pub fn new(tile: &Tile<'_>) -> Result<Self> {
        Self::open(tile, true)
    }

    /// Shows a thumbnail that can receive pointer events without activating.
    pub fn interactive(tile: &Tile<'_>) -> Result<Self> {
        Self::open(tile, false)
    }

    fn open(tile: &Tile<'_>, click_through: bool) -> Result<Self> {
        // SAFETY: Called on the interface thread. `present` copies the supplied pixels.
        unsafe {
            classes()?;
            let mut style = WS_EX_LAYERED;
            if click_through {
                style |= WS_EX_TRANSPARENT;
            }
            let window = make(TILE, tile.rect, style)?;
            present(window.0, tile, 255)?;
            Ok(Self(window))
        }
    }

    /// Presents the same pill with a new global opacity on the owning thread.
    pub fn opacity(&self, tile: &Tile<'_>, opacity: u8) -> Result<()> {
        // SAFETY: The HWND is live; `present` does not retain the supplied buffer.
        unsafe { present(self.0.0, tile, opacity) }
    }

    /// Lets presses through to what lies under the window, or takes them.
    pub fn let_through(&self, through: bool) {
        // SAFETY: The HWND is live and belongs to this thread; only its hit testing changes.
        unsafe {
            let style = GetWindowLongPtrW(self.0.0, GWL_EXSTYLE);
            let bit = WS_EX_TRANSPARENT.0 as isize;
            let next = if through { style | bit } else { style & !bit };
            if next != style {
                SetWindowLongPtrW(self.0.0, GWL_EXSTYLE, next);
            }
        }
    }

    /// Tracks a press on the thumbnail until release or the start of the shell's drag.
    pub fn capture_pointer(&self, pressed: bool) {
        // SAFETY: This belongs to the interface thread. Capture never activates the window.
        unsafe {
            if pressed {
                let _ = SetCapture(self.0.0);
            } else if GetCapture() == self.0.0 {
                let _ = ReleaseCapture();
            }
        }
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
                    serial: 0,
                },
                255,
            )
        }
    }
}

/// Scope guard for the small key set installed before capture.
pub struct EarlyKeys(Option<Keys>);

impl EarlyKeys {
    /// Reserves Esc, Enter, and the four Space combinations before taking the bitmap.
    pub fn register(enabled: bool) -> Self {
        // SAFETY: The caller is the owner of the hotkey queue.
        Self(enabled.then(|| unsafe { register(true) }))
    }

    /// Times six registration calls using only the two keys reserved for automation.
    pub fn measure_spare_keys() {
        // SAFETY: Each successful reservation is local to this thread and released immediately.
        unsafe {
            for i in 0..6 {
                let vk = if i % 2 == 0 { VK_F10 } else { VK_F11 };
                if RegisterHotKey(
                    None,
                    999,
                    MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                    u32::from(vk.0),
                )
                .is_ok()
                {
                    let _ = UnregisterHotKey(None, 999);
                }
            }
        }
    }
}

/// Esc alone, held while a delayed capture counts down. Everything else still reaches the
/// program the user is preparing for the picture.
pub struct EscapeKey(Keys);

impl EscapeKey {
    /// Takes Esc for the calling thread until this value is dropped. It arrives as
    /// [`Key::Escape`], as on the overlay.
    pub fn register() -> Self {
        // SAFETY: The caller owns the hotkey queue, and Keys removes the registration.
        Self(unsafe { register_where(|key| key == Key::Escape) })
    }

    /// Why Esc could not be taken, when another program holds it.
    pub fn warning(&self) -> Option<&str> {
        self.0.warnings.first().map(String::as_str)
    }
}

/// The keys of a scrolling capture: Enter ends it, Esc cancels it, and `A` turns the
/// automatic mode on and off. Every other key still reaches the program that is scrolled.
pub struct ScrollKeys(Keys);

impl ScrollKeys {
    /// Takes the keys for the calling thread until this value is dropped. They arrive as they
    /// do on the overlay.
    pub fn register() -> Self {
        // SAFETY: The caller owns the hotkey queue, and Keys removes the registrations.
        Self(unsafe {
            register_where(|key| {
                matches!(key, Key::Enter | Key::Escape | Key::Unavailable(HINT_ARROW))
            })
        })
    }

    /// Which keys another program holds.
    pub fn warnings(&self) -> &[String] {
        &self.0.warnings
    }
}

/// What a hidden overlay took back from the system, for [`Overlay::resume`].
#[derive(Clone, Copy, Debug)]
pub struct Suspended {
    early: bool,
    keys: bool,
    wheel: bool,
}

struct Keys {
    ids: Vec<i32>,
    warnings: Vec<String>,
    /// Esc was not free, and is asked for again.
    escape_later: bool,
}
impl Drop for Keys {
    fn drop(&mut self) {
        // SAFETY: The registrations belong to the current thread and are no longer needed.
        unsafe {
            for id in &self.ids {
                let _ = UnregisterHotKey(None, *id);
            }
            if self.escape_later {
                late_escape_ends();
                let _ = UnregisterHotKey(None, escape_id());
            }
        }
    }
}

/// How long and how often Esc is asked for again when it was not free. The child that had it may
/// be on its way out: the resident ends a notice and sends the next capture in one go.
const ESCAPE_TRIES: u32 = 40;
const ESCAPE_AGAIN_MS: u32 = 50;

thread_local! {
    /// The timer that asks for Esc again, and how often it still does.
    static LATE_ESCAPE: Cell<Option<(usize, u32)>> = const { Cell::new(None) };
}

fn escape_id() -> i32 {
    BINDINGS
        .iter()
        .position(|(_, _, key)| *key == Key::Escape)
        .expect("Esc is bound") as i32
}

/// Asks for Esc again in a moment. [`next_event`] does it, so nothing waits for it.
unsafe fn escape_later() {
    // SAFETY: A timer without a window belongs to the calling thread, as the hotkeys do.
    unsafe {
        late_escape_ends();
        let timer = SetTimer(None, 0, ESCAPE_AGAIN_MS, None);
        if timer != 0 {
            LATE_ESCAPE.set(Some((timer, ESCAPE_TRIES)));
        }
    }
}

unsafe fn late_escape_ends() {
    if let Some((timer, _)) = LATE_ESCAPE.take() {
        // SAFETY: The timer is this thread's own.
        let _ = unsafe { KillTimer(None, timer) };
    }
}

/// One more try, when `timer` is the one for it. False is that the timer is somebody else's.
unsafe fn escape_again(timer: usize) -> bool {
    let Some((ours, left)) = LATE_ESCAPE.get().filter(|(ours, _)| *ours == timer) else {
        return false;
    };
    // SAFETY: The thread owns its hotkey queue. Keys removes the registration.
    unsafe {
        let taken = RegisterHotKey(None, escape_id(), MOD_NOREPEAT, u32::from(VK_ESCAPE.0)).is_ok();
        if taken || left <= 1 {
            late_escape_ends();
        } else {
            LATE_ESCAPE.set(Some((ours, left - 1)));
        }
    }
    true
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
    pub(crate) surfaces: Vec<Surface>,
    /// What each surface shows, in the order of `surfaces`. Only [`track`] changes it.
    shown: Vec<Shown>,
    /// The annotation layer's bitmap, kept between frames.
    preview: Option<Canvas>,
    pub(crate) controls: Vec<Hwnd>,
    /// What each of them shows: the tile's serial, its place and the opacity.
    showing: Vec<Option<(u64, Rect, u8)>>,
    early: EarlyKeys,
    keys: Option<Keys>,
    wheel_enabled: bool,
    wheel: Option<Wheel>,
    _capture: &'a Capture,
    /// Class, image window, upload, shade window, shade setup, keys, wheel, show and DWM costs in microseconds.
    pub presentation_us: [u32; 9],
}

impl<'a> Overlay<'a> {
    /// Shows each frozen display and its dimming plane together without activation.
    pub fn open(
        capture: &'a Capture,
        displays: &[Rect],
        clock: Clock,
        early: EarlyKeys,
    ) -> Result<Self> {
        Self::open_with_hidden(capture, displays, clock, early, None)
    }

    /// Presents supplied hidden window pairs when their physical bounds still match.
    pub fn open_with_hidden(
        capture: &'a Capture,
        displays: &[Rect],
        clock: Clock,
        early: EarlyKeys,
        hidden: Option<HiddenSurfaces>,
    ) -> Result<Self> {
        // SAFETY: The windows borrow a live capture DC, and none are made visible until the batch.
        unsafe {
            let mut timings = [0; 9];
            let mut mark = clock.now();
            let mut lap = |slot: usize| {
                let now = clock.now();
                timings[slot] += clock.us(mark, now);
                mark = now;
            };
            let mut hidden = match hidden {
                Some(hidden) => hidden.0,
                None => {
                    classes()?;
                    Vec::new()
                }
            };
            lap(0);
            CLOSE_REQUESTED.set(false);
            CURSOR.set(PointerShape::Cross);
            let mut surfaces = Vec::new();
            for &rect in displays {
                let pair = hidden
                    .iter()
                    .position(|surface| surface.rect == rect)
                    .map(|index| hidden.swap_remove(index));
                let (image, shade) = match pair {
                    Some(Surface { image, shade, .. }) => (image, Some(shade)),
                    None => (make(IMAGE, rect, WS_EX_LAYERED)?, None),
                };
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
                let shade = match shade {
                    Some(shade) => shade,
                    None => make(SHADE, rect, WS_EX_LAYERED | WS_EX_TRANSPARENT)?,
                };
                lap(3);
                SetLayeredWindowAttributes(shade.0, COLORREF(0), SHADE_ALPHA, LWA_ALPHA)?;
                lap(4);
                surfaces.push(Surface {
                    rect,
                    image,
                    shade,
                    live_input: None,
                });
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
                shown: vec![Shown::Original; surfaces.len()],
                preview: None,
                surfaces,
                controls: Vec::new(),
                showing: Vec::new(),
                early,
                keys: None,
                wheel_enabled: false,
                wheel: None,
                _capture: capture,
                presentation_us: timings,
            })
        }
    }

    /// Installs temporary hotkeys and wheel routing after the first frame is presented.
    pub fn enable_input(&mut self, real_keys: bool, clock: Clock) -> Result<()> {
        let start = clock.now();
        // SAFETY: Registrations are tied to the owner thread and removed by Keys.
        let keys = real_keys.then(|| unsafe { register(false) });
        self.presentation_us[5] = clock.us(start, clock.now());
        self.keys = keys.filter(|_| real_keys);
        self.wheel_enabled = real_keys;
        if !real_keys {
            self.early.0 = None;
        }
        Ok(())
    }

    /// Starts wheel capture immediately before entering the message loop.
    pub fn install_wheel(&mut self) -> Result<()> {
        self.wheel = self
            .wheel_enabled
            .then(|| Wheel::install(self.surfaces.iter().map(|s| (s.rect, s.image.0)).collect()))
            .transpose()?;
        Ok(())
    }

    /// Takes hotkey registration warnings for the library log.
    pub fn take_key_warnings(&mut self) -> Vec<String> {
        self.early
            .0
            .iter_mut()
            .chain(self.keys.iter_mut())
            .flat_map(|keys| std::mem::take(&mut keys.warnings))
            .collect()
    }

    fn upload(&self, index: usize, bytes: Option<&[u8]>) -> Result<()> {
        let surface = &self.surfaces[index];
        let r = surface.rect;
        let show = |dc: HDC, bounds: Rect| {
            // SAFETY: The DC and live window belong to the owner thread.
            unsafe {
                UpdateLayeredWindow(
                    surface.image.0,
                    None,
                    None,
                    Some(&SIZE { cx: r.w, cy: r.h }),
                    Some(dc),
                    Some(&POINT {
                        x: r.x - bounds.x,
                        y: r.y - bounds.y,
                    }),
                    COLORREF(0),
                    None,
                    ULW_OPAQUE,
                )
            }
        };
        match bytes {
            // SAFETY: The bitmap is validated and borrowed synchronously.
            Some(bgra) => unsafe {
                let tile = Tile {
                    rect: r,
                    bgra,
                    serial: 0,
                };
                with_bitmap(&tile, |dc| show(dc, r))
            },
            // The upload submits the update. Do not wait for a refresh in the hook owner's pump.
            None => show(self._capture.dc, self._capture.rect),
        }
    }

    /// Replaces the picture of each named display without hiding or reordering its window,
    /// and records what each of them shows afterwards. Displays that are not named keep
    /// their picture. On an error every named display shows the key-time picture again, or
    /// is recorded as unknown where that failed as well: see [`Overlay::shown`].
    pub fn present(&mut self, pictures: Vec<(Rect, Raster)>) -> Result<()> {
        let rects: Vec<Rect> = self.surfaces.iter().map(|surface| surface.rect).collect();
        let mut shown = std::mem::take(&mut self.shown);
        let result = track(&mut shown, &rects, pictures, &mut |index, bytes| {
            self.upload(index, bytes)
        });
        self.shown = shown;
        result
    }

    /// What every display shows now. This is the only record of it: a picture that leaves
    /// mdcap is built from these values, never from what a caller believes it uploaded.
    pub fn shown(&self) -> impl Iterator<Item = (Rect, &Shown)> {
        self.surfaces
            .iter()
            .map(|surface| surface.rect)
            .zip(&self.shown)
    }

    /// Puts the key-time picture back on every display whose picture is not known, and
    /// says whether every display is known afterwards.
    pub fn restore_unknown(&mut self) -> bool {
        for index in 0..self.surfaces.len() {
            if !self.shown[index].known() && self.upload(index, None).is_ok() {
                self.shown[index] = Shown::Original;
            }
        }
        self.shown.iter().all(Shown::known)
    }

    /// The colour shown at a desktop position; `None` where the picture is not known.
    pub fn shown_pixel(&self, at: Pt) -> Option<u32> {
        match self.shown().find(|(rect, _)| rect.contains(at)) {
            Some((rect, Shown::Raster(bytes))) => sample(rect, (**bytes).as_ref(), at),
            Some((_, Shown::Unknown)) => None,
            Some((_, Shown::Original)) | None => self.original_pixel(at).map(|v| v & 0xff_ffff),
        }
    }

    /// Cuts a bright rectangle out of the shade on every display it intersects.
    pub fn selection(&self, rect: Option<Rect>) -> Result<()> {
        self.selection_rounded(rect, None)
    }

    /// Cuts a window-shaped hole out of the shade.
    pub fn selection_rounded(
        &self,
        rect: Option<Rect>,
        rounded: Option<mdcap_model::overlay::Rounded>,
    ) -> Result<()> {
        self.selection_pieces(rect.as_slice(), rounded)
    }

    /// Cuts the selected display pieces out of the shade.
    pub fn selection_pieces(
        &self,
        pieces: &[Rect],
        rounded: Option<mdcap_model::overlay::Rounded>,
    ) -> Result<()> {
        for surface in &self.surfaces {
            let local = pieces
                .iter()
                .filter_map(|r| r.intersect(surface.rect))
                .map(|r| r.translate(-surface.rect.x, -surface.rect.y));
            // SAFETY: Regions remain local to this thread, or transfer to the HWND on success.
            unsafe {
                shade_region(surface, local, rounded)?;
            }
        }
        Ok(())
    }

    /// Cuts the inside of a line round some pixels out of the shade. `drawing` also cuts the
    /// line itself, so a stroke shows from its first pixels, before it goes round anything.
    pub fn selection_outline(&self, points: &[Pt], drawing: bool) -> Result<()> {
        for surface in &self.surfaces {
            let local: Vec<_> = points
                .iter()
                .map(|p| POINT {
                    x: p.x - surface.rect.x,
                    y: p.y - surface.rect.y,
                })
                .collect();
            // SAFETY: Regions remain local to this thread, or transfer to the HWND on success.
            unsafe {
                let line = drawing.then(|| line_region(&local)).flatten();
                let inside = (local.len() >= 3)
                    .then(|| CreatePolygonRgn(&local, WINDING))
                    .filter(|region| !region.is_invalid());
                cut_shade(surface, [line, inside].into_iter().flatten())?;
            }
        }
        Ok(())
    }

    /// Reads back, from the shade windows themselves, the rectangles cut out of the shade,
    /// in desktop pixels. A rounded cut comes back as several rectangles.
    #[cfg(feature = "test-hooks")]
    pub fn shade_holes(&self) -> Result<Vec<Rect>> {
        let mut holes = Vec::new();
        for surface in &self.surfaces {
            // SAFETY: Both regions are created and deleted here. The buffer is sized by GDI
            // and aligned for RGNDATA, whose header is followed by `nCount` RECTs.
            unsafe {
                let hole = CreateRectRgn(0, 0, surface.rect.w, surface.rect.h);
                let shade = CreateRectRgn(0, 0, 0, 0);
                let kind = GetWindowRgn(surface.shade.0, shade);
                let combined = CombineRgn(Some(hole), Some(hole), Some(shade), RGN_DIFF);
                let _ = DeleteObject(shade.into());
                let size = GetRegionData(hole, 0, None);
                let mut data = vec![0u32; (size as usize).div_ceil(4)];
                let read = GetRegionData(hole, size, Some(data.as_mut_ptr().cast()));
                let _ = DeleteObject(hole.into());
                if kind == GDI_REGION_TYPE(0) || combined == RGN_ERROR || size == 0 || read != size
                {
                    return Err(Error::from_thread());
                }
                let header = &*data.as_ptr().cast::<RGNDATAHEADER>();
                let rects = std::slice::from_raw_parts(
                    data.as_ptr()
                        .cast::<u8>()
                        .add(header.dwSize as usize)
                        .cast::<RECT>(),
                    header.nCount as usize,
                );
                holes.extend(rects.iter().map(|r| {
                    Rect::new(
                        surface.rect.x + r.left,
                        surface.rect.y + r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                    )
                }));
            }
        }
        Ok(holes)
    }

    /// Exchanges the image and shade planes for invisible pointer targets in live mode.
    pub fn set_live(&mut self, live: bool) -> Result<()> {
        // SAFETY: These windows all belong to the interface thread and use no activation.
        unsafe {
            if live {
                for surface in &mut self.surfaces {
                    if surface.live_input.is_none() {
                        surface.live_input =
                            Some(make(IMAGE, surface.rect, WS_EX_NOREDIRECTIONBITMAP)?);
                    }
                }
            }
            for surface in &self.surfaces {
                let _ = ShowWindow(
                    surface.image.0,
                    if live { SW_HIDE } else { SW_SHOWNOACTIVATE },
                );
                let _ = ShowWindow(
                    surface.shade.0,
                    if live { SW_HIDE } else { SW_SHOWNOACTIVATE },
                );
                if let Some(input) = &surface.live_input {
                    let _ = ShowWindow(input.0, if live { SW_SHOWNOACTIVATE } else { SW_HIDE });
                }
            }
        }
        Ok(())
    }

    /// Reads a pixel from the original bitmap in physical desktop coordinates.
    pub fn original_pixel(&self, at: Pt) -> Option<u32> {
        let r = self._capture.rect;
        r.contains(at).then(|| {
            self._capture.pixels()[(at.y - r.y) as usize * r.w as usize + (at.x - r.x) as usize]
        })
    }

    /// Borrows the key-time raster used by the annotation preview.
    pub fn original_pixels(&self) -> (Rect, &[u32]) {
        (self._capture.rect, self._capture.pixels())
    }

    /// Releases the overlay's process-wide shortcuts while a native edit has focus.
    pub fn with_text_input<T>(&mut self, edit: impl FnOnce() -> T) -> Result<T> {
        let early = self.early.0.take().is_some();
        let keys = self.keys.take().is_some();
        let wheel = self.wheel.take().is_some();
        let result = edit();
        // SAFETY: Hotkeys belong to the same owner thread on both sides of the edit.
        self.early = EarlyKeys::register(early);
        self.keys = keys.then(|| unsafe { register(false) });
        if wheel {
            self.install_wheel()?;
        }
        Ok(result)
    }

    /// Shows small click-through control images in order and hides any old unused ones.
    pub fn controls(&mut self, images: &[Tile<'_>], alpha: u8) -> Result<()> {
        self.controls_with_preview(images, alpha, None)
    }

    /// The same with the annotation layer below the controls.
    ///
    /// The layer's bitmap is created once, the size of the selection, and kept. Each later
    /// call asks only for the rows of `dirty` and hands the system that rectangle: a pen
    /// stroke costs the rows it touched, not a copy of the whole selection.
    pub fn controls_with_preview(
        &mut self,
        images: &[Tile<'_>],
        alpha: u8,
        preview: Option<PreviewLayer<'_>>,
    ) -> Result<()> {
        let layers = usize::from(preview.is_some());
        // SAFETY: Transfers each borrowed image into a DIB used synchronously by USER.
        unsafe {
            for index in self.controls.len()..images.len() + layers {
                let rect = match (&preview, index) {
                    (Some(layer), 0) => layer.rect,
                    _ => images[index - layers].rect,
                };
                self.controls
                    .push(make(TILE, rect, WS_EX_LAYERED | WS_EX_TRANSPARENT)?);
            }
            self.showing.resize(self.controls.len(), None);
            if let Some(layer) = preview {
                self.showing[0] = Some((0, layer.rect, alpha));
                let fresh = self
                    .preview
                    .as_ref()
                    .is_none_or(|canvas| canvas.rect != layer.rect);
                if fresh {
                    self.preview = None;
                    self.preview = Some(Canvas::new(layer.rect)?);
                }
                let canvas = self.preview.as_mut().expect("the layer's bitmap");
                let whole = Rect::new(0, 0, layer.rect.w, layer.rect.h);
                let dirty = if fresh {
                    Some(whole)
                } else {
                    layer.dirty.and_then(|dirty| dirty.intersect(whole))
                };
                if let Some(dirty) = dirty {
                    for y in dirty.y..dirty.bottom() {
                        (layer.rows)(y, dirty.x, canvas.row(y, dirty.x, dirty.w));
                    }
                    present_canvas(self.controls[0].0, canvas, alpha, dirty)?;
                }
            } else {
                self.preview = None;
            }
            let windows = self.controls.iter().zip(&mut self.showing);
            let mut windows = windows.skip(layers);
            for (image, (control, showing)) in images.iter().zip(windows.by_ref()) {
                let wanted = Some((image.serial, image.rect, alpha));
                if image.serial != 0 && *showing == wanted {
                    continue;
                }
                *showing = None;
                present(control.0, image, alpha)?;
                *showing = wanted;
            }
            for (unused, showing) in windows {
                if showing.take().is_some() {
                    let _ = ShowWindow(unused.0, SW_HIDE);
                }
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
                if let Some(input) = &surface.live_input {
                    let _ = ShowWindow(input.0, SW_HIDE);
                }
            }
            for hwnd in &self.controls {
                let _ = ShowWindow(hwnd.0, SW_HIDE);
            }
        }
        // None of them shows anything now, so the next frame presents each one again.
        self.showing.fill(None);
        self.preview = None;
        self.early.0 = None;
        self.keys = None;
        self.wheel = None;
    }
}

impl Overlay<'_> {
    /// Hides the overlay and gives its keys back, so that the desktop under it can be used.
    pub fn suspend(&mut self) -> Suspended {
        let suspended = Suspended {
            early: self.early.0.is_some(),
            keys: self.keys.is_some(),
            wheel: self.wheel.is_some(),
        };
        self.hide();
        suspended
    }

    /// Shows the frozen pictures and their dimming again, without activating anything, and
    /// takes the keys back. The next paint brings the controls.
    pub fn resume(&mut self, suspended: Suspended) -> Result<()> {
        // SAFETY: These windows belong to this thread, and showing them activates nothing.
        // Hotkeys belong to the thread that registers them, which is this one again.
        unsafe {
            for surface in &self.surfaces {
                let _ = ShowWindow(surface.image.0, SW_SHOWNOACTIVATE);
                let _ = ShowWindow(surface.shade.0, SW_SHOWNOACTIVATE);
            }
            self.early = EarlyKeys::register(suspended.early);
            self.keys = suspended.keys.then(|| register(false));
        }
        if suspended.wheel {
            self.install_wheel()?;
        }
        Ok(())
    }
}

/// The tick count Windows stamped on the pointer message [`next_event`] returned last. It
/// says when the input happened, which can be well before the message was read.
pub fn input_tick() -> u32 {
    INPUT_TICK.get()
}

/// The same clock as [`input_tick`], read now.
pub fn tick_now() -> u32 {
    // SAFETY: The call has no arguments and cannot fail.
    unsafe { windows::Win32::System::SystemInformation::GetTickCount() }
}

/// Waits until the compositor has shown what was last asked of it, such as a window going away.
pub fn wait_for_composition() {
    // SAFETY: The call has no arguments. Without composition there is nothing to wait for.
    unsafe {
        let _ = DwmFlush();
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
        if matches!(
            message.message,
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP
        ) {
            INPUT_TICK.set(message.time);
        }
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
            WM_QUIT | WM_DISPLAYCHANGE => Event::Close,
            WM_CLOSE | WAKE => Event::Wake,
            WM_TIMER if message.hwnd.is_invalid() && escape_again(message.wParam.0) => Event::Wake,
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
        let arrow = LoadCursorW(None, IDC_ARROW)?;
        for (name, cursor, brush) in [
            (IMAGE, cross, HBRUSH::default()),
            (
                SHADE,
                HCURSOR::default(),
                HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ),
            (TILE, arrow, HBRUSH::default()),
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
            activated();
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0),
        WM_DISPLAYCHANGE => {
            CLOSE_REQUESTED.set(true);
            // SAFETY: This posts a wake to the current GUI thread without borrowed data.
            unsafe {
                let _ = PostThreadMessageW(GetCurrentThreadId(), WAKE, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => LRESULT(0),
        // Only the windows over the whole display say what the pointer looks like; a thumbnail
        // keeps the arrow of its class.
        WM_SETCURSOR if l.0 as u32 & 0xffff == HTCLIENT && covers(hwnd) => {
            // SAFETY: Sets a shared system cursor on the owning thread.
            unsafe { show_cursor(CURSOR.get()) };
            LRESULT(1)
        }
        // SAFETY: USER supplied these arguments on the owning thread.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

/// Whether a window is of the class that covers a display.
fn covers(hwnd: HWND) -> bool {
    let mut name = [0u16; 64];
    // SAFETY: The buffer's length goes with it.
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    // SAFETY: The class's name is a constant with an end.
    len > 0 && name[..len as usize] == *unsafe { IMAGE.as_wide() }
}

unsafe fn shade_region(
    surface: &Surface,
    holes: impl Iterator<Item = Rect>,
    rounded: Option<mdcap_model::overlay::Rounded>,
) -> Result<()> {
    // SAFETY: The regions are created here and handed over at once.
    unsafe {
        cut_shade(
            surface,
            holes.map(|hole| {
                if let Some(rounded) = rounded {
                    let r = rounded.frame.translate(-surface.rect.x, -surface.rect.y);
                    CreateRoundRectRgn(
                        r.x,
                        r.y,
                        r.right() + 1,
                        r.bottom() + 1,
                        2 * rounded.radius,
                        2 * rounded.radius,
                    )
                } else {
                    CreateRectRgn(hole.x, hole.y, hole.right(), hole.bottom())
                }
            }),
        )
    }
}

/// The region a thin line through the points covers, or none when GDI cannot make one: the
/// line only helps the eye, and the selection does not depend on it.
unsafe fn line_region(points: &[POINT]) -> Option<HRGN> {
    if points.len() < 2 {
        return None;
    }
    // SAFETY: The objects are created and released here, with the DC's own pen put back first.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let pen = CreatePen(PS_SOLID, 3, COLORREF(0));
        let old = SelectObject(dc, pen.into());
        SetPolyFillMode(dc, WINDING);
        let widened = BeginPath(dc).as_bool()
            && Polyline(dc, points).as_bool()
            && EndPath(dc).as_bool()
            && WidenPath(dc).as_bool();
        let region = widened
            .then(|| PathToRegion(dc))
            .filter(|region| !region.is_invalid());
        SelectObject(dc, old);
        let _ = DeleteObject(pen.into());
        let _ = DeleteDC(dc);
        region
    }
}

/// Gives the shade window everything but these regions, and deletes them.
unsafe fn cut_shade(surface: &Surface, holes: impl IntoIterator<Item = HRGN>) -> Result<()> {
    // SAFETY: Regions are checked before use. USER owns the outer region only on success.
    unsafe {
        let outer = CreateRectRgn(0, 0, surface.rect.w, surface.rect.h);
        if outer.is_invalid() {
            return Err(Error::from_thread());
        }
        for inner in holes {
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

unsafe fn with_bitmap(image: &Tile<'_>, paint: impl FnOnce(HDC) -> Result<()>) -> Result<()> {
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
            let result = paint(dc);
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            result
        })();
        let _ = DeleteDC(dc);
        result
    }
}

pub(crate) unsafe fn present(hwnd: HWND, image: &Tile<'_>, alpha: u8) -> Result<()> {
    let r = image.rect;
    // SAFETY: This copies the temporary DIB into the owner thread's live layered window.
    unsafe {
        with_bitmap(image, |dc| {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT { x: r.x, y: r.y }),
                Some(&SIZE { cx: r.w, cy: r.h }),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        })?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    Ok(())
}

/// Shows the kept bitmap in its window, telling the system which part of it changed.
unsafe fn present_canvas(hwnd: HWND, canvas: &Canvas, alpha: u8, dirty: Rect) -> Result<()> {
    let r = canvas.rect;
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let size = SIZE { cx: r.w, cy: r.h };
    let destination = POINT { x: r.x, y: r.y };
    let source = POINT::default();
    let clip = RECT {
        left: dirty.x,
        top: dirty.y,
        right: dirty.right(),
        bottom: dirty.bottom(),
    };
    // SAFETY: The bitmap's DC and the layered window are alive on the owner thread, and the
    // structures outlive the synchronous call.
    unsafe {
        UpdateLayeredWindowIndirect(
            hwnd,
            &UPDATELAYEREDWINDOWINFO {
                cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                pptDst: &destination,
                psize: &size,
                hdcSrc: canvas.dc,
                pptSrc: &source,
                pblend: &blend,
                dwFlags: ULW_ALPHA,
                prcDirty: &clip,
                ..Default::default()
            },
        )
        .ok()?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    Ok(())
}

/// The labels of the keys the recording picker reads as its own (S, P, R, T, V, H): the screenshot
/// overlay swallows these keys and does nothing with them, and the picker matches the same labels.
pub const HINT_SOUND: &str = "Scrolling";
pub const HINT_POINTER: &str = "Pointer layer";
pub const HINT_RATE: &str = "Rectangle annotation";
pub const HINT_COUNTDOWN: &str = "Text annotation";
pub const HINT_CODEC: &str = "Select annotation";
pub const HINT_HDR: &str = "Highlighter";
/// `A`, which picks the arrow on the overlay and the automatic mode of a scrolling capture.
pub const HINT_ARROW: &str = "Window alone and arrow";
/// `O`, which the screenshot overlay reads and the recording picker leaves alone.
pub const HINT_FREEFORM: &str = "Freeform";
/// `Ctrl+P`, which pins the selection in the screenshot overlay.
pub const HINT_PIN: &str = "Pin";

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
    (VK_ESCAPE.0, MOD_SHIFT.0, Key::Discard),
    (VK_TAB.0, 0, Key::Live),
    (VK_L.0, 0, Key::LastRegion),
    (VK_O.0, 0, Key::Unavailable(HINT_FREEFORM)),
    (VK_S.0, 0, Key::Unavailable(HINT_SOUND)),
    (VK_P.0, 0, Key::Unavailable(HINT_POINTER)),
    (VK_A.0, 0, Key::Unavailable(HINT_ARROW)),
    (VK_C.0, 0, Key::Colour),
    (VK_R.0, 0, Key::Unavailable(HINT_RATE)),
    (VK_E.0, 0, Key::Unavailable("Ellipse")),
    (VK_D.0, 0, Key::Unavailable("Pen")),
    (VK_H.0, 0, Key::Unavailable(HINT_HDR)),
    (VK_T.0, 0, Key::Unavailable(HINT_COUNTDOWN)),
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
    (VK_P.0, MOD_CONTROL.0, Key::Unavailable(HINT_PIN)),
    (VK_T.0, MOD_CONTROL.0, Key::Unavailable("Recognise text")),
    (VK_E.0, MOD_CONTROL.0, Key::Edit),
    (VK_A.0, MOD_CONTROL.0, Key::Unavailable("Select text")),
    (VK_Z.0, MOD_CONTROL.0, Key::Unavailable("Undo")),
    (VK_Y.0, MOD_CONTROL.0, Key::Unavailable("Redo")),
    (VK_A.0, MOD_SHIFT.0, Key::Unavailable("Line")),
    (VK_V.0, 0, Key::Unavailable(HINT_CODEC)),
    (
        VK_Z.0,
        MOD_CONTROL.0 | MOD_SHIFT.0,
        Key::Unavailable("Redo"),
    ),
    (
        VK_D.0,
        MOD_CONTROL.0,
        Key::Unavailable("Duplicate annotation"),
    ),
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

fn is_early(key: Key) -> bool {
    matches!(key, Key::Escape | Key::Enter | Key::Swallow)
}

unsafe fn register(early: bool) -> Keys {
    // SAFETY: The caller's guarantee is passed on.
    unsafe { register_where(|key| is_early(key) == early) }
}

unsafe fn register_where(wanted: impl Fn(Key) -> bool) -> Keys {
    let mut result = Keys {
        ids: Vec::new(),
        warnings: Vec::new(),
        escape_later: false,
    };
    for (i, &(vk, mods, key)) in BINDINGS.iter().enumerate() {
        if !wanted(key) {
            continue;
        }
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
                if key == Key::Escape {
                    result.escape_later = true;
                    // SAFETY: The hotkey queue is this thread's.
                    unsafe { escape_later() };
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_canonical_path_is_given_to_the_shell_without_its_prefix() {
        let plain = |text: &str| plain_path(std::path::Path::new(text)).unwrap();
        for (canonical, wanted) in [
            (r"\\?\C:\library\a b.png", r"C:\library\a b.png"),
            (r"\\?\UNC\server\share\a.png", r"\\server\share\a.png"),
            (r"C:\library\a.png", r"C:\library\a.png"),
            (r"\\server\share\a.png", r"\\server\share\a.png"),
        ] {
            assert_eq!(plain(canonical).as_os_str(), wanted);
        }
    }

    #[test]
    fn several_files_are_one_data_object_that_names_each() {
        use windows::Win32::System::{
            Com::{
                COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, DVASPECT_CONTENT,
                FORMATETC, TYMED_HGLOBAL,
            },
            Ole::{CF_HDROP, ReleaseStgMedium},
        };
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
        let dir = std::env::temp_dir().join(format!("mdcap-drag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let paths = ["one.png", "two.png", "three.mp4"].map(|name| dir.join(name));
        for path in &paths {
            std::fs::write(path, b"x").unwrap();
        }
        for count in [1, 3] {
            let some: Vec<&std::path::Path> = paths[..count].iter().map(|p| p.as_path()).collect();
            // SAFETY: the apartment, the object and its medium are this test's own, and the
            // medium is released once, after the last look at it.
            let named = unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
                let named = {
                    let data = match file_data(&some) {
                        Ok(data) => data,
                        // Wine has no data object for shell items; Windows has.
                        Err(error) if error.code() == windows::Win32::Foundation::E_NOTIMPL => {
                            eprintln!("skipped: {error}");
                            return;
                        }
                        Err(error) => panic!("{count} files: {error}"),
                    };
                    let format = FORMATETC {
                        cfFormat: CF_HDROP.0,
                        ptd: std::ptr::null_mut(),
                        dwAspect: DVASPECT_CONTENT.0,
                        lindex: -1,
                        tymed: TYMED_HGLOBAL.0 as u32,
                    };
                    let mut medium = data.GetData(&format).unwrap();
                    let drop = HDROP(medium.u.hGlobal.0);
                    let mut named = Vec::new();
                    for index in 0..DragQueryFileW(drop, u32::MAX, None) {
                        let mut name = [0u16; 512];
                        let len = DragQueryFileW(drop, index, Some(&mut name)) as usize;
                        named.push(String::from_utf16_lossy(&name[..len]));
                    }
                    ReleaseStgMedium(&mut medium);
                    named
                };
                CoUninitialize();
                named
            };
            let wanted: Vec<_> = some
                .iter()
                .map(|p| plain_path(p).unwrap().to_string_lossy().into_owned())
                .collect();
            assert_eq!(named.len(), count);
            for (named, wanted) in named.iter().zip(&wanted) {
                assert!(named.eq_ignore_ascii_case(wanted), "{named} {wanted}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_recording_picker_keys_are_bound_to_the_labels_it_matches() {
        for (vk, label) in [
            (VK_S.0, HINT_SOUND),
            (VK_P.0, HINT_POINTER),
            (VK_R.0, HINT_RATE),
            (VK_T.0, HINT_COUNTDOWN),
            (VK_V.0, HINT_CODEC),
            (VK_H.0, HINT_HDR),
        ] {
            assert!(BINDINGS.contains(&(vk, 0, Key::Unavailable(label))));
        }
    }

    #[test]
    fn early_keys_cover_the_essentials_and_no_others() {
        let keys = BINDINGS
            .iter()
            .filter(|(_, _, key)| is_early(*key))
            .collect::<Vec<_>>();
        assert_eq!(keys.len(), 6);
        assert_eq!(
            keys.iter().filter(|(vk, _, _)| *vk == VK_SPACE.0).count(),
            4
        );
        assert!(!is_early(Key::Copy));
    }

    #[test]
    fn a_scrolling_capture_takes_three_plain_keys() {
        for (vk, key) in [
            (VK_RETURN.0, Key::Enter),
            (VK_ESCAPE.0, Key::Escape),
            (VK_A.0, Key::Unavailable(HINT_ARROW)),
        ] {
            let bound: Vec<_> = BINDINGS.iter().filter(|(.., k)| *k == key).collect();
            assert_eq!(bound, [&(vk, 0, key)]);
        }
    }

    #[test]
    fn one_plain_escape_is_all_a_countdown_holds() {
        let held: Vec<_> = BINDINGS
            .iter()
            .filter(|(_, _, key)| *key == Key::Escape)
            .collect();
        assert_eq!(held.len(), 1);
        assert_eq!((held[0].0, held[0].1), (VK_ESCAPE.0, 0));
        let key = EscapeKey::register();
        assert!(key.0.ids.len() == 1 || key.warning().is_some());
    }

    #[test]
    fn an_escape_that_another_child_still_holds_is_taken_when_it_lets_go() {
        // The other child is a thread here: a hotkey belongs to its thread.
        let (held, holds) = std::sync::mpsc::channel();
        let (let_go, lets_go) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            let key = EscapeKey::register();
            let _ = held.send(key.warning().is_none());
            let _ = lets_go.recv();
        });
        if !holds.recv().unwrap() {
            // Another test or program has the key.
            let _ = let_go.send(());
            other.join().unwrap();
            return;
        }
        let key = EscapeKey::register();
        assert!(key.warning().is_some() && LATE_ESCAPE.get().is_some());
        let_go.send(()).unwrap();
        other.join().unwrap();
        let start = std::time::Instant::now();
        while LATE_ESCAPE.get().is_some() && start.elapsed().as_secs() < 5 {
            next_event(Some(20)).unwrap();
        }
        assert!(LATE_ESCAPE.get().is_none());
        // The late registration goes with the guard.
        drop(key);
        // SAFETY: Nothing has the id on this thread any more.
        assert!(unsafe { UnregisterHotKey(None, escape_id()) }.is_err());
    }

    #[test]
    fn sent_display_change_closes_but_external_close_is_ignored() {
        let _ = Wake::current();
        // SAFETY: Both branches ignore HWND and use only the calling thread's queue.
        unsafe {
            window_proc(HWND::default(), WM_CLOSE, WPARAM(0), LPARAM(0));
            assert!(!close_requested());
            PostThreadMessageW(GetCurrentThreadId(), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
            assert!(matches!(next_event(Some(0)).unwrap(), Event::Wake));
            window_proc(HWND::default(), WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0));
        }
        assert!(close_requested());
        assert!(matches!(next_event(Some(0)).unwrap(), Event::Close));
        assert!(!close_requested());
        assert!(matches!(next_event(Some(0)).unwrap(), Event::Wake));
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
        assert_eq!(key(VK_TAB, 0), Some(Key::Live));
        assert_eq!(key(VK_L, 0), Some(Key::LastRegion));
        assert_eq!(key(VK_C, 0), Some(Key::Colour));
        assert_eq!(key(VK_ESCAPE, MOD_SHIFT.0), Some(Key::Discard));
        for vk in [VK_O, VK_S, VK_P, VK_A, VK_DELETE] {
            assert!(matches!(key(vk, 0), Some(Key::Unavailable(_))));
        }
        assert_eq!(key(VK_E, MOD_CONTROL.0), Some(Key::Edit));
        for vk in [VK_P, VK_T, VK_Z, VK_Y] {
            assert!(matches!(key(vk, MOD_CONTROL.0), Some(Key::Unavailable(_))));
        }
        assert!(matches!(key(VK_F, MOD_SHIFT.0), Some(Key::Unavailable(_))));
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

    fn raster(byte: u8) -> Raster {
        Rc::new(vec![byte; 16])
    }

    fn what(shown: &[Shown]) -> Vec<Option<u8>> {
        shown
            .iter()
            .map(|shown| match shown {
                Shown::Original => Some(0),
                Shown::Raster(bytes) => Some((**bytes).as_ref()[0]),
                Shown::Unknown => None,
            })
            .collect()
    }

    #[test]
    fn a_display_is_recorded_as_exactly_what_its_last_upload_left_on_it() {
        let rects = [Rect::new(0, 0, 2, 2), Rect::new(2, 0, 2, 2)];
        let mut shown = vec![Shown::Original; 2];
        let mut log = Vec::new();
        // A first rebuilt preview arrives for the second display only.
        track(
            &mut shown,
            &rects,
            vec![(rects[1], raster(7))],
            &mut |index, bytes| {
                log.push((index, bytes.map(|bytes| bytes[0])));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(what(&shown), [Some(0), Some(7)]);
        assert_eq!(log, [(1, Some(7))]);
        // A second one fails to upload. The key-time picture goes back, and the record no
        // longer says the first preview is there.
        let failed = track(
            &mut shown,
            &rects,
            vec![(rects[1], raster(9))],
            &mut |_, bytes| match bytes {
                Some(_) => Err(Error::new(E_FAIL, "upload")),
                None => Ok(()),
            },
        );
        assert!(failed.is_err());
        assert_eq!(what(&shown), [Some(0), Some(0)]);
        // The same failure when the key-time picture cannot be put back either: unknown.
        track(
            &mut shown,
            &rects,
            vec![(rects[1], raster(7))],
            &mut |_, _| Ok(()),
        )
        .unwrap();
        let failed = track(
            &mut shown,
            &rects,
            vec![(rects[1], raster(9))],
            &mut |_, _| Err(Error::new(E_FAIL, "upload")),
        );
        assert!(failed.is_err());
        assert_eq!(what(&shown), [Some(0), None]);
        // A later picture that does arrive makes the display known again.
        track(
            &mut shown,
            &rects,
            vec![(rects[1], raster(3))],
            &mut |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(what(&shown), [Some(0), Some(3)]);
    }

    #[test]
    fn one_call_never_leaves_a_mix_of_old_and_new_pictures() {
        let rects = [Rect::new(0, 0, 2, 2), Rect::new(2, 0, 2, 2)];
        let mut shown = vec![Shown::Raster(raster(1)), Shown::Raster(raster(2))];
        // The first display takes its new picture, the second fails: both go back to the
        // key-time picture, and a display the call did not name is left alone.
        let failed = track(
            &mut shown,
            &rects,
            vec![
                (rects[0], raster(5)),
                (rects[1], raster(6)),
                (Rect::new(9, 9, 1, 1), raster(8)),
            ],
            &mut |index, bytes| match (index, bytes) {
                (1, Some(_)) => Err(Error::new(E_FAIL, "upload")),
                _ => Ok(()),
            },
        );
        assert!(failed.is_err());
        assert_eq!(what(&shown), [Some(0), Some(0)]);
        let mut shown = vec![Shown::Raster(raster(1)), Shown::Raster(raster(2))];
        let failed = track(
            &mut shown,
            &rects,
            vec![(rects[0], raster(5))],
            &mut |_, bytes| match bytes {
                Some(_) => Err(Error::new(E_FAIL, "upload")),
                None => Ok(()),
            },
        );
        assert!(failed.is_err());
        assert_eq!(what(&shown), [Some(0), Some(2)]);
    }

    #[test]
    fn a_shown_pixel_is_read_from_the_presented_bytes_in_device_coordinates() {
        let rect = Rect::new(-2, 5, 2, 1);
        assert_eq!(
            sample(rect, &[1, 2, 3, 0, 4, 5, 6, 255], Pt::new(-1, 5)),
            Some(0x060504)
        );
        assert_eq!(sample(rect, &[1, 2, 3, 0], Pt::new(-1, 5)), None);
        assert_eq!(sample(rect, &[0; 8], Pt::new(0, 5)), None);
    }
}
