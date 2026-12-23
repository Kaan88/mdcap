//! A frozen screen DC copy and its device-pixel coordinates. The caller decides what to keep.

use std::{cell::Cell, ffi::c_void, marker::PhantomData, path::Path, rc::Rc, slice};

use mdcap_model::geom::{Pt, Rect};
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::{Dwm::*, Gdi::*};
use windows::Win32::System::{Performance::*, StationsAndDesktops::*, Threading::*};
use windows::Win32::UI::{
    HiDpi::*, Input::KeyboardAndMouse::IsWindowEnabled, WindowsAndMessaging::*,
};
use windows::core::{BOOL, Error, PCWSTR, PWSTR, Result};

/// Reads the same performance counter as the resident. Elapsed time saturates on bad input.
#[derive(Clone, Copy)]
pub struct Clock(u64);

impl Clock {
    /// Opens the performance clock before timing a shot.
    pub fn new() -> Result<Self> {
        let mut hz = 0;
        // SAFETY: The output points to writable stack storage.
        unsafe { QueryPerformanceFrequency(&mut hz)? };
        Ok(Self(hz as u64))
    }

    /// Reads a counter value that can be compared across processes.
    pub fn now(self) -> u64 {
        let mut counter = 0;
        // SAFETY: The output points to writable stack storage. The counter is always available on Windows 11.
        unsafe { QueryPerformanceCounter(&mut counter).expect("Windows performance counter") };
        counter as u64
    }

    /// Gives elapsed whole milliseconds, or zero if the end precedes the start.
    pub fn ms(self, start: u64, end: u64) -> u32 {
        ticks_to_units(self.0, start, end, 1000)
    }

    /// Gives elapsed microseconds for the short steps in the capture profile.
    pub fn us(self, start: u64, end: u64) -> u32 {
        ticks_to_units(self.0, start, end, 1_000_000)
    }

    /// Elapsed recording time in 100 ns units on the QPC clock.
    pub fn hundred_ns(self, start: u64, end: u64) -> u64 {
        (u128::from(end.saturating_sub(start)) * 10_000_000 / u128::from(self.0)) as u64
    }
}

fn ticks_to_units(hz: u64, start: u64, end: u64, units_per_second: u128) -> u32 {
    let ms = u128::from(end.saturating_sub(start)) * units_per_second / u128::from(hz.max(1));
    u32::try_from(ms).unwrap_or(u32::MAX)
}

/// A top-level display in physical desktop coordinates, which may have a negative origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    /// Visible desktop bounds in device pixels.
    pub rect: Rect,
    /// DPI used to scale the overlay's controls.
    pub dpi: u32,
    /// Stable fingerprint of the monitor interface path, or zero when unavailable.
    pub id: u64,
}

impl From<Display> for mdcap_model::overlay::RegionDisplay {
    fn from(display: Display) -> Self {
        Self {
            id: display.id,
            bounds: display.rect,
            dpi: display.dpi,
        }
    }
}

/// Restores the current thread's resource priority when dropped on that same thread.
pub struct BackgroundThread(PhantomData<Rc<()>>);

impl BackgroundThread {
    /// Lowers CPU, I/O and memory scheduling priority for this thread.
    pub fn enter() -> Result<Self> {
        // SAFETY: This changes only the calling Windows thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN)? };
        Ok(Self(PhantomData))
    }
}

impl Drop for BackgroundThread {
    fn drop(&mut self) {
        // SAFETY: This guard is thread-local and a successful entry preceded it.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
    }
}

/// The source program and title kept with a capture. Either field can be empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    /// File stem of the source process when Windows can name it.
    pub app: String,
    /// Caption seen at capture time.
    pub title: String,
}

/// A visible, uncloaked top-level window, in desktop device pixels.
#[derive(Debug, Clone)]
pub struct Window {
    /// Native identity paired with the owning PID to distinguish a recycled handle.
    pub identity: (usize, u32),
    /// Extended frame rectangle, clipped to the capture bounds.
    pub rect: Rect,
    /// DWM corner shape in physical coordinates, when the window uses rounding.
    pub rounded: Option<mdcap_model::overlay::Rounded>,
    /// A sampled point where native layered hit testing passed through this window.
    pub pass_through: Option<Pt>,
}

/// A cursor image kept apart from the screen pixels. Bytes are straight RGBA, top-down.
#[derive(Debug)]
pub struct Cursor {
    /// Image width in device pixels.
    pub width: u32,
    /// Image height in device pixels.
    pub height: u32,
    /// Cursor tip relative to the bitmap's upper-left corner.
    pub hotspot: Pt,
    /// The four channels per pixel, with no extra bytes between rows.
    pub rgba: Vec<u8>,
}

/// Returns the foreground window as a diagnostic number. Zero means Windows has none.
pub fn foreground() -> usize {
    // SAFETY: Reading the foreground HWND transfers no ownership and does not activate a window.
    unsafe { GetForegroundWindow().0 as usize }
}

/// Reads the current pointer location without querying window hit tests.
pub fn pointer_position() -> Option<Pt> {
    let mut pos = POINT::default();
    // SAFETY: The call only writes to the local POINT.
    unsafe { GetCursorPos(&mut pos) }
        .ok()
        .map(|()| Pt::new(pos.x, pos.y))
}

/// Resolves the application and caption from a sampled foreground handle.
pub fn foreground_source(handle: usize) -> Source {
    identify(HWND(handle as *mut c_void))
}

/// The front-to-back record of every visible top-level window from the enumeration that
/// produced [`Metadata::windows`], including the disabled and click-through windows aiming
/// does not offer. Element detection reads occlusion from it and never enumerates again
/// to replace it.
#[derive(Clone, Default)]
pub struct Stacking {
    pub(crate) bounds: Rect,
    pub(crate) windows: Vec<VisualWindow>,
}

impl Stacking {
    /// The monitor a maximised window is cut to in this record. The compositor shows none
    /// of the frame's overhang, so a picture of that window is cut the same way.
    pub fn clip_of(&self, identity: (usize, u32)) -> Option<Rect> {
        self.windows
            .iter()
            .find(|window| window.identity == identity)
            .and_then(|window| window.clip)
    }
}

/// The desktop data sampled separately from the frozen pixels.
pub struct Metadata {
    /// Cursor tip in desktop coordinates.
    pub pointer: Pt,
    /// Cursor image at the key, when its handle remains available.
    pub cursor: Option<Cursor>,
    /// Display geometry and effective DPI.
    pub displays: Vec<Display>,
    /// Visible foreign windows in Z order.
    pub windows: Vec<Window>,
    /// Every visible top-level window from the same enumeration, for occlusion.
    pub stacking: Stacking,
    /// Foreground application at the key.
    pub source: Source,
    /// Cursor rasterisation, monitor/DPI and window-list costs in microseconds.
    pub metadata_us: [u32; 3],
}

/// A snapshot of the native handles and pointer position before the overlay is shown.
pub struct Snapshot {
    /// Foreground HWND sampled after the blit and before any window is shown.
    pub foreground: usize,
    pointer: Pt,
    cursor: usize,
    hit: usize,
}

impl Snapshot {
    /// Captures the underlying hit target and the cursor handle before the overlay can alter them.
    pub fn sample() -> Result<Self> {
        Self::sample_at(None)
    }

