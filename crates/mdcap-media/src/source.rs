//! Capture sources: the small trait the recorder drives, and the Windows Graphics Capture
//! backend for a whole display or a region of one.
//!
//! A duplication backend (R5b, only if the R5 gate fails) implements [`CaptureSource`] too.
//!
//! The pointer is the session's own setting (`SetIsCursorCaptureEnabled`), so it is drawn by the
//! system once or not at all. A region is cut on the GPU from the display frame: the box is
//! clamped to the display and taken in display-local pixels (so a display at a negative origin
//! works). NV12 needs even sizes, so an odd region is widened by one real pixel to the right or
//! bottom where the display has one, and otherwise the edge pixel is repeated. The true size is
//! reported next to the padded one for container-level handling in R14b. H.264 4:2:0 SPS
//! cropping uses two-pixel units, so it cannot remove the single padded pixel.
//!
//! The yellow capture border: the session starts with the system default, the borderless access
//! request is made without waiting (as the overlay does), and the border is dropped when access
//! is granted. [`CaptureSource::border`] reports where that stands.

use mdcap_model::geom::Rect;
use std::{
    fmt,
    marker::PhantomData,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
            GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus,
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice,
                ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
            },
            Dxgi::{
                Common::{
                    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
                DXGI_OUTPUT_DESC1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput,
                IDXGIOutput6,
            },
        },
        System::{
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
                GetModuleHandleExW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            },
            Performance::QueryPerformanceFrequency,
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
                RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
            },
        },
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    },
    core::{IInspectable, Interface, PCWSTR, factory, w},
};
use windows_future::IAsyncOperation;

/// What a source captures, in physical desktop pixels (negative origins allowed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The display whose desktop bounds are exactly this rectangle.
    Display(Rect),
    /// A rectangle of the desktop; it is cut from the display it overlaps most.
    Region(Rect),
    /// A rectangle on a specific display, both in desktop coordinates.
    DisplayRegion { display: Rect, region: Rect },
}

/// The pixel format a source delivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixel {
    /// Eight bits per channel BGRA; the system converts an HDR display to SDR.
    Bgra8,
    /// Half-float scRGB, for the HDR conversion path (R7).
    Fp16,
}

impl Pixel {
    pub(crate) fn winrt(self) -> DirectXPixelFormat {
        match self {
            Pixel::Bgra8 => DirectXPixelFormat::B8G8R8A8UIntNormalized,
            Pixel::Fp16 => DirectXPixelFormat::R16G16B16A16Float,
        }
    }

    fn dxgi(self) -> DXGI_FORMAT {
        match self {
            Pixel::Bgra8 => DXGI_FORMAT_B8G8R8A8_UNORM,
            Pixel::Fp16 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        }
    }
}

/// How a source is opened.
#[derive(Clone, Copy, Debug)]
pub struct SourceOptions {
    /// What to capture.
    pub target: Target,
    /// Whether the mouse pointer is composited into the frames.
    pub pointer: bool,
    /// The delivered pixel format.
    pub pixel: Pixel,
    /// Whether to ask for the yellow capture border to be dropped (the recorder always does;
    /// the gate program turns it off for a positive control).
    pub hide_border: bool,
}

/// A source failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    /// The display geometry changed, or window content exceeded the capture surface.
    GeometryChanged,
    /// The captured item (the display) was closed by the system.
    ItemClosed,
    /// The graphics device was removed or reset.
    DeviceLost,
    /// FP16 window content cannot be scaled by the SDR video processor.
    Fp16ScalingUnsupported,
    /// The window is minimized, hidden, or cloaked.
    WindowUnavailable,
    /// Anything else, with the failing stage in the text.
    Other(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GeometryChanged => {
                f.write_str("The capture geometry changed or exceeds the surface")
            }
            Self::ItemClosed => f.write_str("The captured display was closed"),
            Self::DeviceLost => f.write_str("The graphics device was lost"),
            Self::Fp16ScalingUnsupported => f.write_str("FP16 window scaling is unsupported"),
            Self::WindowUnavailable => f.write_str("The window is minimized, hidden, or cloaked"),
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for SourceError {}

pub(crate) fn stage(what: &str) -> impl FnOnce(windows::core::Error) -> SourceError + '_ {
    move |e| {
        if e.code() == DXGI_ERROR_DEVICE_REMOVED || e.code() == DXGI_ERROR_DEVICE_RESET {
            SourceError::DeviceLost
        } else {
            SourceError::Other(format!("{what}: {e}"))
        }
    }
}

pub(crate) fn other(text: &str) -> SourceError {
    SourceError::Other(text.into())
}

/// Where the request to drop the yellow capture border stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BorderOutcome {
    /// The answer to the borderless access request as text; "pending" while it is unanswered,
    /// "not requested" when the options did not ask.
    pub access: String,
    /// Whether the session was switched to border-free (access granted and the call accepted).
    pub border_off_accepted: bool,
    /// The failure text of the switch, empty otherwise.
    pub detail: String,
    /// Whether the answer is in (or was never asked for or timed out).
    pub resolved: bool,
}

/// One captured picture, borrowed from its source: it stays valid until it is dropped, and the
/// source cannot produce another one meanwhile. GPU work the consumer queues on the source's
/// context is ordered before the source's next copy into the same texture.
pub struct Frame<'a> {
    /// The picture. For a region this is the even-sized crop.
    pub texture: ID3D11Texture2D,
    /// Width of `texture` in pixels (even for a region).
    pub width: u32,
    /// Height of `texture` in pixels (even for a region).
    pub height: u32,
    /// The requested width. It differs from `width` by at most one pixel and is kept for
    /// container-level handling.
    pub visible_width: u32,
    /// The visible height (see `visible_width`).
    pub visible_height: u32,
    /// The format of `texture`, read from its description.
    pub format: DXGI_FORMAT,
    /// The source's own timestamp, converted once to QueryPerformanceCounter ticks.
    pub qpc: i64,
    /// Timestamp of an older picture replaced by this one in the capture pool.
    pub discarded_qpc: Option<i64>,
    pub(crate) _lease: Option<Direct3D11CaptureFrame>,
    pub(crate) _source: PhantomData<&'a mut ()>,
}

/// Counters a source keeps for the recorder's drop reporting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceStats {
    /// Frames delivered.
    pub frames: u64,
    /// Waits that ended with no frame in the pool (a stall of the capture, or a still screen).
    pub timeouts: u64,
    /// Frames that were already queued behind the one delivered (the consumer was late).
    pub queued_behind: u64,
    /// Frames skipped or copied unscaled after a window scaling failure.
    pub scaling_failures: u64,
}

/// A capture backend. The recorder owns the device and context for the later GPU stages.
pub trait CaptureSource {
    /// Opens admission to the prepared session on its opening thread.
    fn start(&mut self) -> Result<(), SourceError>;
    /// Starts a fresh capture session on the same device so a still target supplies a picture.
    fn refresh(&mut self) -> Result<(), SourceError>;
    /// Checks the capture item and device without acquiring a picture.
    fn check_target(&mut self) -> Result<(), SourceError>;
    /// The D3D11 device on the capture adapter.
    fn device(&self) -> &ID3D11Device;
    /// The immediate context of [`CaptureSource::device`].
    fn context(&self) -> &ID3D11DeviceContext;
    /// The size of the pictures delivered (even for a region), in pixels.
    fn size(&self) -> (u32, u32);
    /// The visible size of the pictures: `size` less at most one padded pixel each way.
    fn visible_size(&self) -> (u32, u32) {
        self.size()
    }
    /// Where the border request stands. It changes as the answer arrives.
    fn border(&self) -> &BorderOutcome;
    /// Counters since the source was opened.
    fn stats(&self) -> SourceStats;
    /// Capture timestamps for pictures skipped independently of a returned frame.
    fn take_lost_frames(&mut self) -> Vec<i64> {
        Vec::new()
    }
    /// Availability changes already observed while acquiring pictures.
    fn take_window_event(&mut self) -> Option<crate::window::WindowEvent> {
        None
    }
    /// Waits up to `timeout` for the next picture; `None` if none came in time. A pending
    /// border answer is handled here.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame<'_>>, SourceError>;
}

/// A region cut from a display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    /// The box to copy, in pixels from the display's top left corner. One pixel larger than the
    /// visible region in a direction where the display had a real pixel to give.
    pub src: Rect,
    /// The visible width (the clamped region).
    pub visible_w: u32,
    /// The visible height.
    pub visible_h: u32,
    /// The even output width.
    pub width: u32,
    /// The even output height.
    pub height: u32,
}

impl Crop {
    /// The output columns not covered by `src` (0 or 1): filled by repeating the edge.
    fn repeat_x(&self) -> bool {
        self.width as i32 > self.src.w
    }

    fn repeat_y(&self) -> bool {
        self.height as i32 > self.src.h
    }
}

/// Plans the cut of `region` from `display` (both physical desktop rectangles). `None` when they
/// do not overlap.
pub fn plan_crop(display: Rect, region: Rect) -> Option<Crop> {
    let part = display.intersect(region)?;
    if part.w <= 0 || part.h <= 0 {
        return None;
    }
    let even = |n: i32| ((n as u32) + 1) & !1;
    let local = Rect::new(part.x - display.x, part.y - display.y, part.w, part.h);
    let widen_w = local.w % 2 == 1 && local.right() < display.w;
    let widen_h = local.h % 2 == 1 && local.bottom() < display.h;
    Some(Crop {
        src: Rect::new(
            local.x,
            local.y,
            local.w + i32::from(widen_w),
            local.h + i32::from(widen_h),
        ),
        visible_w: part.w as u32,
        visible_h: part.h as u32,
        width: even(part.w),
        height: even(part.h),
    })
}