    /// As [`Snapshot::sample`], for a pointer whose place was already read: everything that is
    /// said about the capture's pointer is then said about that one place.
    pub fn sample_at(pointer: Option<Pt>) -> Result<Self> {
        check_input_desktop()?;
        // SAFETY: These are read-only queries on the input desktop and copy the handle values.
        unsafe {
            let mut pos = POINT::default();
            match pointer {
                Some(at) => (pos.x, pos.y) = (at.x, at.y),
                None => {
                    GetCursorPos(&mut pos).map_err(|error| screen_error("GetCursorPos", error))?;
                }
            }
            let mut info = CURSORINFO {
                cbSize: size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            let cursor = if GetCursorInfo(&mut info).is_ok() && info.flags == CURSOR_SHOWING {
                info.hCursor.0 as usize
            } else {
                0
            };
            Ok(Self {
                foreground: GetForegroundWindow().0 as usize,
                pointer: Pt::new(pos.x, pos.y),
                cursor,
                hit: GetAncestor(WindowFromPoint(pos), GA_ROOT).0 as usize,
            })
        }
    }

    /// Returns the sampled pointer, even if the later metadata read fails.
    pub fn pointer(&self) -> Pt {
        self.pointer
    }

    /// Resolves the sampled handles and enumerates foreign windows on a worker.
    pub fn read(self, clock: Clock, bounds: Rect) -> Result<Metadata> {
        // SAFETY: DPI context is local to the capture worker. Native handles are borrowed snapshots.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let start = clock.now();
        let cursor = cursor(HICON(self.cursor as *mut c_void));
        let pointer_done = clock.now();
        let displays = enumerate(Some(display))?;
        let display_done = clock.now();
        let mut visual = Vec::new();
        let windows = window_snapshot(
            bounds,
            self.pointer,
            HWND(self.hit as *mut c_void),
            Some(&mut visual),
        );
        let source = identify(HWND(self.foreground as *mut c_void));
        Ok(Metadata {
            pointer: self.pointer,
            cursor,
            displays,
            windows,
            stacking: Stacking {
                bounds,
                windows: visual,
            },
            source,
            metadata_us: [
                clock.us(start, pointer_done),
                clock.us(pointer_done, display_done),
                clock.us(display_done, clock.now()),
            ],
        })
    }
}

/// Gets monitor rectangles for first-frame placement. Effective DPI is queried later.
pub fn display_bounds() -> Result<Vec<Rect>> {
    // SAFETY: The thread uses physical coordinates for all capture operations.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    enumerate(Some(bounds_only))
}

/// Gets physical monitor bounds and the same stable IDs used by the picker.
pub fn displays() -> Result<Vec<Display>> {
    with_physical_display_coordinates(|| enumerate(Some(display)))
}

fn with_physical_display_coordinates<T>(operation: impl FnOnce() -> T) -> T {
    struct Restore(DPI_AWARENESS_CONTEXT);
    impl Drop for Restore {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                // SAFETY: This is the previous context on this same thread.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }
    // SAFETY: Only the calling capture thread's coordinate space changes.
    let _restore = Restore(unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    });
    operation()
}

/// The initial refresh rate, SDR white, and device identity of a physical display.
pub fn recording_display_mode(
    bounds: Rect,
) -> Result<(u32, Option<f64>, Option<crate::RecordingDisplay>)> {
    with_physical_display_coordinates(|| physical_display_mode(bounds))
}

fn physical_display_mode(
    bounds: Rect,
) -> Result<(u32, Option<f64>, Option<crate::RecordingDisplay>)> {
    let rect = RECT {
        left: bounds.x,
        top: bounds.y,
        right: bounds.right(),
        bottom: bounds.bottom(),
    };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: The output structures are initialized and szDevice is NUL-terminated.
    unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
        GetMonitorInfoW(monitor, &mut info.monitorInfo).ok()?;
        EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
        .ok()?;
    }
    // SAFETY: ENUM_CURRENT_SETTINGS with a display device fills the display-mode member.
    let orientation = unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation };
    let display = monitor_device(info.szDevice)
        .map(|device| crate::RecordingDisplay::new(device.DeviceID, bounds, orientation));
    let white = match display.as_ref().map(crate::RecordingDisplay::sample) {
        Some(crate::RecordingDisplaySample::Present { white }) => white,
        _ => None,
    };
    Ok((mode.dmDisplayFrequency, white, display))
}

fn enumerate<T>(callback: MONITORENUMPROC) -> Result<Vec<T>> {
    let mut values = Vec::<T>::new();
    // SAFETY: Each private callback receives the matching accumulator for the synchronous call.
    unsafe {
        EnumDisplayMonitors(None, None, callback, LPARAM((&raw mut values) as isize)).ok()?;
    }
    Ok(values)
}

unsafe extern "system" fn bounds_only(
    _: HMONITOR,
    _: HDC,
    rect: *mut RECT,
    target: LPARAM,
) -> BOOL {
    // SAFETY: USER supplies the live RECT and enumerate supplied the matching vector.
    unsafe {
        (&mut *(target.0 as *mut Vec<Rect>)).push(physical(*rect));
    }
    BOOL(1)
}

/// One DIB, owned and released by the capture thread.
pub struct Capture {
    /// Virtual desktop bounds in physical pixels.
    pub rect: Rect,
    /// Counter just after BitBlt returned.
    pub held: u64,
    /// Counter immediately before BitBlt.
    pub blit_started: u64,
    flush_us: Cell<Option<u32>>,
    flush_ok: Cell<bool>,
    pub(crate) dc: HDC,
    bitmap: std::sync::Arc<Bitmap>,
    old: HGDIOBJ,
}

struct Bitmap {
    rect: Rect,
    handle: HBITMAP,
    data: *const u32,
    len: usize,
}
// SAFETY: The only writer is Capture::blit before sharing. Once shared, both CPU
// and GDI use the mapping as read-only. Capture restores its DC before releasing
// its reference, so the bitmap is never selected when its last reference is dropped.
unsafe impl Send for Bitmap {}
unsafe impl Sync for Bitmap {}
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: All references, including the DC owner, have released the bitmap.
        unsafe {
            let _ = DeleteObject(self.handle.into());
        }
    }
}

/// Read-only reference to the frozen bitmap. Can outlive the overlay and its DC.
#[derive(Clone)]
pub struct FrozenPixels(std::sync::Arc<Bitmap>, bool);

impl FrozenPixels {
    /// Physical screen bounds of the immutable bitmap.
    pub fn bounds(&self) -> Rect {
        self.0.rect
    }

    pub(crate) fn comparable(&self) -> bool {
        self.1
    }

    pub(crate) fn downgrade(&self) -> WeakFrozenPixels {
        WeakFrozenPixels(std::sync::Arc::downgrade(&self.0), self.1)
    }
}

pub(crate) struct WeakFrozenPixels(std::sync::Weak<Bitmap>, bool);

impl WeakFrozenPixels {
    pub(crate) fn upgrade(&self) -> Option<FrozenPixels> {
        Some(FrozenPixels(self.0.upgrade()?, self.1))
    }
}

impl AsRef<[u32]> for FrozenPixels {
    fn as_ref(&self) -> &[u32] {
        // SAFETY: The capture flushed the only bitmap write before sharing it.
        unsafe { slice::from_raw_parts(self.0.data, self.0.len) }
    }
}

impl Capture {
    /// Copies the virtual desktop. Call on a fresh capture thread before creating a window.
    pub fn take(clock: Clock) -> Result<Self> {
        // SAFETY: This DPI context applies only to the capture thread.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        Self::take_rect(clock, screen_bounds())
    }

    pub(crate) fn take_rect(clock: Clock, rect: Rect) -> Result<Self> {
        // SAFETY: All handles are checked, DIB storage is sized to the physical desktop, and
        // the screen DC and partially built bitmap are released on every failure path.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let len = pixel_len(rect).ok_or_else(|| {
                Error::new(
                    windows::Win32::Foundation::E_INVALIDARG,
                    "Empty or oversized desktop",
                )
            })?;
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(screen_error("GetDC", Error::from_thread()));
            }
            let capture = Self::blit(clock, rect, len, screen);
            ReleaseDC(None, screen);
            capture
        }
    }

    unsafe fn blit(clock: Clock, rect: Rect, len: usize, screen: HDC) -> Result<Self> {
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(Error::from_thread());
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
        let mut data: *mut c_void = std::ptr::null_mut();
        // SAFETY: These GDI calls use the caller's live screen DC and the validated DIB layout above.
        unsafe {
            let bitmap = match CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut data, None, 0) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    let _ = DeleteDC(dc);
                    return Err(error);
                }
            };
            let old = SelectObject(dc, bitmap.into());
            if old.is_invalid() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return Err(Error::from_thread());
            }
            let mut capture = Self {
                rect,
                held: 0,
                blit_started: 0,
                flush_us: Cell::new(None),
                flush_ok: Cell::new(false),
                dc,
                bitmap: std::sync::Arc::new(Bitmap {
                    rect,
                    handle: bitmap,
                    data: data.cast(),
                    len,
                }),
                old,
            };
            capture.blit_started = clock.now();
            BitBlt(
                dc,
                0,
                0,
                rect.w,
                rect.h,
                Some(screen),
                rect.x,
                rect.y,
                SRCCOPY | CAPTUREBLT,
            )
            .map_err(|error| screen_error("BitBlt", error))?;
            capture.held = clock.now();
            Ok(capture)
        }
    }

    /// Flushes GDI before the DIB may be read from the CPU.
    pub fn flush(&self, clock: Clock) -> Result<u32> {
        if let Some(us) = self.flush_us.get() {
            return Ok(us);
        }
        let start = clock.now();
        // SAFETY: The capture remains on the thread that wrote these pixels.
        let result = unsafe { GdiFlush().ok() };
        let elapsed = clock.us(start, clock.now());
        // Even when an operation failed, GdiFlush has completed the current batch.
        self.flush_us.set(Some(elapsed));
        self.flush_ok.set(result.is_ok());
        result
            .map(|()| elapsed)
            .map_err(|error| screen_error("GdiFlush", error))
    }

    /// Shares immutable pixels after the capture thread has flushed its GDI batch.
    pub fn share(&self) -> FrozenPixels {
        assert!(
            self.flush_us.get().is_some(),
            "Flush GDI before sharing the DIB"
        );
        FrozenPixels(self.bitmap.clone(), self.flush_ok.get())
    }

    /// Borrows the frozen top-down pixels as XRGB DWORDs. The upper byte is unspecified.
    pub fn pixels(&self) -> &[u32] {
        assert!(
            self.flush_us.get().is_some(),
            "Flush GDI before reading the DIB"
        );
        // SAFETY: The DIB holds `len` words for this borrow. GdiFlush finished the only write,
        // and the UI uses the bitmap solely as a source until this object is dropped.
        unsafe { slice::from_raw_parts(self.bitmap.data, self.bitmap.len) }
    }
}

pub(crate) fn screen_bounds() -> Rect {
    // SAFETY: These are read-only queries for the physical desktop on a DPI-aware thread.
    unsafe {
        Rect::new(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn screen_error(operation: &str, error: Error) -> Error {
    Error::new(
        error.code(),
        format!(
            "{operation} failed. The interactive desktop may be locked or unavailable ({error})"
        ),
    )
}

pub(crate) fn check_input_desktop() -> Result<()> {
    fn desktop_name(desktop: HDESK) -> Result<Vec<u16>> {
        let mut name = vec![0u16; 256];
        // SAFETY: A live desktop handle and writable buffer are used synchronously.
        unsafe {
            GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_NAME,
                Some(name.as_mut_ptr().cast()),
                (name.len() * size_of::<u16>()) as u32,
                None,
            )?;
        }
        Ok(name)
    }
    // SAFETY: This only queries names. The input handle is owned and the thread handle is borrowed.
    unsafe {
        let input = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
            .map_err(|error| screen_error("OpenInputDesktop", error))?;
        let result = desktop_name(input);
        let _ = CloseDesktop(input);
        let current = GetThreadDesktop(GetCurrentThreadId())?;
        let mut receiving = BOOL(0);
        GetUserObjectInformationW(
            HANDLE(current.0),
            UOI_IO,
            Some((&raw mut receiving).cast()),
            size_of::<BOOL>() as u32,
            None,
        )
        .map_err(|error| screen_error("GetUserObjectInformationW", error))?;
        if !receiving.as_bool() || result? != desktop_name(current)? {
            return Err(Error::new(
                E_ACCESSDENIED,
                "The session is locked or the input desktop has changed",
            ));
        }
    }
    Ok(())
}

/// The largest cursor side there is a picture of.
const CURSOR_SIDE: i32 = 512;

fn cursor(cursor: HICON) -> Option<Cursor> {
    if cursor.is_invalid() {
        return None;
    }
    // SAFETY: GetIconInfo validates the borrowed handle and copies owned bitmap handles.
    unsafe {
        let mut icon = ICONINFO::default();
        GetIconInfo(cursor, &mut icon).ok()?;
        let result = (|| {
            let has_colour = !icon.hbmColor.is_invalid();
            let bitmap = if has_colour {
                icon.hbmColor
            } else {
                icon.hbmMask
            };
            let mut description = BITMAP::default();
            if GetObjectW(
                bitmap.into(),
                size_of::<BITMAP>() as i32,
                Some((&raw mut description).cast()),
            ) == 0
            {
                return None;
            }
            let w = description.bmWidth;
            let h = if has_colour {
                description.bmHeight
            } else {
                description.bmHeight / 2
            };
            if !(1..=CURSOR_SIDE).contains(&w) || !(1..=CURSOR_SIDE).contains(&h) {
                return None;
            }
            let black = draw_cursor(HCURSOR(cursor.0), w, h, 0)?;
            let white = draw_cursor(HCURSOR(cursor.0), w, h, 255)?;
            let hotspot = Pt::new(icon.xHotspot as i32, icon.yHotspot as i32);
            Some(cursor_picture(
                &black,
                &white,
                [w as usize, h as usize],
                hotspot,
            ))
        })();
        if !icon.hbmColor.is_invalid() {
            let _ = DeleteObject(icon.hbmColor.into());
        }
        if !icon.hbmMask.is_invalid() {
            let _ = DeleteObject(icon.hbmMask.into());
        }
        result
    }
}

unsafe fn draw_cursor(cursor: HCURSOR, w: i32, h: i32, background: u8) -> Option<Vec<u8>> {
    // SAFETY: The cursor handle is borrowed for the synchronous DrawIconEx. The DIB is selected
    // only in this private DC, whose old bitmap is restored before deleting the DIB.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let result = (|| {
            let bitmap =
                CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
            let old = SelectObject(dc, bitmap.into());
            if old.is_invalid() {
                let _ = DeleteObject(bitmap.into());
                return None;
            }
            let bytes = slice::from_raw_parts_mut(pixels.cast::<u8>(), w as usize * h as usize * 4);
            bytes.fill(background);
            let result = DrawIconEx(dc, 0, 0, HICON(cursor.0), w, h, 0, None, DI_NORMAL);
            let _ = GdiFlush();
            let data = result.is_ok().then(|| bytes.to_vec());
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            data
        })();
        let _ = DeleteDC(dc);
        result
    }
}

/// The cursor's picture from how it looks drawn over black and over white.
///
/// Some cursors invert the screen under them, the ordinary text caret among them. A picture
/// with transparency cannot do that, and either colour alone is lost on a screen of that
/// colour. So their inverting pixels become black with a white edge of one pixel, which shows
/// on both. The edge needs room, so the picture grows by a pixel on every side for it.
fn cursor_picture(black: &[u8], white: &[u8], [w, h]: [usize; 2], hotspot: Pt) -> Cursor {
    let pairs = || {
        let (black, white) = (black.as_chunks::<4>().0, white.as_chunks::<4>().0);
        black.iter().zip(white)
    };
    let inverts: Vec<bool> = pairs().map(|(b, w)| inverting(b, w)).collect();
    let room = inverts.contains(&true) && w.max(h) + 2 <= CURSOR_SIDE as usize;
    let margin = usize::from(room);
    let (width, height) = (w + 2 * margin, h + 2 * margin);
    let mut pixels = vec![[0; 4]; width * height];
    let at = |i: usize| (i / w + margin) * width + i % w + margin;
    for (i, (b, w)) in pairs().enumerate() {
        pixels[at(i)] = if inverts[i] {
            [0, 0, 0, 255]
        } else {
            cursor_pixel(b, w)
        };
    }
    for i in (0..inverts.len()).filter(|&i| inverts[i]) {
        let (x, y) = (at(i) % width, at(i) / width);
        for y in y.saturating_sub(1)..(y + 2).min(height) {
            for x in x.saturating_sub(1)..(x + 2).min(width) {
                let pixel = &mut pixels[y * width + x];
                if pixel[3] == 0 {
                    *pixel = [255; 4];
                }
            }
        }
    }
    Cursor {
        width: width as u32,
        height: height as u32,
        hotspot: Pt::new(hotspot.x + margin as i32, hotspot.y + margin as i32),
        rgba: pixels.into_flattened(),
    }
}

/// Whether a cursor pixel inverts what is under it. Covering, letting through and blending all
/// leave it at least as light over white as over black; only inverting makes it darker.
fn inverting(black: &[u8], white: &[u8]) -> bool {
    black[..3].iter().zip(&white[..3]).any(|(b, w)| b > w)
}

fn cursor_pixel(black: &[u8], white: &[u8]) -> [u8; 4] {
    let uncovered = white[..3]
        .iter()
        .zip(&black[..3])
        .map(|(&w, &b)| w.saturating_sub(b))
        .max()
        .unwrap_or(255);
    let alpha = 255 - uncovered;
    if alpha == 0 {
        return [0; 4];
    }
    let straight = |value: u8| {
        ((u32::from(value) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
    };
    [
        straight(black[2]),
        straight(black[1]),
        straight(black[0]),
        alpha,
    ]
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: The DIB and DC are owned by the capture; restore the previous selection first.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteDC(self.dc);
        }
    }
}

fn pixel_len(rect: Rect) -> Option<usize> {
    let len = usize::try_from(rect.w)
        .ok()?
        .checked_mul(usize::try_from(rect.h).ok()?)?;
    (len > 0 && len <= isize::MAX as usize / 4).then_some(len)
}

pub(crate) fn physical(rect: RECT) -> Rect {
    Rect::new(
        rect.left,
        rect.top,
        rect.right.saturating_sub(rect.left),
        rect.bottom.saturating_sub(rect.top),
    )
}

unsafe extern "system" fn display(
    monitor: HMONITOR,
    _: HDC,
    rect: *mut RECT,
    target: LPARAM,
) -> BOOL {
    let (mut dpi, mut y) = (96, 96);
    // SAFETY: EnumDisplayMonitors calls synchronously, with a live RECT and the supplied vector.
    unsafe {
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y);
        (&mut *(target.0 as *mut Vec<Display>)).push(Display {
            rect: physical(*rect),
            dpi,
            id: recording_monitor_id(monitor),
        });
    }
    BOOL(1)
}

/// Returns the picker fingerprint for this monitor, or zero if it cannot be identified.
pub fn recording_monitor_id(monitor: HMONITOR) -> u64 {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: The output structure remains valid throughout the call.
    if !unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
        return 0;
    }
    let Some(device) = monitor_device(info.szDevice) else {
        return 0;
    };
    device
        .DeviceID
        .into_iter()
        .take_while(|&c| c != 0)
        .fold(0xcbf29ce484222325, |hash, c| {
            (hash ^ u64::from(c)).wrapping_mul(0x100000001b3)
        })
}