/// Converts a Windows Graphics Capture timestamp (100 ns units of the performance counter) to
/// counter ticks at `frequency` ticks per second. Done once, here.
pub fn qpc_ticks(hundred_ns: i64, frequency: i64) -> i64 {
    (i128::from(hundred_ns) * i128::from(frequency) / 10_000_000) as i64
}

pub(crate) struct Found {
    pub(crate) adapter: IDXGIAdapter1,
    output: IDXGIOutput,
    pub(crate) bounds: Rect,
    pub(crate) monitor: windows::Win32::Graphics::Gdi::HMONITOR,
    device_name: [u16; 32],
}

pub(crate) fn find_output(target: Target) -> Result<Found, SourceError> {
    find_matching_output(|bounds, _| match target {
        Target::Display(want) | Target::DisplayRegion { display: want, .. } => {
            i64::from(want == bounds)
        }
        Target::Region(want) => bounds
            .intersect(want)
            .map_or(0, |i| i64::from(i.w) * i64::from(i.h)),
    })?
    .ok_or_else(|| match target {
        Target::Display(_) | Target::DisplayRegion { .. } => SourceError::GeometryChanged,
        Target::Region(_) => other("No attached display matches the capture target"),
    })
}

fn find_matching_output(
    score: impl Fn(Rect, [u16; 32]) -> i64,
) -> Result<Option<Found>, SourceError> {
    let mut best: Option<(i64, Found)> = None;
    // SAFETY: The DXGI interfaces are used on this thread only.
    unsafe {
        let dxgi: IDXGIFactory1 = CreateDXGIFactory1().map_err(stage("DXGI factory"))?;
        for ai in 0.. {
            let Ok(adapter) = dxgi.EnumAdapters1(ai) else {
                break;
            };
            for oi in 0.. {
                let Ok(output) = adapter.EnumOutputs(oi) else {
                    break;
                };
                let desc = output.GetDesc().map_err(stage("Display bounds"))?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = desc.DesktopCoordinates;
                let bounds = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
                let score = score(bounds, desc.DeviceName);
                if score > best.as_ref().map_or(0, |(s, _)| *s) {
                    best = Some((
                        score,
                        Found {
                            adapter: adapter.clone(),
                            output,
                            bounds,
                            monitor: desc.Monitor,
                            device_name: desc.DeviceName,
                        },
                    ));
                }
            }
        }
    }
    Ok(best.map(|(_, found)| found))
}

/// One reading of a display's HDR state.
#[derive(Debug)]
pub struct HdrSnapshot {
    /// Windows is outputting HDR10 on the display.
    pub hdr_mode: bool,
    /// The HDR10 description to record with: `None` in SDR mode, an error when the display
    /// is in HDR mode without usable mastering data.
    pub colour: Result<Option<mdcap_mux::entry::ColourBoxes>, SourceError>,
}

fn output_colour(output: &IDXGIOutput) -> Result<DXGI_OUTPUT_DESC1, SourceError> {
    let output: IDXGIOutput6 = output.cast().map_err(stage("HDR display interface"))?;
    // SAFETY: Read-only query on a live DXGI output.
    unsafe { output.GetDesc1() }.map_err(stage("HDR display description"))
}

fn hdr10_colour(
    desc: &DXGI_OUTPUT_DESC1,
) -> Result<Option<mdcap_mux::entry::ColourBoxes>, SourceError> {
    use mdcap_mux::entry::{Colour, ColourBoxes, LightLevel, Mastering};

    if desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
        return Ok(None);
    }
    let xy = |xy: [f32; 2]| {
        let [x, y] = xy;
        (x > 0.0 && y > 0.0 && x + y <= 1.001)
            .then(|| ((x * 50_000.0).round() as u16, (y * 50_000.0).round() as u16))
    };
    let [Some(green), Some(blue), Some(red), Some(white_point)] = [
        desc.GreenPrimary,
        desc.BluePrimary,
        desc.RedPrimary,
        desc.WhitePoint,
    ]
    .map(xy) else {
        return Err(other(
            "The HDR display did not report valid mastering chromaticities",
        ));
    };
    let (min, max) = (desc.MinLuminance, desc.MaxLuminance);
    if !(min >= 0.0 && min < max && (1.0..=10_000.0).contains(&max)) {
        return Err(other(
            "The HDR display did not report valid mastering luminance",
        ));
    }
    Ok(Some(ColourBoxes {
        colour: Some(Colour::hdr10()),
        mastering: Some(Mastering {
            primaries: [green, blue, red],
            white_point,
            max_luminance: (max * 10_000.0).round() as u32,
            min_luminance: (min * 10_000.0).round() as u32,
        }),
        // DXGI reports display limits, while MaxCLL and MaxFALL describe the content.
        // Zero signals unknown while the recording is still being written.
        light: Some(LightLevel {
            max_content: 0,
            max_frame_average: 0,
        }),
    }))
}

pub(crate) fn pin_capture_runtime() -> Result<(), SourceError> {
    // A native WGC thread can outlive apartment teardown and still run this DLL's code, so the
    // system module stays mapped for the life of the process (see mdcap-capture live.rs).
    // SAFETY: Loaded from System32 only. With FROM_ADDRESS the loader reads the handle as an
    // address, and the temporary load is released after the pin.
    unsafe {
        let module = LoadLibraryExW(
            w!("GraphicsCapture.dll"),
            None,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
        .map_err(stage("Load capture runtime"))?;
        let mut pinned = HMODULE::default();
        let result = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            PCWSTR(module.0.cast()),
            &mut pinned,
        );
        let _ = FreeLibrary(module);
        result.map_err(stage("Pin capture runtime"))
    }
}

/// The apartment and DPI settings of the opening thread, put back when dropped.
pub(crate) struct ThreadState {
    dpi: windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT,
    apartment: bool,
}

impl ThreadState {
    pub(crate) fn enter() -> Self {
        // SAFETY: Thread-local settings. A changed apartment mode is tolerated and not balanced.
        unsafe {
            Self {
                dpi: SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2),
                apartment: RoInitialize(RO_INIT_MULTITHREADED).is_ok(),
            }
        }
    }
}

impl Drop for ThreadState {
    fn drop(&mut self) {
        // SAFETY: Restores what `enter` changed; the uninitialise matches a successful call.
        unsafe {
            if !self.dpi.0.is_null() {
                SetThreadDpiAwarenessContext(self.dpi);
            }
            if self.apartment {
                RoUninitialize();
            }
        }
    }
}

/// The capture session and its frame pool; closes both when dropped, also on error paths.
pub(crate) struct Session {
    pub(crate) pool: Direct3D11CaptureFramePool,
    pub(crate) session: GraphicsCaptureSession,
    pub(crate) item: GraphicsCaptureItem,
    pub(crate) tokens: (Option<i64>, Option<i64>),
}

impl Session {
    pub(crate) fn new(
        pool: Direct3D11CaptureFramePool,
        item: GraphicsCaptureItem,
        pointer: bool,
    ) -> Result<Self, SourceError> {
        let session = match pool.CreateCaptureSession(&item) {
            Ok(session) => session,
            Err(error) => {
                let _ = pool.Close();
                return Err(stage("Session")(error));
            }
        };
        let capture = Self {
            pool,
            session,
            item,
            tokens: (None, None),
        };
        capture
            .session
            .SetIsCursorCaptureEnabled(pointer)
            .map_err(stage("Pointer setting"))?;
        every_composition(&capture.session);
        Ok(capture)
    }

    pub(crate) fn watch_frames(&mut self) -> Result<mpsc::Receiver<()>, SourceError> {
        let (tx, arrived) = mpsc::sync_channel(1);
        self.tokens.0 = Some(
            self.pool
                .FrameArrived(
                    &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                        move |_, _| {
                            let _ = tx.try_send(());
                            Ok(())
                        },
                    ),
                )
                .map_err(stage("Frame event"))?,
        );
        Ok(arrived)
    }

    pub(crate) fn refresh(
        &mut self,
        winrt: &IDirect3DDevice,
        pixel: Pixel,
        (width, height): (u32, u32),
        border: &mut BorderOutcome,
    ) -> Result<mpsc::Receiver<()>, SourceError> {
        let pointer = self
            .session
            .IsCursorCaptureEnabled()
            .map_err(stage("Pointer setting"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            winrt,
            pixel.winrt(),
            3,
            SizeInt32 {
                Width: width as i32,
                Height: height as i32,
            },
        )
        .map_err(stage("Frame pool"))?;
        let mut next = Self::new(pool, self.item.clone(), pointer)?;
        let border_error = border
            .border_off_accepted
            .then(|| next.session.SetIsBorderRequired(false).err())
            .flatten();
        let arrived = next.watch_frames()?;
        next.session
            .StartCapture()
            .map_err(stage("Start capture"))?;
        if let Some(error) = border_error {
            border.border_off_accepted = false;
            border.detail = error.to_string();
        }
        next.tokens.1 = self.tokens.1.take();
        *self = next;
        Ok(arrived)
    }
}