fn monitor_device(name: [u16; 32]) -> Option<DISPLAY_DEVICEW> {
    let mut device = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    // SAFETY: The GDI device name is NUL-terminated and the output buffer remains valid.
    let found = unsafe {
        EnumDisplayDevicesW(
            PCWSTR(name.as_ptr()),
            0,
            &mut device,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
        .as_bool()
    };
    (found && device.DeviceID[0] != 0).then_some(device)
}

fn mdcap_class(class: &[u16]) -> bool {
    // Capture windows use a common prefix. The resident predates that naming convention.
    class
        .get(..6)
        .is_some_and(|prefix| prefix.iter().copied().eq("mdcap ".encode_utf16()))
        || class.iter().copied().eq("mdcap-resident".encode_utf16())
}

fn corner_radius(preference: Option<u32>) -> i32 {
    match preference {
        Some(0 | 2) => 8,
        Some(3) => 4,
        _ => 0,
    }
}

#[derive(Clone, Copy)]
struct WindowDescription {
    rect: Rect,
    visible: bool,
    minimized: bool,
    cloaked: bool,
    owned: bool,
    click_through: bool,
    fully_transparent: bool,
}

fn layered_click_through(ex: WINDOW_EX_STYLE) -> bool {
    ex.contains(WS_EX_LAYERED | WS_EX_TRANSPARENT)
}

fn hittable(description: WindowDescription, bounds: Rect) -> Option<Rect> {
    let WindowDescription {
        rect,
        visible,
        minimized,
        cloaked,
        owned,
        click_through,
        fully_transparent,
    } = description;
    if !visible || minimized || cloaked || owned || click_through || fully_transparent {
        return None;
    }
    rect.intersect(bounds)
}

#[derive(Clone, Copy)]
pub(crate) struct VisualWindow {
    pub identity: (usize, u32),
    /// Conservative occlusion, including windows with no reliable DWM frame.
    pub rect: Rect,
    /// Unclipped DWM bounds with a confirmed uncloaked state.
    pub frame: Option<Rect>,
    /// Every queryable fact said the window is an opaque rectangle. See [`surface_plain`].
    pub plain: bool,
    /// The monitor of a maximised window. Its frame overhangs the monitor, and the
    /// compositor shows none of the overhang, on that monitor or the next.
    pub clip: Option<Rect>,
    /// Whether a whole window behind it counts as hidden where it is. Not for a
    /// click-through window, which may draw nothing there, nor for one whose rectangle
    /// could not be read and is taken to cover the whole desktop. Controls behind either
    /// are still withheld.
    pub covers_picks: bool,
}

pub(crate) fn extended_frame(hwnd: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    // SAFETY: The handle is borrowed and DWM receives writable RECT-sized storage.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    let rect = physical(rect);
    (!rect.is_empty()).then_some(rect)
}

pub(crate) fn window_cloaked(hwnd: HWND) -> Option<bool> {
    let mut cloak = 0u32;
    // SAFETY: The handle is borrowed and DWM receives writable DWORD storage.
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloak).cast(), 4) }.ok()?;
    Some(cloak != 0)
}

/// Whether Windows describes the window as one opaque rectangle: not layered (alpha, colour
/// key or per-pixel alpha), not click-through, composed from a redirection surface, with no
/// window region and no system backdrop material, and per-monitor DPI aware, so that the
/// compositor does not scale it and UI Automation reports its controls in the pixels it is
/// drawn in. A failed query counts as not plain, except the backdrop one, which older
/// builds do not answer.
///
/// Glass made with `DwmExtendFrameIntoClientArea` or blur-behind has no query and is not
/// detected here.
pub(crate) fn surface_plain(hwnd: HWND) -> bool {
    // SAFETY: The handle is borrowed. The region is created, queried and deleted here.
    unsafe {
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        if ex.0 & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP).0 != 0 {
            return false;
        }
        let dpi = GetWindowDpiAwarenessContext(hwnd);
        if !AreDpiAwarenessContextsEqual(dpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE).as_bool()
            && !AreDpiAwarenessContextsEqual(dpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .as_bool()
        {
            return false;
        }
        let region = CreateRectRgn(0, 0, 0, 0);
        if region.is_invalid() {
            return false;
        }
        let shaped = GetWindowRgn(hwnd, region) != GDI_REGION_TYPE(0);
        let _ = DeleteObject(region.into());
        if shaped {
            return false;
        }
        let mut backdrop = 0u32;
        // DWMSBT_AUTO is zero and DWMSBT_NONE is one. Mica, acrylic and tabbed are above.
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw mut backdrop).cast(),
            4,
        )
        .is_err()
            || backdrop <= 1
    }
}

fn maximised_on(hwnd: HWND) -> Option<Rect> {
    // SAFETY: The handle is borrowed and USER receives writable, sized MONITORINFO storage.
    unsafe {
        if !IsZoomed(hwnd).as_bool() {
            return None;
        }
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
        // Without its monitor nothing of the window can be said to show.
        .then(|| physical(monitor.rcMonitor))
        .or(Some(Rect::default()))
    }
}

/// Whether the window is left out of screen copies, as every overlay window is.
fn capture_excluded(hwnd: HWND) -> bool {
    let mut affinity = 0;
    // SAFETY: The handle is borrowed and USER receives writable DWORD storage.
    unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok()
        && affinity == WDA_EXCLUDEFROMCAPTURE.0
}

/// The one alpha a layered window has for its whole surface, if it has one.
fn uniform_alpha(hwnd: HWND) -> Option<u8> {
    let mut alpha = 255;
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
    // SAFETY: The handle is borrowed and both outputs are writable stack storage.
    unsafe {
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        (ex.contains(WS_EX_LAYERED)
            && GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok()
            && flags.contains(LWA_ALPHA))
        .then_some(alpha)
    }
}

/// The rectangle a window is taken to cover in the stacking record.
fn stack_rect(extended: Option<Rect>, outer: Option<Rect>, bounds: Rect) -> Option<Rect> {
    extended.or(outer).unwrap_or(bounds).intersect(bounds)
}

fn outer_rect(hwnd: HWND) -> Option<Rect> {
    let mut outer = RECT::default();
    // SAFETY: The handle is borrowed and USER receives writable RECT storage.
    unsafe { GetWindowRect(hwnd, &mut outer) }
        .ok()
        .map(|()| physical(outer))
}

/// Looks at the windows now in front of `target` and reports whether each one that
/// touches `frame` is in `known` with the rectangle it had at the freeze. This can only
/// withdraw a target: nothing it sees is stored. Returns `None` when `keep_going` ends it.
pub(crate) fn stack_unchanged(
    target: HWND,
    frame: Rect,
    bounds: Rect,
    known: &[((usize, u32), Rect)],
    keep_going: impl Fn() -> bool,
) -> Option<bool> {
    // SAFETY: Z order is read from borrowed HWNDs without sending messages to them.
    unsafe {
        let own = GetCurrentProcessId();
        let mut next = GetTopWindow(None);
        for _ in 0..4096 {
            if !keep_going() {
                return None;
            }
            let Ok(hwnd) = next else { break };
            if hwnd == target {
                return Some(true);
            }
            next = GetWindow(hwnd, GW_HWNDNEXT);
            // The same windows the stacking record leaves out as showing nothing.
            if !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || window_cloaked(hwnd) == Some(true)
                || uniform_alpha(hwnd) == Some(0)
            {
                continue;
            }
            let extended = extended_frame(hwnd);
            let outer = if extended.is_none() {
                outer_rect(hwnd)
            } else {
                None
            };
            let Some(rect) = stack_rect(extended, outer, bounds) else {
                continue;
            };
            if rect.intersect(frame).is_none() {
                continue;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let identity = (hwnd.0 as usize, pid);
            match known.iter().find(|(known, _)| *known == identity) {
                Some((_, known)) if *known == rect => {}
                Some(_) => return Some(false),
                // The overlay itself is in front of everything, and neither it nor a pin is
                // in the record. They are known by being left out of capture, not by being
                // ours: any other window of ours is in the picture like anyone else's.
                None => {
                    let mut class = [0u16; 64];
                    let count = GetClassNameW(hwnd, &mut class).max(0) as usize;
                    let ours = pid == own || mdcap_class(&class[..count]);
                    if !(ours && capture_excluded(hwnd)) {
                        return Some(false);
                    }
                }
            }
        }
    }
    // The target is no longer in the Z order.
    Some(false)
}

/// What a top-level window puts on screen at one point, as far as Windows will say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paint {
    /// Not layered, or layered with one alpha above zero for the whole window.
    Opaque,
    /// Nothing to see or an overlay to look through: alpha zero, or a layered window that
    /// passes input through (`WS_EX_TRANSPARENT`), which is how overlays are built.
    Clear,
    /// Per-pixel alpha or a colour key: this pixel may be a hole. Windows does not expose
    /// another process's alpha, only its own hit test.
    Unknown,
    /// Nothing Windows offers says whether the window shows here: a topmost window
    /// composed without a redirection surface (DirectComposition overlays are built this
    /// way and are hit-opaque where they are see-through), or a packaged app's frame whose
    /// content process cannot be found.
    Undecidable,
}

/// One top-level window in the centre-point walk, front to back.
#[derive(Clone, Copy, Debug)]
struct Surface {
    /// The top-level window.
    window: usize,
    /// The window and process that make its sound (a packaged app's core window lives in
    /// another process than its frame).
    owner: (usize, u32),
    /// Shown, not minimized and not cloaked. Whether it accepts input plays no part: a
    /// window disabled by its own modal dialog is as visible as before.
    shown: bool,
    /// One of mdcap's windows (the recording frame and bar).
    own: bool,
    /// The desktop, the taskbar or any other window of the shell process. Most programs
    /// are started by the shell, so its process tree is no single application.
    shell: bool,
    /// Its frame contains the point and, if it has a window region, so does the region.
    covers: bool,
    paint: Paint,
}

/// Why a region has no application. Each ends as a silent track with this reason.
pub const REGION_CENTRE_EMPTY: &str = "nothing is under the centre of the region";
pub const REGION_CENTRE_SHELL: &str =
    "the centre of the region is on the desktop, the taskbar or an Explorer window";
pub const REGION_CENTRE_UNDECIDED: &str =
    "the window under the centre of the region may be transparent there";

/// The owner of the frontmost window that shows at a point. `native_hit` is the top-level
/// window Windows' own hit test finds there, asked only for a window whose transparency
/// at the point is unknown. Ambiguity ends the walk with no owner: the window behind an
/// undecided one is never chosen.
fn centre_owner(
    surfaces: &[Surface],
    native_hit: impl FnOnce() -> Option<usize>,
) -> std::result::Result<(usize, u32), &'static str> {
    let surface = surfaces
        .iter()
        .find(|surface| {
            surface.shown && !surface.own && surface.covers && surface.paint != Paint::Clear
        })
        .ok_or(REGION_CENTRE_EMPTY)?;
    if surface.shell {
        return Err(REGION_CENTRE_SHELL);
    }
    match surface.paint {
        Paint::Opaque => Ok(surface.owner),
        Paint::Unknown if native_hit() == Some(surface.window) => Ok(surface.owner),
        _ => Err(REGION_CENTRE_UNDECIDED),
    }
}

fn window_paint(
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    attributes: Option<(u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS)>,
    in_client: bool,
) -> Paint {
    if ex.contains(WS_EX_LAYERED | WS_EX_TRANSPARENT) {
        return Paint::Clear;
    }
    if ex.contains(WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST) {
        // Overlays are built this way, and so are always-on-top application windows
        // (a browser's picture-in-picture, a pinned mini-player). An ordinary window
        // has a caption, can be activated, is not a tool window and fills its client
        // area; anything else here stays undecided.
        let ordinary = style.contains(WS_CAPTION)
            && (ex & (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED)).0 == 0
            && in_client;
        return if ordinary {
            Paint::Opaque
        } else {
            Paint::Undecidable
        };
    }
    if !ex.contains(WS_EX_LAYERED) {
        return Paint::Opaque;
    }
    match attributes {
        // Drawn with UpdateLayeredWindow: alpha per pixel.
        None => Paint::Unknown,
        Some((_, flags)) if flags.contains(LWA_COLORKEY) => Paint::Unknown,
        Some((0, flags)) if flags.contains(LWA_ALPHA) => Paint::Clear,
        Some(_) => Paint::Opaque,
    }
}

/// A window of the shell: by its process (the taskbars, the desktop and, usually, the
/// Explorer windows) or by a class only the shell uses.
fn shell_window(pid: u32, shell_pid: u32, class: &[u16]) -> bool {
    let is = |name: &str| class.iter().copied().eq(name.encode_utf16());
    (shell_pid != 0 && pid == shell_pid)
        || is("Shell_TrayWnd")
        || is("Shell_SecondaryTrayWnd")
        || is("Progman")
        || is("WorkerW")
}

/// The window and process whose sound an "application" region recording takes: the owner
/// of the frontmost window showing at the region's centre, or the reason there is none
/// (the shell, or a window that cannot be decided). The rule looks at one point, so its
/// cost does not grow with the number or arrangement of windows. Call it off any thread
/// that must not wait.
pub fn recording_region_owner(bounds: Rect) -> std::result::Result<(usize, u32), &'static str> {
    let centre = Pt::new(bounds.x + bounds.w / 2, bounds.y + bounds.h / 2);
    // Window geometry is compared in physical pixels; the caller's context is restored.
    with_physical_display_coordinates(|| centre_owner(&surfaces_at(centre), || native_hit(centre)))
}

fn native_hit(at: Pt) -> Option<usize> {
    // SAFETY: Read-only hit test and ancestor lookup on borrowed handles.
    unsafe {
        let hit = WindowFromPoint(POINT { x: at.x, y: at.y });
        (!hit.is_invalid()).then(|| GetAncestor(hit, GA_ROOT).0 as usize)
    }
}

/// Describes the top-level windows whose frame contains `at`, front to back.
fn surfaces_at(at: Pt) -> Vec<Surface> {
    let mut found = Vec::new();
    // SAFETY: HWNDs are borrowed and only queried. Nothing is sent to another program.
    unsafe {
        let own = GetCurrentProcessId();
        let desktop = GetDesktopWindow();
        let shell = GetShellWindow();
        let mut shell_pid = 0;
        if !shell.is_invalid() {
            GetWindowThreadProcessId(shell, Some(&mut shell_pid));
        }
        let mut next = GetTopWindow(None);
        for _ in 0..4096 {
            let Ok(hwnd) = next else { break };
            next = GetWindow(hwnd, GW_HWNDNEXT);
            let mut outer = RECT::default();
            if GetWindowRect(hwnd, &mut outer).is_err() {
                continue;
            }
            let mut frame = outer;
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut frame).cast(),
                size_of::<RECT>() as u32,
            );
            if !physical(frame).contains(at) {
                continue;
            }
            // A window region is given relative to the window's own rectangle.
            let region = CreateRectRgn(0, 0, 0, 0);
            let shaped = GetWindowRgn(hwnd, region) != GDI_REGION_TYPE(0);
            let inside =
                !shaped || PtInRegion(region, at.x - outer.left, at.y - outer.top).as_bool();
            let _ = DeleteObject(region.into());
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut class = [0u16; 64];
            let count = GetClassNameW(hwnd, &mut class).max(0) as usize;
            let class = &class[..count];
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
            let mut alpha = 255;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            let attributes =
                GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags))
                    .is_ok()
                    .then_some((alpha, flags));
            let mut cloak = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloak).cast(), 4);
            let mut owner = (hwnd.0 as usize, pid);
            let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
            let mut client = RECT::default();
            let mut corner = POINT::default();
            let in_client = GetClientRect(hwnd, &mut client).is_ok()
                && ClientToScreen(hwnd, &mut corner).as_bool()
                && Rect::new(corner.x, corner.y, client.right, client.bottom).contains(at);
            let mut paint = window_paint(style, ex, attributes, in_client);
            // A packaged app is drawn by a core window of its own process inside a frame
            // that belongs to the frame host: the sound is the app's. Without that
            // window the frame host's name would be shown for sound it does not make.
            if class
                .iter()
                .copied()
                .eq("ApplicationFrameWindow".encode_utf16())
            {
                let mut core_pid = 0;
                let core = FindWindowExW(
                    Some(hwnd),
                    None,
                    windows::core::w!("Windows.UI.Core.CoreWindow"),
                    PCWSTR::null(),
                );
                if let Ok(core) = core {
                    GetWindowThreadProcessId(core, Some(&mut core_pid));
                    owner = (core.0 as usize, core_pid);
                }
                if core_pid == 0 || core_pid == pid {
                    paint = Paint::Undecidable;
                }
            }
            found.push(Surface {
                window: hwnd.0 as usize,
                owner,
                shown: IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && cloak == 0,
                own: pid == own || mdcap_class(class),
                shell: hwnd == desktop || hwnd == shell || shell_window(pid, shell_pid, class),
                covers: inside,
                paint,
            });
        }
    }
    found
}

#[cfg(test)]
mod region_owner_tests {
    use super::*;

    fn surface(window: usize, pid: u32) -> Surface {
        Surface {
            window,
            owner: (window, pid),
            shown: true,
            own: false,
            shell: false,
            covers: true,
            paint: Paint::Opaque,
        }
    }

    fn no_hit() -> Option<usize> {
        panic!("the native hit test is only for a window of unknown transparency")
    }

    #[test]
    fn the_frontmost_window_showing_at_the_centre_owns_the_region() {
        let front = surface(1, 10);
        let behind = surface(2, 20);
        assert_eq!(centre_owner(&[front, behind], no_hit), Ok((1, 10)));
        // Windows that are hidden, minimized or cloaked, mdcap's own frame and bar, and
        // windows that do not reach the centre are passed over, whatever their size.
        let hidden = Surface {
            shown: false,
            ..front
        };
        let ours = Surface { own: true, ..front };
        let elsewhere = Surface {
            covers: false,
            ..front
        };
        assert_eq!(
            centre_owner(&[hidden, ours, elsewhere, behind], no_hit),
            Ok((2, 20))
        );
        assert_eq!(centre_owner(&[], no_hit), Err(REGION_CENTRE_EMPTY));
    }

    #[test]
    fn a_shaped_window_gets_no_credit_for_a_hole_at_the_centre() {
        // `covers` is false when the window region does not contain the centre.
        let ring = Surface {
            covers: false,
            ..surface(1, 10)
        };
        assert_eq!(centre_owner(&[ring, surface(2, 20)], no_hit), Ok((2, 20)));
    }