/// A capture operation can race with a closed item or removed device.
pub(crate) fn recheck_target<T>(
    operation: Result<T, SourceError>,
    check: impl FnOnce() -> Result<(), SourceError>,
) -> Result<T, SourceError> {
    operation.or_else(|error| {
        check()?;
        Err(error)
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(t) = self.tokens.0 {
            let _ = self.pool.RemoveFrameArrived(t);
        }
        if let Some(t) = self.tokens.1 {
            let _ = self.item.RemoveClosed(t);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// How long a borderless answer may stay pending before the request is dropped and the border kept.
const BORDER_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Pending {
    operation: IAsyncOperation<AppCapabilityAccessStatus>,
    since: Instant,
}

/// Windows Graphics Capture of one display, optionally cut to a region.
pub struct WgcSource {
    // Field order is drop order: the session closes before the apartment is left.
    session: Session,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    pixel: Pixel,
    arrived: mpsc::Receiver<()>,
    closed: Arc<AtomicBool>,
    item_size: (u32, u32),
    output: IDXGIOutput,
    device_name: [u16; 32],
    crop: Option<(Crop, Vec<ID3D11Texture2D>, usize)>,
    frequency: i64,
    border: BorderOutcome,
    pending: Option<Pending>,
    hide_border: bool,
    stats: SourceStats,
    _thread: ThreadState,
}

impl WgcSource {
    /// Opens the source and starts capturing; the border answer is not waited for. The caller's
    /// thread joins the multithreaded apartment if it has none, for the life of the source.
    pub fn open(options: SourceOptions) -> Result<Self, SourceError> {
        let mut source = Self::prepare(options)?;
        source.start()?;
        Ok(source)
    }

    /// Allocates the capture session and device without capturing any frames.
    pub fn prepare(options: SourceOptions) -> Result<Self, SourceError> {
        Self::prepare_checked(options, |_| true)
    }

    /// Binds only if the caller recognizes the selected physical monitor.
    pub fn prepare_checked(
        options: SourceOptions,
        matches_monitor: impl Fn(windows::Win32::Graphics::Gdi::HMONITOR) -> bool,
    ) -> Result<Self, SourceError> {
        let thread = ThreadState::enter();
        pin_capture_runtime()?;
        let found = find_output(options.target)?;
        if !matches_monitor(found.monitor) {
            return Err(SourceError::GeometryChanged);
        }
        let crop = match options.target {
            Target::Display(_) => None,
            Target::Region(want) | Target::DisplayRegion { region: want, .. } => Some(
                plan_crop(found.bounds, want)
                    .ok_or_else(|| other("The region is outside the display"))?,
            ),
        };
        // SAFETY: The native interfaces are created and used by this source only.
        unsafe {
            let (device, context, winrt) = create_device(&found.adapter)?;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(stage("Capture factory"))?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(found.monitor)
                .map_err(stage("Capture display"))?;
            if !matches_monitor(found.monitor) {
                return Err(SourceError::GeometryChanged);
            }
            let size = item.Size().map_err(stage("Capture size"))?;
            if (size.Width, size.Height) != (found.bounds.w, found.bounds.h) {
                return Err(SourceError::GeometryChanged);
            }
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt,
                options.pixel.winrt(),
                3,
                size,
            )
            .map_err(stage("Frame pool"))?;
            let mut guard = Session::new(pool, item, options.pointer)?;
            let arrived = guard.watch_frames()?;
            let closed = Arc::new(AtomicBool::new(false));
            let flag = closed.clone();
            guard.tokens.1 = Some(
                guard
                    .item
                    .Closed(
                        &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
                            move |_, _| {
                                flag.store(true, Ordering::Release);
                                Ok(())
                            },
                        ),
                    )
                    .map_err(stage("Closed event"))?,
            );
            let crop = match crop {
                None => None,
                Some(plan) => {
                    let ring = (0..4)
                        .map(|_| crop_texture(&device, plan.width, plan.height, options.pixel))
                        .collect::<Result<Vec<_>, _>>()?;
                    Some((plan, ring, 0))
                }
            };
            let mut frequency = 0;
            QueryPerformanceFrequency(&mut frequency).map_err(stage("Counter frequency"))?;
            Ok(Self {
                session: guard,
                device,
                context,
                winrt,
                pixel: options.pixel,
                arrived,
                closed,
                item_size: (size.Width as u32, size.Height as u32),
                output: found.output,
                device_name: found.device_name,
                crop,
                frequency,
                border: BorderOutcome::default(),
                pending: None,
                hide_border: options.hide_border,
                stats: SourceStats::default(),
                _thread: thread,
            })
        }
    }

    /// Queries the original monitor through a fresh DXGI factory. The capture factory's
    /// output description can be stale after a display mode change.
    pub fn hdr_mode_probe(&self) -> impl Fn() -> Result<bool, SourceError> + Send + use<> {
        let device_name = self.device_name;
        move || {
            let found = find_matching_output(|_, candidate| i64::from(candidate == device_name))?
                .ok_or(SourceError::GeometryChanged)?;
            Ok(output_colour(&found.output)?.ColorSpace
                == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
        }
    }

    /// Reads the display's HDR mode and its HDR10 metadata in one query. Decisions that
    /// must agree with each other (what to record and what a later change is measured
    /// against) are taken from the same reading.
    pub fn hdr_snapshot(&self) -> Result<HdrSnapshot, SourceError> {
        let desc = output_colour(&self.output)?;
        Ok(HdrSnapshot {
            hdr_mode: desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            colour: hdr10_colour(&desc),
        })
    }

    /// Returns metadata for the display when Windows is outputting HDR10.
    pub fn hdr10_colour(&self) -> Result<Option<mdcap_mux::entry::ColourBoxes>, SourceError> {
        hdr10_colour(&output_colour(&self.output)?)
    }

    /// Opens admission to the prepared session. Call once on the opening thread.
    pub fn start(&mut self) -> Result<(), SourceError> {
        self.session
            .session
            .StartCapture()
            .map_err(stage("Start capture"))?;
        (self.border, self.pending) = request_border(self.hide_border);
        Ok(())
    }

    fn try_next(&self) -> Result<Option<Direct3D11CaptureFrame>, SourceError> {
        match self.session.pool.TryGetNextFrame() {
            Ok(frame) => Ok(Some(frame)),
            // WGC reports "no frame yet" as a null result with a success code.
            Err(e) if e.code().is_ok() => Ok(None),
            Err(e) => Err(stage("Read frame")(e)),
        }
    }

    fn check_alive(&self) -> Result<(), SourceError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(SourceError::ItemClosed);
        }
        // SAFETY: A plain query on the device this source owns.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            return Err(SourceError::DeviceLost);
        }
        Ok(())
    }
}