    /// Review finding 1: the shell's process tree holds most running programs, so a
    /// region over the taskbar, the desktop or an Explorer window has no application.
    #[test]
    fn overlays_are_looked_through_and_the_shell_is_no_application() {
        let overlay = Surface {
            paint: Paint::Clear,
            ..surface(1, 10)
        };
        let taskbar = Surface {
            shell: true,
            ..surface(9, 90)
        };
        assert_eq!(
            centre_owner(&[overlay, surface(2, 20), taskbar], no_hit),
            Ok((2, 20))
        );
        assert_eq!(
            centre_owner(&[overlay, taskbar, surface(2, 20)], no_hit),
            Err(REGION_CENTRE_SHELL)
        );
        let class = |name: &str| name.encode_utf16().collect::<Vec<_>>();
        // Any window of the shell's process, and the shell's classes in any process.
        assert!(shell_window(700, 700, &class("CabinetWClass")));
        assert!(shell_window(701, 700, &class("Shell_TrayWnd")));
        assert!(shell_window(701, 700, &class("Shell_SecondaryTrayWnd")));
        assert!(shell_window(701, 0, &class("Progman")));
        assert!(!shell_window(701, 700, &class("Chrome_WidgetWin_1")));
        assert!(!shell_window(0, 0, &class("CabinetWClass")));
    }

    #[test]
    fn unknown_transparency_is_decided_by_the_native_hit_or_not_at_all() {
        let glass = Surface {
            paint: Paint::Unknown,
            ..surface(1, 10)
        };
        let behind = surface(2, 20);
        // Solid at the centre: Windows' hit test lands on it.
        assert_eq!(centre_owner(&[glass, behind], || Some(1)), Ok((1, 10)));
        // A hole, or a window that takes no input: undecided. The window behind is
        // never chosen on a guess.
        assert_eq!(
            centre_owner(&[glass, behind], || Some(2)),
            Err(REGION_CENTRE_UNDECIDED)
        );
        assert_eq!(
            centre_owner(&[glass, behind], || None),
            Err(REGION_CENTRE_UNDECIDED)
        );
    }

    /// Review finding 8: a hit test proves nothing for these, so they are never an owner
    /// and never looked through.
    #[test]
    fn composition_overlays_and_frames_without_content_are_undecidable() {
        let overlay = Surface {
            paint: Paint::Undecidable,
            ..surface(1, 10)
        };
        assert_eq!(
            centre_owner(&[overlay, surface(2, 20)], || Some(1)),
            Err(REGION_CENTRE_UNDECIDED)
        );
        assert_eq!(
            window_paint(
                WS_POPUP,
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST,
                None,
                true
            ),
            Paint::Undecidable
        );
        // Always-on-top application windows are composed the same way: a browser's
        // picture-in-picture, a pinned mini-player. With a caption, activatable and
        // inside the client area, such a window is its application's.
        let pinned = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST;
        let framed = WS_OVERLAPPEDWINDOW;
        assert_eq!(window_paint(framed, pinned, None, true), Paint::Opaque);
        // Outside its client area, without a caption, not activatable, a tool window or
        // layered: still undecided, so never looked through and never named.
        assert_eq!(
            window_paint(framed, pinned, None, false),
            Paint::Undecidable
        );
        assert_eq!(
            window_paint(WS_POPUP, pinned, None, true),
            Paint::Undecidable
        );
        for extra in [WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_LAYERED] {
            assert_eq!(
                window_paint(framed, pinned | extra, Some((255, LWA_ALPHA)), true),
                Paint::Undecidable
            );
        }
        let pip = Surface {
            paint: window_paint(framed, pinned, None, true),
            ..surface(1, 10)
        };
        assert_eq!(centre_owner(&[pip, surface(2, 20)], no_hit), Ok((1, 10)));
        // An ordinary application window composed the same way is not topmost.
        assert_eq!(
            window_paint(WS_POPUP, WS_EX_NOREDIRECTIONBITMAP, None, true),
            Paint::Opaque
        );
        assert_eq!(
            window_paint(WS_POPUP, WS_EX_TOPMOST, None, true),
            Paint::Opaque
        );
    }

    #[test]
    fn a_packaged_apps_core_process_is_the_owner_of_its_frame() {
        let frame = Surface {
            owner: (77, 700),
            ..surface(1, 10)
        };
        assert_eq!(centre_owner(&[frame], no_hit), Ok((77, 700)));
    }

    #[test]
    fn paint_follows_the_layered_attributes() {
        let none = WINDOW_EX_STYLE(0);
        assert_eq!(window_paint(WS_POPUP, none, None, true), Paint::Opaque);
        // A disabled window (its modal dialog is open) is not a layered style: opaque.
        assert_eq!(
            window_paint(WS_POPUP, WS_EX_NOACTIVATE, None, true),
            Paint::Opaque
        );
        assert_eq!(
            window_paint(WS_POPUP, WS_EX_LAYERED, None, true),
            Paint::Unknown
        );
        assert_eq!(
            window_paint(WS_POPUP, WS_EX_LAYERED, Some((255, LWA_COLORKEY)), true),
            Paint::Unknown
        );
        assert_eq!(
            window_paint(WS_POPUP, WS_EX_LAYERED, Some((0, LWA_ALPHA)), true),
            Paint::Clear
        );
        assert_eq!(
            window_paint(WS_POPUP, WS_EX_LAYERED, Some((128, LWA_ALPHA)), true),
            Paint::Opaque
        );
        assert_eq!(
            window_paint(
                WS_POPUP,
                WS_EX_LAYERED | WS_EX_TRANSPARENT,
                Some((255, LWA_ALPHA)),
                true
            ),
            Paint::Clear
        );
    }

    /// Reads the real desktop once without touching it. Whatever is at the centre of the
    /// primary display, the lookup returns and leaves the thread's DPI context alone.
    #[test]
    fn the_lookup_restores_the_callers_dpi_context() {
        // SAFETY: Reads and compares this thread's own DPI context.
        unsafe {
            let before = GetThreadDpiAwarenessContext();
            let _ = recording_region_owner(Rect::new(0, 0, 200, 200));
            assert!(AreDpiAwarenessContextsEqual(before, GetThreadDpiAwarenessContext()).as_bool());
        }
    }