/// A D3D11 device on `adapter` (BGRA and video support, multithread protected) and its WinRT
/// wrapper for the frame pool.
pub(crate) fn create_device(
    adapter: &IDXGIAdapter1,
) -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice), SourceError> {
    // SAFETY: The native interfaces are created here and handed to the caller.
    unsafe {
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .map_err(stage("D3D11CreateDevice"))?;
        let (device, context) = dev
            .zip(ctx)
            .ok_or_else(|| other("D3D11 returned no device"))?;
        // The encoder and the capture thread share this device.
        let _ = device
            .cast::<ID3D11Multithread>()
            .map_err(stage("Multithread interface"))?
            .SetMultithreadProtected(true);
        let dx: IDXGIDevice = device.cast().map_err(stage("DXGI device"))?;
        let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)
            .and_then(|d| d.cast())
            .map_err(stage("WinRT device"))?;
        Ok((device, context, winrt))
    }
}

/// Asks for every composed picture. Without this WGC delivers at most about 60 pictures a
/// second, on a 144 Hz display every third composition: the pacer's 120 and display rates
/// would be out of reach, and a change could be stamped up to two refreshes after it was
/// shown, which counts against the 20 ms sound sync budget. The pacer applies the ceiling.
/// Builds before Windows 11 24H2 lack the setting and keep the default.
pub(crate) fn every_composition(session: &GraphicsCaptureSession) {
    if let Err(error) = session.SetMinUpdateInterval(TimeSpan { Duration: 0 }) {
        eprintln!(
            "record: requesting every WGC composition failed; system cadence retained: {error}"
        );
    }
}

/// Starts the borderless access request without waiting, when asked.
pub(crate) fn request_border(hide_border: bool) -> (BorderOutcome, Option<Pending>) {
    if hide_border {
        match GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless) {
            Ok(operation) => (
                BorderOutcome {
                    access: "pending".into(),
                    ..Default::default()
                },
                Some(Pending {
                    operation,
                    since: Instant::now(),
                }),
            ),
            Err(e) => (
                BorderOutcome {
                    access: format!("request failed: {e}"),
                    resolved: true,
                    ..Default::default()
                },
                None,
            ),
        }
    } else {
        (
            BorderOutcome {
                access: "not requested".into(),
                resolved: true,
                ..Default::default()
            },
            None,
        )
    }
}

/// Applies a grant or records the outcome while leaving the capture border on.
pub(crate) fn poll_border(
    pending: &mut Option<Pending>,
    border: &mut BorderOutcome,
    session: &GraphicsCaptureSession,
) {
    let Some(p) = pending.as_ref() else {
        return;
    };
    // WinRT AsyncStatus::Started is zero.
    if p.operation.Status().is_ok_and(|s| s.0 == 0) {
        if p.since.elapsed() > BORDER_TIMEOUT {
            let _ = p.operation.Cancel();
            border.access = "timed out".into();
            border.resolved = true;
            *pending = None;
        }
        return;
    }
    let answer = p.operation.GetResults();
    *pending = None;
    border.resolved = true;
    match answer {
        Ok(AppCapabilityAccessStatus::Allowed) => {
            border.access = "Allowed".into();
            match session.SetIsBorderRequired(false) {
                Ok(()) => border.border_off_accepted = true,
                Err(e) => border.detail = e.to_string(),
            }
        }
        Ok(AppCapabilityAccessStatus::DeniedByUser) => border.access = "DeniedByUser".into(),
        // Refusal, system policy and prompt-required answers leave the border on.
        Ok(other) => border.access = format!("{other:?}"),
        Err(e) => border.access = format!("request failed: {e}"),
    }
}

/// A texture the capture can be copied into.
pub(crate) fn crop_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    pixel: Pixel,
) -> Result<ID3D11Texture2D, SourceError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: pixel.dxgi(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let mut texture = None;
    // SAFETY: The descriptor is fully initialised and the device is live.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(stage("Crop texture"))?;
    texture.ok_or_else(|| other("No crop texture"))
}

pub(crate) fn one_pixel_box(x: u32, y: u32, w: u32, h: u32) -> D3D11_BOX {
    D3D11_BOX {
        left: x,
        top: y,
        front: 0,
        right: x + w,
        bottom: y + h,
        back: 1,
    }
}

impl CaptureSource for WgcSource {
    fn start(&mut self) -> Result<(), SourceError> {
        WgcSource::start(self)
    }

    fn refresh(&mut self) -> Result<(), SourceError> {
        self.check_alive()?;
        let refreshed =
            self.session
                .refresh(&self.winrt, self.pixel, self.item_size, &mut self.border);
        self.arrived = recheck_target(refreshed, || self.check_alive())?;
        Ok(())
    }

    fn check_target(&mut self) -> Result<(), SourceError> {
        self.check_alive()
    }

    fn device(&self) -> &ID3D11Device {
        &self.device
    }

    fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    fn size(&self) -> (u32, u32) {
        self.crop
            .as_ref()
            .map_or(self.item_size, |(plan, _, _)| (plan.width, plan.height))
    }

    fn visible_size(&self) -> (u32, u32) {
        self.crop.as_ref().map_or(self.item_size, |(plan, _, _)| {
            (plan.visible_w, plan.visible_h)
        })
    }

    fn border(&self) -> &BorderOutcome {
        &self.border
    }

    fn stats(&self) -> SourceStats {
        self.stats
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame<'_>>, SourceError> {
        poll_border(&mut self.pending, &mut self.border, &self.session.session);
        self.check_alive()?;
        let deadline = Instant::now() + timeout;
        // A wake token can be stale (its frame was taken earlier), so wait until a frame is
        // really in the pool or the deadline passes.
        let frame = loop {
            if let Some(frame) = self.try_next()? {
                break frame;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.stats.timeouts += 1;
                self.check_alive()?;
                return Ok(None);
            }
            let _ = self.arrived.recv_timeout(left);
        };
        // A frame already waiting behind this one means the consumer was late.
        if let Some(more) = self.try_next()? {
            // Take the newest and hand back the older one's slot at once.
            self.stats.queued_behind += 1;
            let discarded_qpc = self.frame_qpc(&frame)?;
            let _ = frame.Close();
            return self.finish(more, Some(discarded_qpc));
        }
        self.finish(frame, None)
    }
}

impl WgcSource {
    fn frame_qpc(&self, frame: &Direct3D11CaptureFrame) -> Result<i64, SourceError> {
        Ok(qpc_ticks(
            frame
                .SystemRelativeTime()
                .map_err(stage("Frame time"))?
                .Duration,
            self.frequency,
        ))
    }