    /// The rule against windows this test puts on the desktop: the description Windows
    /// gives of an ordinary, a disabled, a shaped, a click-through and a composition
    /// window, and the owner that follows from it.
    #[test]
    #[ignore = "shows windows on the desktop"]
    fn live_surfaces_of_real_windows_follow_the_centre_rule() {
        use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
        use windows::core::w;

        // SAFETY: The windows belong to this thread and are destroyed before it returns.
        unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let open = |ex: WINDOW_EX_STYLE, x: i32| {
                CreateWindowExW(
                    ex | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("M3 centre rule"),
                    WS_POPUP | WS_VISIBLE,
                    x,
                    200,
                    400,
                    300,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let centre = Pt::new(400, 350);
            // Only this test's windows are judged, as if another process owned them.
            let owner = |mine: &[HWND], at: Pt| {
                let surfaces: Vec<Surface> = surfaces_at(at)
                    .into_iter()
                    .filter(|surface| mine.iter().any(|w| w.0 as usize == surface.window))
                    .map(|surface| Surface {
                        own: false,
                        ..surface
                    })
                    .collect();
                centre_owner(&surfaces, || native_hit(at)).map(|(window, _)| window)
            };
            let id = |window: HWND| window.0 as usize;

            let plain = open(WINDOW_EX_STYLE(0), 200);
            assert_eq!(owner(&[plain], centre), Ok(id(plain)));
            // Disabled, as by its own modal dialog: still the visible owner.
            let _ = EnableWindow(plain, false);
            assert_eq!(owner(&[plain], centre), Ok(id(plain)));

            // In front of it, a window whose region is its left quarter only.
            let shaped = open(WINDOW_EX_STYLE(0), 200);
            SetWindowRgn(shaped, Some(CreateRectRgn(0, 0, 100, 300)), true);
            assert_eq!(owner(&[plain, shaped], centre), Ok(id(plain)));
            assert_eq!(owner(&[plain, shaped], Pt::new(250, 350)), Ok(id(shaped)));

            // A click-through overlay in front is looked through.
            let overlay = open(WS_EX_LAYERED | WS_EX_TRANSPARENT, 200);
            SetLayeredWindowAttributes(overlay, Default::default(), 255, LWA_ALPHA).unwrap();
            assert_eq!(owner(&[plain, shaped, overlay], centre), Ok(id(plain)));

            // A topmost composition window in front cannot be decided either way.
            let composed = open(WS_EX_NOREDIRECTIONBITMAP, 200);
            assert_eq!(
                owner(&[plain, shaped, overlay, composed], centre),
                Err(REGION_CENTRE_UNDECIDED)
            );

            // An always-on-top application window composed the same way has a caption
            // and can be activated: at its client area it is the owner.
            let pinned = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST,
                w!("STATIC"),
                w!("M3 centre rule"),
                WS_OVERLAPPEDWINDOW,
                200,
                200,
                400,
                300,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(pinned, SW_SHOWNOACTIVATE);
            assert_eq!(
                owner(&[plain, shaped, overlay, composed, pinned], centre),
                Ok(id(pinned))
            );
            let _ = DestroyWindow(pinned);

            for window in [composed, overlay, shaped, plain] {
                let _ = DestroyWindow(window);
            }
            SetThreadDpiAwarenessContext(previous);
        }
    }
}

pub(crate) fn windows(bounds: Rect, at: Pt, root_hit: HWND) -> Vec<Window> {
    window_snapshot(bounds, at, root_hit, None)
}

/// The window picks and the stacking record from one enumeration, as [`Snapshot::read`]
/// reads them, for a picture frozen in live mode.
pub(crate) fn stacked_windows(bounds: Rect) -> (Vec<Window>, Stacking) {
    let mut visual = Vec::new();
    let windows = window_snapshot(bounds, Pt::default(), HWND::default(), Some(&mut visual));
    (
        windows,
        Stacking {
            bounds,
            windows: visual,
        },
    )
}

fn window_snapshot(
    bounds: Rect,
    at: Pt,
    root_hit: HWND,
    visual: Option<&mut Vec<VisualWindow>>,
) -> Vec<Window> {
    // SAFETY: Z order is sampled from borrowed HWNDs without sending messages to them.
    let mut next = unsafe { GetTopWindow(None) };
    let handles = std::iter::from_fn(move || {
        let hwnd = next.as_ref().copied().ok()?;
        // SAFETY: This only queries the next HWND in the same Z order.
        next = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        Some(hwnd)
    });
    read_windows(handles, bounds, at, root_hit, visual, false)
}

#[cfg(feature = "test-hooks")]
pub(crate) fn fixture_windows(bounds: Rect, handles: &[HWND]) -> (Vec<Window>, Stacking) {
    let mut visual = Vec::new();
    let windows = read_windows(
        handles.iter().copied(),
        bounds,
        Pt::default(),
        HWND::default(),
        Some(&mut visual),
        true,
    );
    (
        windows,
        Stacking {
            bounds,
            windows: visual,
        },
    )
}

fn read_windows(
    handles: impl Iterator<Item = HWND>,
    bounds: Rect,
    at: Pt,
    root_hit: HWND,
    mut visual: Option<&mut Vec<VisualWindow>>,
    fixture: bool,
) -> Vec<Window> {
    let mut found = Vec::new();
    // SAFETY: HWNDs are borrowed. The desktop snapshot does not send messages to other programs.
    unsafe {
        let own = GetCurrentProcessId();
        let desktop = GetDesktopWindow();
        let shell = GetShellWindow();
        let mut above_native_hit = !root_hit.is_invalid();
        for hwnd in handles.take(4096) {
            if hwnd == root_hit {
                above_native_hit = false;
            }
            if hwnd == desktop
                || hwnd == shell
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
            {
                continue;
            }
            let enabled = IsWindowEnabled(hwnd).as_bool();
            if visual.is_none() && !enabled {
                continue;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut class = [0u16; 64];
            let count = GetClassNameW(hwnd, &mut class).max(0) as usize;
            // The overlay, a pin and the recording bar are not in the picture: they are
            // left out of the copy, so what is behind them shows there. Any other window of
            // ours or of another mdcap process (a notice) is no pick, but it does cover
            // what is behind it.
            let ours = !fixture && (pid == own || mdcap_class(&class[..count]));
            let absent = if fixture {
                pid != own
            } else {
                ours && capture_excluded(hwnd)
            };
            if absent || ours && visual.is_none() {
                continue;
            }
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
            let layered = ex.contains(WS_EX_LAYERED);
            let cloak = window_cloaked(hwnd);
            let fully_transparent = uniform_alpha(hwnd) == Some(0);
            if cloak == Some(true) || fully_transparent {
                continue;
            }
            let extended = extended_frame(hwnd);
            let outer = if extended.is_none() {
                outer_rect(hwnd)
            } else {
                None
            };
            let identity = (hwnd.0 as usize, pid);
            if let Some(visual) = visual.as_deref_mut()
                && let Some(rect) = stack_rect(extended, outer, bounds)
            {
                visual.push(VisualWindow {
                    identity,
                    rect,
                    frame: (cloak == Some(false)).then_some(extended).flatten(),
                    plain: surface_plain(hwnd),
                    clip: maximised_on(hwnd),
                    covers_picks: !layered_click_through(ex)
                        && (extended.is_some() || outer.is_some()),
                });
            }
            let Some(frame) = extended.or(outer) else {
                continue;
            };
            if !enabled || ours {
                continue;
            }
            let description = WindowDescription {
                rect: frame,
                visible: IsWindowVisible(hwnd).as_bool(),
                minimized: IsIconic(hwnd).as_bool(),
                cloaked: false,
                owned: pid == own && !fixture,
                click_through: layered_click_through(ex),
                fully_transparent,
            };
            if let Some(rect) = hittable(description, bounds) {
                // Native hit testing wins at the sampled pixel for layered holes, for
                // which USER does not expose a foreign window's alpha bitmap.
                let pass_through = (layered && above_native_hit && rect.contains(at)).then_some(at);
                let frame = description.rect;
                let mut corner = 0u32;
                let preference = DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw mut corner).cast(),
                    4,
                )
                .ok()
                .map(|()| corner);
                let mut monitor = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let have_monitor = GetMonitorInfoW(
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                )
                .as_bool();
                let full = have_monitor && physical(monitor.rcMonitor) == frame;
                let radius = corner_radius(preference);
                let rounded = if full || IsZoomed(hwnd).as_bool() || layered {
                    None
                } else {
                    mdcap_model::overlay::Rounded::window(
                        frame,
                        have_monitor.then(|| physical(monitor.rcWork)),
                        GetDpiForWindow(hwnd),
                        radius,
                    )
                };
                found.push(Window {
                    identity,
                    rect,
                    pass_through,
                    rounded,
                });
            }
        }
    }
    found
}

pub(crate) fn identify(hwnd: HWND) -> Source {
    if hwnd.0.is_null() {
        return Source::default();
    }
    let mut caption = [0u16; 512];
    let mut pid = 0;
    // SAFETY: The pointers refer to live writable buffers and the process handle is closed here.
    unsafe {
        let len = GetWindowTextW(hwnd, &mut caption).max(0) as usize;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let app = if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buffer = [0u16; 1024];
            let mut count = buffer.len() as u32;
            let result = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut count,
            );
            let _ = CloseHandle(process);
            if result.is_ok() {
                let path = String::from_utf16_lossy(&buffer[..count as usize]);
                Path::new(&path)
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        Source {
            app,
            title: String::from_utf16_lossy(&caption[..len]),
        }
    }
}

/// The physical bounds of the window selected for recording.
pub fn recording_window_bounds(handle: usize) -> Result<Rect> {
    let hwnd = HWND(handle as *mut c_void);
    let mut bounds = RECT::default();
    // SAFETY: DWM writes physical screen coordinates into the supplied RECT.
    let extended = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut bounds as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if extended.is_err() {
        // SAFETY: GetWindowRect writes a RECT and accepts stale handles.
        with_physical_display_coordinates(|| unsafe { GetWindowRect(hwnd, &mut bounds) })?;
    }
    Ok(physical(bounds))
}

/// The creation time (FILETIME ticks) of the process owning a window, or `None` when the window
/// no longer exists, belongs to another process than `pid`, or the process cannot be queried.
pub fn window_process_created(hwnd: usize, pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::FILETIME;
    let hwnd = HWND(hwnd as *mut c_void);
    // SAFETY: Read-only queries on a handle value; the process handle is closed before returning.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut owner));
        if owner != pid || pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let [mut born, mut exited, mut system, mut user] = [FILETIME::default(); 4];
        let times = GetProcessTimes(process, &mut born, &mut exited, &mut system, &mut user);
        let _ = CloseHandle(process);
        times.ok()?;
        Some((u64::from(born.dwHighDateTime) << 32) | u64::from(born.dwLowDateTime))
    }
}

/// Private bytes and combined CPU time in 100 ns units, for an owned child of the caller.
pub fn process_usage(pid: u32) -> Result<(usize, u64)> {
    use windows::Win32::{Foundation::FILETIME, System::ProcessStatus::*};
    // SAFETY: The process handle and counters are local, and the handle is closed after querying.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let usage = (|| {
            let mut stats = PROCESS_MEMORY_COUNTERS_EX {
                cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                ..Default::default()
            };
            GetProcessMemoryInfo(process, (&raw mut stats).cast(), stats.cb)?;
            let [mut born, mut exited, mut system, mut user] = [FILETIME::default(); 4];
            GetProcessTimes(process, &mut born, &mut exited, &mut system, &mut user)?;
            let ticks = |time: FILETIME| {
                (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
            };
            Ok((stats.PrivateUsage, ticks(system) + ticks(user)))
        })();
        let _ = CloseHandle(process);
        usage
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn display_enumeration_restores_the_calling_threads_dpi_context() {
        use super::*;
        // SAFETY: The test changes and restores only its own thread.
        unsafe {
            let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
            assert!(!old.0.is_null());
            let _ = displays();
            let restored = AreDpiAwarenessContextsEqual(
                GetThreadDpiAwarenessContext(),
                DPI_AWARENESS_CONTEXT_UNAWARE,
            );
            SetThreadDpiAwarenessContext(old);
            assert!(restored.as_bool());
        }
    }

    #[test]
    fn previous_child_controls_and_resident_are_recognized_by_class() {
        use super::mdcap_class;
        for class in [
            "mdcap drawn control",
            "mdcap frozen display",
            "mdcap selection shade",
            "mdcap-resident",
            "mdcap record-bar",
            "mdcap record-edge",
        ] {
            assert!(mdcap_class(&class.encode_utf16().collect::<Vec<_>>()));
        }
        for class in ["Chrome_WidgetWin_1", "mdcapture", "unrelated mdcap window"] {
            assert!(!mdcap_class(&class.encode_utf16().collect::<Vec<_>>()));
        }
    }

    #[test]
    fn failed_corner_preference_query_produces_square_corners() {
        use super::corner_radius;
        assert_eq!(corner_radius(None), 0);
        assert_eq!(corner_radius(Some(1)), 0);
        assert_eq!(corner_radius(Some(0)), 8);
        assert_eq!(corner_radius(Some(3)), 4);
    }

    #[test]
    fn background_thread_mode_is_restored_on_drop() {
        std::thread::spawn(|| {
            let guard = super::BackgroundThread::enter().unwrap();
            assert!(super::BackgroundThread::enter().is_err());
            drop(guard);
            assert!(super::BackgroundThread::enter().is_ok());
        })
        .join()
        .unwrap();
    }

    use super::*;

    #[test]
    fn only_layered_transparent_style_is_skipped_by_layered_hit_testing() {
        assert!(!layered_click_through(WS_EX_TRANSPARENT));
        assert!(!layered_click_through(WS_EX_LAYERED));
        assert!(layered_click_through(
            WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW
        ));
    }

    #[test]
    fn hit_filter_keeps_visible_tools_in_z_order_and_ignores_unhittable_windows() {
        let bounds = Rect::new(-50, 0, 100, 80);
        let normal = WindowDescription {
            rect: Rect::new(-60, 3, 80, 30),
            visible: true,
            minimized: false,
            cloaked: false,
            owned: false,
            click_through: false,
            fully_transparent: false,
        };
        let tool = WindowDescription {
            rect: Rect::new(-6, 5, 10, 10),
            ..normal
        };
        let list = [
            WindowDescription {
                click_through: true,
                ..normal
            },
            WindowDescription {
                fully_transparent: true,
                ..normal
            },
            WindowDescription {
                rect: Rect::new(0, 0, 0, 0),
                ..normal
            },
            WindowDescription {
                visible: false,
                ..normal
            },
            WindowDescription {
                cloaked: true,
                ..normal
            },
            WindowDescription {
                minimized: true,
                ..normal
            },
            WindowDescription {
                owned: true,
                ..normal
            },
            tool,
            normal,
        ];
        let filtered = list
            .into_iter()
            .filter_map(|d| hittable(d, bounds))
            .collect::<Vec<_>>();
        assert_eq!(filtered, [tool.rect, Rect::new(-50, 3, 70, 30)]);
    }

    #[test]
    fn capture_reports_access_failure_as_desktop_unavailable() {
        let error = screen_error("BitBlt", Error::new(E_ACCESSDENIED, "Denied"));
        assert_eq!(error.code(), E_ACCESSDENIED);
        assert!(error.to_string().contains("desktop may be locked"));
    }

    #[test]
    fn counter_arithmetic_saturates_and_does_not_wrap() {
        assert_eq!(ticks_to_units(10_000, 10_000, 10_301, 1000), 30);
        assert_eq!(ticks_to_units(10_000, 2, 1, 1000), 0);
        assert_eq!(ticks_to_units(1, 0, u64::MAX, 1000), u32::MAX);
        let clock = Clock::new().unwrap();
        let counter = clock.now();
        assert_eq!(clock.ms(counter, counter), 0);
        let _ = foreground();
        assert_eq!(Clock(1000).us(1, 2), 1000);
    }

    #[test]
    fn physical_rectangles_keep_negative_origins_and_reject_empty_bitmaps() {
        assert_eq!(
            physical(RECT {
                left: -1200,
                top: -20,
                right: 0,
                bottom: 980
            }),
            Rect::new(-1200, -20, 1200, 1000)
        );
        assert_eq!(pixel_len(Rect::new(-50, -60, 2, 3)), Some(6));
        assert_eq!(pixel_len(Rect::new(0, 0, 0, 3)), None);
    }

    #[test]
    #[ignore = "reads the input desktop"]
    fn a_snapshot_is_of_the_place_it_was_given() {
        // Not where the pointer is, so a second reading of it would show.
        let given = pointer_position().map_or(Pt::new(3, 5), |at| Pt::new(at.x + 3, at.y + 5));
        assert_eq!(Snapshot::sample_at(Some(given)).unwrap().pointer(), given);
        let clock = Clock::new().unwrap();
        let bounds = Rect::new(0, 0, 64, 64);
        let read = Snapshot::sample_at(Some(given))
            .unwrap()
            .read(clock, bounds);
        assert_eq!(read.unwrap().pointer, given);
    }

    #[test]
    fn a_cursor_pixel_preserves_transparency_and_unpremultiplies_colour() {
        assert_eq!(cursor_pixel(&[0, 0, 0], &[255, 255, 255]), [0; 4]);
        assert_eq!(
            cursor_pixel(&[0, 0, 128], &[127, 127, 255]),
            [255, 0, 0, 128]
        );
    }

    const CLEAR: [u8; 4] = [0; 4];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const WHITE: [u8; 4] = [255; 4];

    /// The picture of a cursor given as (over black, over white) for each pixel.
    fn drawn(pixels: &[(u8, u8)], size: [usize; 2]) -> (Cursor, Vec<[u8; 4]>) {
        let side = |pick: fn(&(u8, u8)) -> u8| -> Vec<u8> {
            pixels.iter().flat_map(|p| [pick(p); 4]).collect()
        };
        let cursor = cursor_picture(&side(|p| p.0), &side(|p| p.1), size, Pt::new(1, 0));
        let rgba = cursor.rgba.as_chunks::<4>().0.to_vec();
        (cursor, rgba)
    }

    #[test]
    fn an_inverting_cursor_shows_on_light_and_on_dark() {
        const INVERTS: (u8, u8) = (255, 0);
        const THROUGH: (u8, u8) = (0, 255);
        let (cursor, rgba) = drawn(&[THROUGH, INVERTS, THROUGH], [3, 1]);
        // One pixel larger on every side, with the tip on the same pixel of the cursor.
        assert_eq!((cursor.width, cursor.height), (5, 3));
        assert_eq!(cursor.hotspot, Pt::new(2, 1));
        let edge = [CLEAR, WHITE, WHITE, WHITE, CLEAR];
        let line = [CLEAR, WHITE, BLACK, WHITE, CLEAR];
        assert_eq!(rgba, [edge, line, edge].concat());
        // Inverting only in part, as a grey in such a cursor does, is inverting.
        assert_eq!(drawn(&[(128, 127)], [1, 1]).1[4], BLACK);
        // The edge fills only what was clear.
        let (_, rgba) = drawn(&[INVERTS, (90, 90), (0, 128)], [3, 1]);
        assert_eq!(rgba[6..9], [BLACK, [90, 90, 90, 255], [0, 0, 0, 127]]);
    }

    #[test]
    fn a_cursor_that_does_not_invert_keeps_its_size_and_pixels() {
        let (cursor, rgba) = drawn(&[(0, 255), (0, 0), (255, 255), (0, 128)], [2, 2]);
        assert_eq!((cursor.width, cursor.height), (2, 2));
        assert_eq!(cursor.hotspot, Pt::new(1, 0));
        assert_eq!(rgba, [CLEAR, BLACK, WHITE, [0, 0, 0, 127]]);
    }

    #[test]
    fn the_largest_inverting_cursor_does_not_outgrow_the_limit() {
        let side = CURSOR_SIDE as usize;
        let (cursor, rgba) = drawn(&vec![(255, 0); side], [side, 1]);
        assert_eq!((cursor.width, cursor.height), (512, 1));
        assert!(rgba.iter().all(|pixel| *pixel == BLACK));
    }

    #[test]
    fn windows_draws_a_caret_that_inverts_and_the_picture_of_it_has_an_edge() {
        // A bar in column 16, from row 4 to row 27, that inverts: both masks set.
        let row = |bar: bool| [0, 0, if bar { 0x80 } else { 0 }, 0];
        let xor: Vec<u8> = (0..32).flat_map(|y| row((4..28).contains(&y))).collect();
        let and = [0xff_u8; 32 * 4];
        // SAFETY: Both masks hold 32 rows of 32 bits, as the call is told. The cursor is
        // destroyed once, after its last use, and never set as the system's.
        let picture = unsafe {
            let caret = CreateCursor(
                None,
                16,
                9,
                32,
                32,
                and.as_ptr().cast(),
                xor.as_ptr().cast(),
            )
            .unwrap();
            let picture = cursor(HICON(caret.0));
            DestroyCursor(caret).unwrap();
            picture.unwrap()
        };
        assert_eq!((picture.width, picture.height), (34, 34));
        assert_eq!(picture.hotspot, Pt::new(17, 10));
        let pixel = |x: usize, y: usize| picture.rgba.as_chunks::<4>().0[y * 34 + x];
        for y in 5..29 {
            assert_eq!(
                [15, 16, 17, 18, 19].map(|x| pixel(x, y)),
                [CLEAR, WHITE, BLACK, WHITE, CLEAR]
            );
        }
        assert_eq!([4, 29].map(|y| pixel(17, y)), [WHITE; 2]);
        assert_eq!([3, 30].map(|y| pixel(17, y)), [CLEAR; 2]);
    }
}