    fn finish(
        &mut self,
        frame: Direct3D11CaptureFrame,
        discarded_qpc: Option<i64>,
    ) -> Result<Option<Frame<'_>>, SourceError> {
        let content = frame.ContentSize().map_err(stage("Frame size"))?;
        if (content.Width as u32, content.Height as u32) != self.item_size {
            return Err(SourceError::GeometryChanged);
        }
        let qpc = self.frame_qpc(&frame)?;
        let access: IDirect3DDxgiInterfaceAccess = frame
            .Surface()
            .and_then(|s| s.cast())
            .map_err(stage("Frame surface"))?;
        // SAFETY: The frame owns the surface; it is read here or kept leased in the result.
        let whole: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(stage("Texture"))?;
        self.stats.frames += 1;
        let Some((plan, ring, next)) = self.crop.as_mut() else {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: Reads the description of a live texture.
            unsafe { whole.GetDesc(&mut desc) };
            return Ok(Some(Frame {
                texture: whole,
                width: desc.Width,
                height: desc.Height,
                visible_width: desc.Width,
                visible_height: desc.Height,
                format: desc.Format,
                qpc,
                discarded_qpc,
                _lease: Some(frame),
                _source: PhantomData,
            }));
        };
        let out = ring[*next % ring.len()].clone();
        *next += 1;
        let src = one_pixel_box(
            plan.src.x as u32,
            plan.src.y as u32,
            plan.src.w as u32,
            plan.src.h as u32,
        );
        // SAFETY: All textures belong to this device; the boxes are inside their textures. The
        // repeated edge is copied from the output itself, from a row or column already written.
        unsafe {
            self.context
                .CopySubresourceRegion(&out, 0, 0, 0, 0, &whole, 0, Some(&src));
            let (w, h) = (plan.src.w as u32, plan.src.h as u32);
            if plan.repeat_x() {
                let col = one_pixel_box(w - 1, 0, 1, h);
                self.context
                    .CopySubresourceRegion(&out, 0, w, 0, 0, &out, 0, Some(&col));
            }
            if plan.repeat_y() {
                let row = one_pixel_box(0, h - 1, plan.width, 1);
                self.context
                    .CopySubresourceRegion(&out, 0, 0, h, 0, &out, 0, Some(&row));
            }
            // Submit the copy before the capture buffer goes back to the pool, so the next
            // picture cannot land in it first.
            self.context.Flush();
        }
        let _ = frame.Close();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Reads the description of a live texture.
        unsafe { out.GetDesc(&mut desc) };
        Ok(Some(Frame {
            texture: out,
            width: plan.width,
            height: plan.height,
            visible_width: plan.visible_w,
            visible_height: plan.visible_h,
            format: desc.Format,
            qpc,
            discarded_qpc,
            _lease: None,
            _source: PhantomData,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr10_metadata_uses_display_units_and_leaves_content_levels_unknown() {
        let mut desc = DXGI_OUTPUT_DESC1 {
            RedPrimary: [0.68, 0.32],
            GreenPrimary: [0.265, 0.69],
            BluePrimary: [0.15, 0.06],
            WhitePoint: [0.3127, 0.3290],
            MinLuminance: 0.005,
            MaxLuminance: 1_000.0,
            MaxFullFrameLuminance: 400.0,
            ..Default::default()
        };
        assert_eq!(hdr10_colour(&desc).unwrap(), None);
        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        let colour = hdr10_colour(&desc).unwrap().unwrap();
        let display = colour.mastering.unwrap();
        assert_eq!(
            display.primaries,
            [(13_250, 34_500), (7_500, 3_000), (34_000, 16_000)]
        );
        assert_eq!(display.white_point, (15_635, 16_450));
        assert_eq!(
            (display.min_luminance, display.max_luminance),
            (50, 10_000_000)
        );
        let light = colour.light.unwrap();
        assert_eq!((light.max_content, light.max_frame_average), (0, 0));
        desc.MaxLuminance = f32::NAN;
        assert!(hdr10_colour(&desc).is_err());
    }

    #[test]
    fn refresh_error_reports_target_closure_when_liveness_changed() {
        let error = recheck_target::<()>(Err(other("replacement pool failed")), || {
            Err(SourceError::ItemClosed)
        });
        assert!(matches!(error, Err(SourceError::ItemClosed)));
        let error = recheck_target::<()>(Err(other("replacement pool failed")), || Ok(()));
        assert_eq!(error.unwrap_err().to_string(), "replacement pool failed");
    }

    #[test]
    fn crop_is_display_local_and_clamped() {
        let display = Rect::new(-1920, 0, 1920, 1080);
        // Odd both ways with a real pixel to the right and below: the box widens, no repeat.
        let c = plan_crop(display, Rect::new(-1000, 101, 301, 201)).unwrap();
        assert_eq!(c.src, Rect::new(920, 101, 302, 202));
        assert_eq!((c.width, c.height), (302, 202));
        assert_eq!((c.visible_w, c.visible_h), (301, 201));
        assert!(!c.repeat_x() && !c.repeat_y());
        // Hanging off the left edge: clamped, even already.
        let c = plan_crop(display, Rect::new(-2000, 10, 100, 100)).unwrap();
        assert_eq!(c.src, Rect::new(0, 10, 20, 100));
        assert_eq!((c.width, c.height), (20, 100));
        // Elsewhere: nothing.
        assert!(plan_crop(display, Rect::new(0, 0, 100, 100)).is_none());
    }

    #[test]
    fn odd_size_at_the_display_edge_repeats_the_edge_pixel() {
        let display = Rect::new(0, 0, 1920, 1080);
        // Touching the right and bottom edges with odd sizes: no real pixel to add.
        let c = plan_crop(display, Rect::new(1919 - 10, 1079 - 4, 11, 5)).unwrap();
        assert_eq!(c.src, Rect::new(1909, 1075, 11, 5));
        assert_eq!((c.width, c.height), (12, 6));
        assert_eq!((c.visible_w, c.visible_h), (11, 5));
        assert!(c.repeat_x() && c.repeat_y());
        // Only the right edge touches: widen below, repeat to the side.
        let c = plan_crop(display, Rect::new(1909, 100, 11, 5)).unwrap();
        assert_eq!(c.src, Rect::new(1909, 100, 11, 6));
        assert!(c.repeat_x() && !c.repeat_y());
        // The one-pixel display case.
        let c = plan_crop(Rect::new(0, 0, 1, 1), Rect::new(0, 0, 1, 1)).unwrap();
        assert_eq!((c.width, c.height, c.src.w, c.src.h), (2, 2, 1, 1));
    }

    #[test]
    fn qpc_conversion_scales_by_the_counter_frequency() {
        assert_eq!(qpc_ticks(10_000_000, 10_000_000), 10_000_000);
        assert_eq!(qpc_ticks(10_000_000, 48_000), 48_000);
        assert_eq!(qpc_ticks(5, 1_000_000_000), 500);
        assert_eq!(qpc_ticks(i64::MAX / 2, 10_000_000), i64::MAX / 2);
    }
}
