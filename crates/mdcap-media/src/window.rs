//! Following one window with the Windows Graphics Capture window item: moves, cover, resize
//! into a fixed canvas, and the minimized and closed events.
//!
//! The window item follows the window by itself: moves and windows on top of it do not change
//! the pictures (the compositor hands over the window's own content). What this module adds:
//!
//! - **Identity.** The source is opened for a window handle together with the process that owned
//!   it when it was picked. A handle that is gone, or that now belongs to another process (a
//!   reused handle), is refused at open and ends the capture as closed later.
//! - **Fixed canvas.** The coded size is fixed at open: the window's content size, rounded up to
//!   even. When the window is resized, its content is fitted into the canvas keeping its aspect:
//!   scaled down when it is larger in either direction, centered, with black
//!   bars. The D3D11 video processor is sized to window content. If it refuses a resize,
//!   the recorder holds the last good picture until a complete fit is available. The
//!   `open` API permits an unscaled, centered crop as a fallback.
//!   The frame pool starts with room for the initial monitor and window. A larger frame
//!   is discarded and the existing pool is recreated before accepting a replacement.
//!   WGC may not send a replacement until the window updates again; until then no frame is returned.
//! - **Minimized and closed.** A minimized, hidden, or cloaked window delivers no pictures; the source reports
//!   [`WindowEvent::Minimized`] once (and [`WindowEvent::Restored`] when it comes back) for the
//!   recorder to map to `Reason::TargetMinimized` (auto-pause). A closed window ends
//!   [`CaptureSource::next_frame`] with [`SourceError::ItemClosed`], which maps to
//!   `Reason::TargetClosed` (stop, keep the prefix). See [`reason_for_error`].
//!
//! Frame lifetime is as in `source`: every picture is copied into a ring of canvas textures, the
//! copy is submitted (`Flush`) before the capture buffer goes back to the pool, and a [`Frame`]
//! borrows the source until it is dropped.

use crate::source::{
    BorderOutcome, CaptureSource, Frame, Pending, Pixel, Session, SourceError, SourceStats, Target,
    ThreadState, create_device, crop_texture, find_output, one_pixel_box, other,
    pin_capture_runtime, poll_border, qpc_ticks, recheck_target, request_border, stage,
};
use mdcap_model::{geom::Rect, recording::Reason};
use std::{
    marker::PhantomData,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem},
        DirectX::Direct3D11::IDirect3DDevice,
        SizeInt32,
    },
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::{
            Direct3D11::{
                D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION, D3D11_TEXTURE2D_DESC,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
                D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
                D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
                ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D, ID3D11VideoContext,
                ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
                ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
            },
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Dxgi::Common::DXGI_RATIONAL,
        },
        System::{
            Performance::QueryPerformanceFrequency,
            WinRT::{
                Direct3D11::IDirect3DDxgiInterfaceAccess,
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
        UI::WindowsAndMessaging::{
            GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        },
    },
    core::{IInspectable, Interface, factory},
};

/// How a window source is opened.
#[derive(Clone, Copy, Debug)]
pub struct WindowOptions {
    /// The window to follow.
    pub hwnd: HWND,
    /// The process that owned the window when it was picked; a different owner means the handle
    /// was reused and the window is treated as gone.
    pub pid: u32,
    /// Whether the mouse pointer is composited into the frames.
    pub pointer: bool,
    /// The delivered pixel format.
    pub pixel: Pixel,
    /// Whether to ask for the yellow capture border to be dropped.
    pub hide_border: bool,
}

/// A change of the followed window the recorder acts on. Edge triggered: each is reported once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowEvent {
    /// The window is minimized, hidden, or cloaked; no pictures come until it is restored.
    Minimized,
    /// The window is visible, uncloaked, and no longer minimized.
    Restored,
}

impl WindowEvent {
    /// The worker-requested transition this event asks for, if any (restore needs an explicit
    /// user resume, so it asks for nothing).
    pub fn reason(self) -> Option<Reason> {
        match self {
            Self::Minimized => Some(Reason::TargetMinimized),
            Self::Restored => None,
        }
    }
}

/// The recorder notice associated with an unavailable window.
pub fn reason_for_error(error: &SourceError) -> Option<Reason> {
    match error {
        SourceError::ItemClosed => Some(Reason::TargetClosed),
        SourceError::WindowUnavailable => Some(Reason::TargetMinimized),
        _ => None,
    }
}

/// Where the content goes in the canvas, and which part of it: the content of `content` size
/// fitted into `canvas`, keeping its aspect, scaled down only, centered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    /// The part of the content used (all of it, unless the unscaled fallback crops).
    pub src: Rect,
    /// Where it lands in the canvas.
    pub dst: Rect,
}

impl Fit {
    /// Whether the content is copied pixel for pixel.
    pub fn unscaled(&self) -> bool {
        (self.src.w, self.src.h) == (self.dst.w, self.dst.h)
    }

    /// Whether the canvas is fully covered (no bars to clear).
    pub fn covers(&self, canvas: (u32, u32)) -> bool {
        self.dst == Rect::new(0, 0, canvas.0 as i32, canvas.1 as i32)
    }
}

/// The aspect-preserving fit, centered and rounded to the chroma grid where there are bars.
/// An axis with bars uses at least two pixels, even for a one-pixel source.
pub fn plan_fit(canvas: (u32, u32), content: (u32, u32)) -> Fit {
    let (cw, ch) = (i64::from(canvas.0.max(1)), i64::from(canvas.1.max(1)));
    let (w, h) = (i64::from(content.0.max(1)), i64::from(content.1.max(1)));
    let (dw, dh) = if w <= cw && h <= ch {
        (w, h)
    } else if w * ch >= h * cw {
        // Wider than the canvas: the width fills.
        (cw, (h * cw / w).max(1))
    } else {
        ((w * ch / h).max(1), ch)
    };
    // Keep a full axis exact, including the original odd visible edge. Where there
    // are bars, align both edges to the chroma grid. Allow a 2-pixel minimum fit.
    let align = |len: i64, canvas: i64| {
        if len == canvas {
            (0, len)
        } else {
            let len = (len & !1).max(2);
            (((canvas - len + 1) / 4) * 2, len)
        }
    };
    let (x, dw) = align(dw, cw);
    let (y, dh) = align(dh, ch);
    Fit {
        src: Rect::new(0, 0, w as i32, h as i32),
        dst: Rect::new(x as i32, y as i32, dw as i32, dh as i32),
    }
}

/// The unscaled fallback: pixel for pixel, centered, cropped round the center when larger.
pub fn plan_fit_unscaled(canvas: (u32, u32), content: (u32, u32)) -> Fit {
    let axis = |c: u32, n: u32| {
        let (c, n) = (i64::from(c.max(1)), i64::from(n.max(1)));
        let len = c.min(n);
        // (source offset, destination offset, length)
        (((n - len) / 2) as i32, ((c - len) / 2) as i32, len as i32)
    };
    let (sx, dx, w) = axis(canvas.0, content.0);
    let (sy, dy, h) = axis(canvas.1, content.1);
    Fit {
        src: Rect::new(sx, sy, w, h),
        dst: Rect::new(dx, dy, w, h),
    }
}

fn even(n: u32) -> u32 {
    (n.max(1) + 1) & !1
}

fn canvas_size(visible: (u32, u32)) -> Result<(u32, u32), SourceError> {
    pool_capacity((0, 0), visible)?;
    pool_capacity((0, 0), (even(visible.0), even(visible.1)))
}

/// Grow each axis to fit the content, subject to the D3D11 texture limit.
fn pool_capacity(current: (u32, u32), content: (u32, u32)) -> Result<(u32, u32), SourceError> {
    let limit = D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION;
    if content.0 == 0 || content.1 == 0 || content.0 > limit || content.1 > limit {
        return Err(SourceError::GeometryChanged);
    }
    const MAX_PIXELS: u64 = 32 * 1024 * 1024;
    let area = |(w, h)| u64::from(w) * u64::from(h);
    if area(content) > MAX_PIXELS {
        return Err(SourceError::GeometryChanged);
    }
    let capacity = (
        current.0.min(limit).max(content.0),
        current.1.min(limit).max(content.1),
    );
    Ok(if area(capacity) > MAX_PIXELS {
        content
    } else {
        capacity
    })
}

/// Whether `hwnd` is still the window that was picked.
fn same_window(hwnd: HWND, pid: u32) -> bool {
    // SAFETY: Plain queries on a handle that may be stale; both tolerate that.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut owner));
        owner == pid
    }
}

fn is_minimized(hwnd: HWND) -> bool {
    // SAFETY: Plain queries; on DWM failure retain the visibility and iconic results.
    unsafe {
        let mut cloaked = 0u32;
        let result = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        unavailable(
            IsIconic(hwnd).as_bool(),
            IsWindowVisible(hwnd).as_bool(),
            result.is_ok() && cloaked != 0,
        )
    }
}

fn unavailable(iconic: bool, visible: bool, cloaked: bool) -> bool {
    iconic || !visible || cloaked
}

fn check_scaling_pixel(pixel: Pixel) -> Result<(), SourceError> {
    if matches!(pixel, Pixel::Fp16) {
        Err(SourceError::Fp16ScalingUnsupported)
    } else {
        Ok(())
    }
}

/// The video processor and upload texture for its largest supported content rectangle.
struct Scaler {
    size: (u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    /// One output view per ring texture.
    outputs: Vec<ID3D11VideoProcessorOutputView>,
}

/// A capture item bound to a particular window lifetime before recording starts.
pub struct WindowItem {
    item: GraphicsCaptureItem,
    closed: Arc<WindowClosed>,
    token: i64,
    hwnd: HWND,
    pid: u32,
    _thread: ThreadState,
}

#[derive(Default)]
struct WindowClosed {
    closed: AtomicBool,
    wake: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl WindowClosed {
    fn signal(&self) {
        self.closed.store(true, Ordering::Release);
        let wake = self.wake.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(wake) = wake {
            wake();
        }
    }

    fn subscribe(&self, wake: impl FnOnce() + Send + 'static) {
        let mut slot = self.wake.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Acquire) {
            drop(slot);
            wake();
        } else {
            *slot = Some(Box::new(wake));
        }
    }
}

impl WindowItem {
    pub fn bind(hwnd: HWND, pid: u32) -> Result<Self, SourceError> {
        let thread = ThreadState::enter();
        pin_capture_runtime()?;
        if !same_window(hwnd, pid) {
            return Err(SourceError::ItemClosed);
        }
        let capture = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(stage("Capture factory"))?;
        // SAFETY: The HWND is passed by value and WGC validates it.
        let item: GraphicsCaptureItem =
            unsafe { capture.CreateForWindow(hwnd) }.map_err(|error| {
                if same_window(hwnd, pid) {
                    stage("Capture window")(error)
                } else {
                    SourceError::ItemClosed
                }
            })?;
        let closed = Arc::new(WindowClosed::default());
        let flag = Arc::clone(&closed);
        let token = item
            .Closed(
                &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                    flag.signal();
                    Ok(())
                }),
            )
            .map_err(stage("Window identity event"))?;
        Ok(Self {
            item,
            closed,
            token,
            hwnd,
            pid,
            _thread: thread,
        })
    }

    pub fn size(&self) -> Result<(u32, u32), SourceError> {
        self.check_alive()?;
        let size = self.item.Size().map_err(stage("Capture size"))?;
        Ok((size.Width.max(1) as u32, size.Height.max(1) as u32))
    }

    fn check_alive(&self) -> Result<(), SourceError> {
        if self.closed.closed.load(Ordering::Acquire) || !same_window(self.hwnd, self.pid) {
            return Err(SourceError::ItemClosed);
        }
        Ok(())
    }

    /// Wakes the owner when WGC retires this bound item, even without a capture session.
    pub fn wake_on_close(&self, wake: impl FnOnce() + Send + 'static) {
        self.closed.subscribe(wake);
    }

    /// Snapshot used at Accept and before an explicit resume.
    pub fn check_available(&self) -> Result<(), SourceError> {
        self.check_alive()?;
        let minimized = is_minimized(self.hwnd);
        self.check_alive()?;
        if minimized {
            Err(SourceError::WindowUnavailable)
        } else {
            Ok(())
        }
    }
}

impl Drop for WindowItem {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.token);
    }
}

/// Windows Graphics Capture of one window into a fixed canvas.
pub struct WindowSource {
    // Field order is drop order: the session closes before the apartment is left.
    session: Session,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    pool_size: (u32, u32),
    initial_display: Rect,
    arrived: mpsc::Receiver<()>,
    closed: Arc<WindowClosed>,
    hwnd: HWND,
    pid: u32,
    pixel: Pixel,
    canvas: (u32, u32),
    visible: (u32, u32),
    ring: Vec<(ID3D11Texture2D, ID3D11RenderTargetView)>,
    next: usize,
    scaler: Option<Scaler>,
    scaler_input: Option<((u32, u32), ID3D11Texture2D)>,
    scale_retry: ScaleRetry,
    padding: (Option<ID3D11Texture2D>, Option<ID3D11Texture2D>),
    lost_frames: Vec<i64>,
    /// Whether the most recent scaling attempt failed.
    scaler_failed: bool,
    scaling_error: Option<SourceError>,
    allow_crop: bool,
    minimized: bool,
    started: bool,
    event: Option<WindowEvent>,
    frequency: i64,
    border: BorderOutcome,
    pending: Option<Pending>,
    hide_border: bool,
    stats: SourceStats,
    _thread: ThreadState,
}

impl WindowSource {
    /// Opens the source for a window and starts capturing. The window must exist, belong to
    /// `pid`, and not be minimized. The canvas is its content size rounded up to even; the
    /// visible size is the content size. Nothing is activated or brought to the front.
    pub fn open(options: WindowOptions) -> Result<Self, SourceError> {
        let mut source = Self::prepare(options)?;
        source.allow_crop = true;
        source.start()?;
        Ok(source)
    }

    /// Prepares a recording source without admitting frames. If scaling fails, skips the frame
    /// so the recorder can hold the last good picture.
    pub fn prepare(options: WindowOptions) -> Result<Self, SourceError> {
        let bound = WindowItem::bind(options.hwnd, options.pid)?;
        Self::prepare_bound(options, &bound)
    }

    /// Sets up the session on a window item already bound on this thread.
    pub fn prepare_bound(options: WindowOptions, bound: &WindowItem) -> Result<Self, SourceError> {
        Self::prepare_bound_on_canvas(options, bound, None)
    }

    /// Uses the visible canvas reserved at Accept if capture setup was deferred.
    pub fn prepare_bound_on_canvas(
        options: WindowOptions,
        bound: &WindowItem,
        visible: Option<(u32, u32)>,
    ) -> Result<Self, SourceError> {
        if bound.hwnd != options.hwnd || bound.pid != options.pid {
            return Err(SourceError::ItemClosed);
        }
        bound.check_available()?;
        let result = Self::prepare_available(options, bound, visible);
        bound.check_available()?;
        result
    }

    fn prepare_available(
        options: WindowOptions,
        bound: &WindowItem,
        visible: Option<(u32, u32)>,
    ) -> Result<Self, SourceError> {
        if let Some(visible) = visible {
            canvas_size(visible)?;
        }
        let thread = ThreadState::enter();
        pin_capture_runtime()?;
        let mut r = RECT::default();
        // SAFETY: A plain query.
        unsafe { GetWindowRect(options.hwnd, &mut r) }.map_err(stage("Window bounds"))?;
        // The device goes on the adapter of the display the window overlaps most.
        let found = find_output(Target::Region(Rect::new(
            r.left,
            r.top,
            (r.right - r.left).max(1),
            (r.bottom - r.top).max(1),
        )))?;
        let (device, context, winrt) = create_device(&found.adapter)?;
        // SAFETY: The native interfaces are created and used by this source only.
        unsafe {
            let item = bound.item.clone();
            let size = item.Size().map_err(stage("Capture size"))?;
            if size.Width <= 0 || size.Height <= 0 {
                return Err(other("The window has no content"));
            }
            // Leave 64 physical pixels per side for invisible maximized-window borders.
            let monitor = (found.bounds.w as u32 + 128, found.bounds.h as u32 + 128);
            let pool_size = pool_capacity(monitor, (size.Width as u32, size.Height as u32))?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt,
                options.pixel.winrt(),
                3,
                SizeInt32 {
                    Width: pool_size.0 as i32,
                    Height: pool_size.1 as i32,
                },
            )
            .map_err(stage("Frame pool"))?;
            let mut guard = Session::new(pool, item, options.pointer)?;
            let arrived = guard.watch_frames()?;
            let closed = Arc::clone(&bound.closed);
            let flag = Arc::clone(&closed);
            guard.tokens.1 = Some(
                guard
                    .item
                    .Closed(
                        &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
                            move |_, _| {
                                flag.signal();
                                Ok(())
                            },
                        ),
                    )
                    .map_err(stage("Closed event"))?,
            );
            let visible = visible.unwrap_or((size.Width as u32, size.Height as u32));
            let canvas = canvas_size(visible)?;
            let ring = (0..4)
                .map(|_| {
                    let texture = crop_texture(&device, canvas.0, canvas.1, options.pixel)?;
                    let mut view = None;
                    device
                        .CreateRenderTargetView(&texture, None, Some(&mut view))
                        .map_err(stage("Canvas view"))?;
                    Ok((texture, view.ok_or_else(|| other("No canvas view"))?))
                })
                .collect::<Result<Vec<_>, SourceError>>()?;
            let mut frequency = 0;
            QueryPerformanceFrequency(&mut frequency).map_err(stage("Counter frequency"))?;
            Ok(Self {
                session: guard,
                device: device.clone(),
                context,
                winrt,
                pool_size,
                initial_display: found.bounds,
                arrived,
                closed,
                hwnd: options.hwnd,
                pid: options.pid,
                pixel: options.pixel,
                canvas,
                visible,
                ring,
                next: 0,
                scaler: None,
                scaler_input: None,
                scale_retry: ScaleRetry::default(),
                padding: (
                    (visible.0 != canvas.0)
                        .then(|| crop_texture(&device, 1, visible.1, options.pixel))
                        .transpose()?,
                    (visible.1 != canvas.1)
                        .then(|| crop_texture(&device, canvas.0, 1, options.pixel))
                        .transpose()?,
                ),
                lost_frames: Vec::new(),
                scaler_failed: false,
                scaling_error: None,
                allow_crop: false,
                minimized: false,
                started: false,
                event: None,
                frequency,
                border: BorderOutcome::default(),
                pending: None,
                hide_border: options.hide_border,
                stats: SourceStats::default(),
                _thread: thread,
            })
        }
    }

    /// The display used to choose the capture adapter during preparation.
    pub fn initial_display(&self) -> Rect {
        self.initial_display
    }

    /// The latest window availability change since the last call.
    pub fn take_event(&mut self) -> Option<WindowEvent> {
        self.event.take()
    }

    /// Whether the window is minimized now (as last seen by [`CaptureSource::next_frame`]).
    pub fn is_minimized(&self) -> bool {
        self.minimized
    }

    /// Whether the last resize picture could not be fitted by the video processor.
    pub fn scaling_unavailable(&self) -> bool {
        self.scaler_failed
    }

    /// The most recent scaling failure, if any, since the last successful scaling attempt.
    pub fn scaling_error(&self) -> Option<&SourceError> {
        self.scaling_error.as_ref()
    }

    fn check_alive(&mut self) -> Result<(), SourceError> {
        if self.is_closed() {
            return Err(SourceError::ItemClosed);
        }
        // SAFETY: A plain query on the device this source owns.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            return Err(SourceError::DeviceLost);
        }
        let now = is_minimized(self.hwnd);
        if now != self.minimized {
            self.minimized = now;
            self.event = Some(if now {
                WindowEvent::Minimized
            } else {
                WindowEvent::Restored
            });
        }
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.closed.closed.load(Ordering::Acquire) || !same_window(self.hwnd, self.pid)
    }

    fn require_available(&mut self) -> Result<(), SourceError> {
        self.check_alive()?;
        if self.minimized {
            Err(SourceError::WindowUnavailable)
        } else {
            Ok(())
        }
    }

    fn try_next(&self) -> Result<Option<Direct3D11CaptureFrame>, SourceError> {
        match self.session.pool.TryGetNextFrame() {
            Ok(frame) => Ok(Some(frame)),
            // WGC reports "no frame yet" as a null result with a success code.
            Err(e) if e.code().is_ok() => Ok(None),
            Err(_) if self.is_closed() => Err(SourceError::ItemClosed),
            Err(e) => Err(stage("Read frame")(e)),
        }
    }

    fn build_scaler(&self, size: (u32, u32)) -> Result<Scaler, SourceError> {
        check_scaling_pixel(self.pixel)?;
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: size.0,
            InputHeight: size.1,
            OutputFrameRate: rate,
            OutputWidth: self.canvas.0,
            OutputHeight: self.canvas.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let vd: ID3D11VideoDevice = self.device.cast().map_err(stage("Video device"))?;
        // SAFETY: Descriptors are fully initialised; all resources belong to this device.
        unsafe {
            let enumerator = vd
                .CreateVideoProcessorEnumerator(&desc)
                .map_err(stage("Video processor enumerator"))?;
            let processor = vd
                .CreateVideoProcessor(&enumerator, 0)
                .map_err(stage("Video processor"))?;
            let input = match &self.scaler_input {
                Some((cached_size, input)) if *cached_size == size => input.clone(),
                _ => crop_texture(&self.device, size.0, size.1, self.pixel)?,
            };
            let mut iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            iv_desc.Anonymous.Texture2D.MipSlice = 0;
            let mut input_view = None;
            vd.CreateVideoProcessorInputView(&input, &enumerator, &iv_desc, Some(&mut input_view))
                .map_err(stage("Video input view"))?;
            let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let outputs = self
                .ring
                .iter()
                .map(|(texture, _)| {
                    let mut view = None;
                    vd.CreateVideoProcessorOutputView(
                        texture,
                        &enumerator,
                        &ov_desc,
                        Some(&mut view),
                    )
                    .map_err(stage("Video output view"))?;
                    view.ok_or_else(|| other("No video output view"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Scaler {
                size,
                enumerator,
                processor,
                input,
                input_view: input_view.ok_or_else(|| other("No video input view"))?,
                outputs,
            })
        }
    }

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
        used: (u32, u32),
        discarded_qpc: Option<i64>,
    ) -> Result<Option<Frame<'_>>, SourceError> {
        let qpc = self.frame_qpc(&frame)?;
        let access: IDirect3DDxgiInterfaceAccess = frame
            .Surface()
            .and_then(|s| s.cast())
            .map_err(stage("Frame surface"))?;
        // SAFETY: The frame owns the surface; it is only read here, before the frame is closed.
        let whole: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(stage("Texture"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Reads the description of a live texture.
        unsafe { whole.GetDesc(&mut desc) };
        // A stale texture can still arrive after pool recreation. Wait for a fresh frame.
        if used.0 > desc.Width || used.1 > desc.Height {
            self.note_loss(qpc, discarded_qpc);
            let _ = frame.Close();
            return Ok(None);
        }
        let slot = self.next % self.ring.len();
        self.next += 1;
        let drawn = self.draw(&whole, used, slot);
        let _ = frame.Close();
        if !drawn {
            self.note_loss(qpc, discarded_qpc);
            return Ok(None);
        }
        self.stats.frames += 1;
        let (texture, _) = &self.ring[slot];
        let mut out = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Reads the description of a live texture.
        unsafe { texture.GetDesc(&mut out) };
        Ok(Some(Frame {
            texture: texture.clone(),
            width: self.canvas.0,
            height: self.canvas.1,
            visible_width: self.visible.0,
            visible_height: self.visible.1,
            format: out.Format,
            qpc,
            discarded_qpc,
            _lease: None,
            _source: PhantomData,
        }))
    }

    fn note_loss(&mut self, qpc: i64, discarded: Option<i64>) {
        self.lost_frames.extend(discarded);
        self.lost_frames.push(qpc);
    }

    fn scale(
        &mut self,
        whole: &ID3D11Texture2D,
        used: (u32, u32),
        slot: usize,
        fit: Fit,
    ) -> Result<(), SourceError> {
        let previous = self.scaler.as_ref().map_or((0, 0), |s| s.size);
        let replacement = if used.0 > previous.0 || used.1 > previous.1 {
            Some(self.build_scaler(pool_capacity(previous, used)?)?)
        } else {
            None
        };
        let scaler = replacement
            .as_ref()
            .or(self.scaler.as_ref())
            .expect("scaler for nonempty content");
        let src = one_pixel_box(0, 0, used.0, used.1);
        // SAFETY: Both textures belong to this device and cover the source rectangle.
        let result = unsafe {
            self.context
                .CopySubresourceRegion(&scaler.input, 0, 0, 0, 0, whole, 0, Some(&src));
            blit(&self.context, scaler, slot, fit, self.canvas)
        };
        if result.is_ok() {
            if replacement.is_some() {
                self.scaler = replacement;
            }
            self.scaler_input = None;
        } else if let Some(failed) = replacement.or_else(|| self.scaler.take()) {
            self.scaler_input = Some((failed.size, failed.input));
        }
        result
    }

    /// Fits a complete picture into a ring slot and reports whether it can be delivered.
    fn draw(&mut self, whole: &ID3D11Texture2D, used: (u32, u32), slot: usize) -> bool {
        let canvas = self.canvas;
        // Fit within the visible region; encoder padding is filled from its last row/column.
        let scaled = plan_fit(self.visible, used);
        let mut scaled_ok = false;
        if !scaled.unscaled() {
            // A repeatedly refused size should not rebuild the processor on every frame.
            if self.scale_retry.ready(Instant::now()) {
                match self.scale(whole, used, slot, scaled) {
                    Ok(()) => scaled_ok = true,
                    Err(error) => {
                        self.scale_retry.failed(Instant::now());
                        self.scaling_error = Some(error);
                    }
                }
            }
            if !scaled_ok {
                self.scaler_failed = true;
                self.stats.scaling_failures += 1;
                if !self.allow_crop {
                    // A failed blit may still have queued a copy from the capture buffer.
                    unsafe { self.context.Flush() };
                    return false;
                }
            }
        }
        if scaled.unscaled() || scaled_ok {
            self.scale_retry = ScaleRetry::default();
            self.scaler_input = None;
            self.scaler_failed = false;
            self.scaling_error = None;
        }
        let context = self.context.clone();
        let (out, rtv) = self.ring[slot].clone();
        // SAFETY: All textures belong to this device and every box lies inside its texture.
        unsafe {
            if !scaled_ok {
                let fit = if scaled.unscaled() {
                    scaled
                } else {
                    plan_fit_unscaled(self.visible, used)
                };
                if !fit.covers(canvas) {
                    context.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
                }
                let src = one_pixel_box(
                    fit.src.x as u32,
                    fit.src.y as u32,
                    fit.src.w as u32,
                    fit.src.h as u32,
                );
                context.CopySubresourceRegion(
                    &out,
                    0,
                    fit.dst.x as u32,
                    fit.dst.y as u32,
                    0,
                    whole,
                    0,
                    Some(&src),
                );
            }
            if let Some(scratch) = &self.padding.0 {
                let col = one_pixel_box(self.visible.0 - 1, 0, 1, self.visible.1);
                context.CopySubresourceRegion(scratch, 0, 0, 0, 0, &out, 0, Some(&col));
                context.CopySubresourceRegion(&out, 0, self.visible.0, 0, 0, scratch, 0, None);
            }
            if let Some(scratch) = &self.padding.1 {
                let row = one_pixel_box(0, self.visible.1 - 1, canvas.0, 1);
                context.CopySubresourceRegion(scratch, 0, 0, 0, 0, &out, 0, Some(&row));
                context.CopySubresourceRegion(&out, 0, 0, self.visible.1, 0, scratch, 0, None);
            }
            // Submit the copy before the capture buffer goes back to the pool.
            context.Flush();
        }
        true
    }
}

#[derive(Default)]
struct ScaleRetry(Option<(Instant, Duration)>);

impl ScaleRetry {
    fn ready(&self, now: Instant) -> bool {
        self.0.is_none_or(|(due, _)| now >= due)
    }

    fn failed(&mut self, now: Instant) {
        let wait = self.0.map_or(Duration::from_millis(250), |(_, wait)| {
            (wait * 2).min(Duration::from_secs(4))
        });
        self.0 = Some((now + wait, wait));
    }
}

/// Scales the scaler's input into ring slot `slot` with black bars.
///
/// # Safety
/// The scaler belongs to the context's device.
unsafe fn blit(
    context: &ID3D11DeviceContext,
    s: &Scaler,
    slot: usize,
    fit: Fit,
    canvas: (u32, u32),
) -> Result<(), SourceError> {
    let vc: ID3D11VideoContext = context.cast().map_err(stage("Video context"))?;
    let rect = |r: Rect| RECT {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    };
    let target = rect(Rect::new(0, 0, canvas.0 as i32, canvas.1 as i32));
    let src = rect(fit.src);
    let dst = rect(fit.dst);
    let black = windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_COLOR {
        Anonymous: windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_COLOR_0 {
            RGBA: windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_COLOR_RGBA {
                R: 0.0,
                G: 0.0,
                B: 0.0,
                A: 1.0,
            },
        },
    };
    let _ = &s.enumerator;
    // SAFETY: The caller guarantees the device; the rectangles are inside their textures.
    unsafe {
        // Full-range RGB, BT.709 matrix; RGB_Range and YCbCr_xvYCC are zero.
        let colorspace = windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: 1 << 2,
        };
        vc.VideoProcessorSetStreamAutoProcessingMode(&s.processor, 0, false);
        vc.VideoProcessorSetStreamColorSpace(&s.processor, 0, &colorspace);
        vc.VideoProcessorSetOutputColorSpace(&s.processor, &colorspace);
        vc.VideoProcessorSetOutputTargetRect(&s.processor, true, Some(&target));
        vc.VideoProcessorSetOutputBackgroundColor(&s.processor, false, &black);
        vc.VideoProcessorSetStreamFrameFormat(
            &s.processor,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        vc.VideoProcessorSetStreamSourceRect(&s.processor, 0, true, Some(&src));
        vc.VideoProcessorSetStreamDestRect(&s.processor, 0, true, Some(&dst));
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(s.input_view.clone())),
            ..Default::default()
        };
        let mut streams = [stream];
        let result = vc.VideoProcessorBlt(&s.processor, &s.outputs[slot], 0, &streams);
        std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
        result.map_err(stage("Video processor blit"))
    }
}

impl CaptureSource for WindowSource {
    fn start(&mut self) -> Result<(), SourceError> {
        if self.started {
            return self.refresh();
        }
        self.require_available()?;
        if let Err(error) = self.session.session.StartCapture() {
            self.require_available()?;
            return Err(stage("Start capture")(error));
        }
        self.started = true;
        self.require_available()?;
        (self.border, self.pending) = request_border(self.hide_border);
        Ok(())
    }

    fn refresh(&mut self) -> Result<(), SourceError> {
        self.require_available()?;
        let refreshed =
            self.session
                .refresh(&self.winrt, self.pixel, self.pool_size, &mut self.border);
        self.arrived = recheck_target(refreshed, || self.require_available())?;
        self.lost_frames.clear();
        self.require_available()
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
        self.canvas
    }

    fn visible_size(&self) -> (u32, u32) {
        self.visible
    }

    fn border(&self) -> &BorderOutcome {
        &self.border
    }

    fn stats(&self) -> SourceStats {
        self.stats
    }

    fn take_lost_frames(&mut self) -> Vec<i64> {
        std::mem::take(&mut self.lost_frames)
    }

    fn take_window_event(&mut self) -> Option<WindowEvent> {
        self.take_event()
            .or(self.minimized.then_some(WindowEvent::Minimized))
    }

    /// As for the display source; while the window is minimized no picture comes (`Ok(None)`)
    /// and [`WindowSource::take_event`] has the change. A closed window is
    /// [`SourceError::ItemClosed`].
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame<'_>>, SourceError> {
        poll_border(&mut self.pending, &mut self.border, &self.session.session);
        self.check_alive()?;
        let deadline = Instant::now() + timeout;
        loop {
            if !self.minimized
                && let Some(mut frame) = self.try_next()?
            {
                let discarded_qpc = if let Some(more) = self.try_next()? {
                    self.stats.queued_behind += 1;
                    let discarded = self.frame_qpc(&frame)?;
                    let _ = frame.Close();
                    frame = more;
                    Some(discarded)
                } else {
                    None
                };
                let size = match frame.ContentSize() {
                    Ok(size) => size,
                    Err(error) => {
                        self.check_alive()?;
                        return Err(stage("Frame size")(error));
                    }
                };
                let content = (size.Width.max(1) as u32, size.Height.max(1) as u32);
                if content.0 > self.pool_size.0 || content.1 > self.pool_size.1 {
                    self.note_loss(self.frame_qpc(&frame)?, discarded_qpc);
                    let _ = frame.Close();
                    let Ok(new_size) = pool_capacity(self.pool_size, content) else {
                        return Ok(None);
                    };
                    for _ in 0..3 {
                        let Some(old) = self.try_next()? else { break };
                        self.lost_frames.push(self.frame_qpc(&old)?);
                        let _ = old.Close();
                    }
                    if let Err(error) = self.session.pool.Recreate(
                        &self.winrt,
                        self.pixel.winrt(),
                        3,
                        SizeInt32 {
                            Width: new_size.0 as i32,
                            Height: new_size.1 as i32,
                        },
                    ) {
                        self.check_alive()?;
                        return Err(stage("Recreate frame pool")(error));
                    }
                    self.pool_size = new_size;
                    // The triggering surface was truncated. Wait for a complete replacement;
                    // returning no frame on timeout is preferable to returning cropped pixels.
                    continue;
                }
                let closed = Arc::clone(&self.closed);
                let device = self.device.clone();
                let (hwnd, pid) = (self.hwnd, self.pid);
                return self.finish(frame, content, discarded_qpc).map_err(|error| {
                    // SAFETY: This device handle remains live across the frame operation.
                    if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                        SourceError::DeviceLost
                    } else if closed.closed.load(Ordering::Acquire) || !same_window(hwnd, pid) {
                        SourceError::ItemClosed
                    } else {
                        error
                    }
                });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.stats.timeouts += 1;
                self.check_alive()?;
                return Ok(None);
            }
            // Wake at least every 50 ms to notice minimize and close without a frame.
            let _ = self
                .arrived
                .recv_timeout(left.min(Duration::from_millis(50)));
            self.check_alive()?;
            if self.minimized {
                // Drop what the pool still holds from before the minimize.
                while let Ok(Some(old)) = self.try_next() {
                    let _ = old.Close();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_grows_to_content_and_rejects_oversized_windows() {
        assert_eq!(pool_capacity((3440, 1440), (800, 600)), Ok((3440, 1440)));
        assert_eq!(pool_capacity((3440, 1440), (4000, 500)), Ok((4000, 1440)));
        assert_eq!(pool_capacity((20_000, 1080), (800, 600)), Ok((16384, 1080)));
        assert_eq!(
            pool_capacity((12_000, 900), (900, 10_000)),
            Ok((900, 10_000))
        );
        assert_eq!(
            pool_capacity((3440, 1440), (16385, 600)),
            Err(SourceError::GeometryChanged)
        );
    }

    #[test]
    fn failed_scaler_retries_the_same_size_after_backoff() {
        let mut now = Instant::now();
        let mut retry = ScaleRetry::default();
        for delay_ms in [250, 500, 1000, 2000, 4000, 4000] {
            assert!(retry.ready(now));
            retry.failed(now);
            now += Duration::from_millis(delay_ms);
            assert!(!retry.ready(now - Duration::from_millis(1)));
        }
        assert!(retry.ready(now));
    }

    #[test]
    fn fp16_scaling_is_refused_with_a_typed_error() {
        assert_eq!(check_scaling_pixel(Pixel::Bgra8), Ok(()));
        assert_eq!(
            check_scaling_pixel(Pixel::Fp16),
            Err(SourceError::Fp16ScalingUnsupported)
        );
        assert_eq!(
            reason_for_error(&SourceError::WindowUnavailable),
            Some(Reason::TargetMinimized)
        );
    }

    #[test]
    fn fit_keeps_aspect_scales_down_only_and_centers() {
        // Same size: pixel for pixel, covers.
        let f = plan_fit((800, 600), (800, 600));
        assert!(f.unscaled() && f.covers((800, 600)));
        // Where there is a bar, both edges are aligned to the chroma grid.
        let f = plan_fit((802, 600), (801, 600));
        assert_eq!(f.dst, Rect::new(0, 0, 800, 600));
        assert_eq!(f.src, Rect::new(0, 0, 801, 600));
        // A full odd visible canvas has only coded padding.
        let f = plan_fit((801, 601), (801, 601));
        assert!(f.unscaled() && f.covers((801, 601)));
        // Smaller: unscaled, centered.
        let f = plan_fit((800, 600), (400, 200));
        assert_eq!(f.dst, Rect::new(200, 200, 400, 200));
        assert!(f.unscaled());
        // Wider: width fills, bars above and below.
        let f = plan_fit((800, 600), (1600, 600));
        assert_eq!(f.dst, Rect::new(0, 150, 800, 300));
        assert_eq!(f.src, Rect::new(0, 0, 1600, 600));
        // Taller: height fills, bars at the sides.
        let f = plan_fit((800, 600), (600, 1200));
        assert_eq!(f.dst, Rect::new(250, 0, 300, 600));
        // Larger one way only.
        let f = plan_fit((800, 600), (900, 300));
        assert_eq!(f.dst, Rect::new(0, 166, 800, 266));
        let f = plan_fit((801, 601), (399, 203));
        assert_eq!(f.dst, Rect::new(202, 200, 398, 202));
        // Degenerate.
        let f = plan_fit((2, 2), (10_000, 1));
        assert_eq!((f.dst.w, f.dst.h), (2, 2));
    }

    #[test]
    fn unscaled_fallback_crops_round_the_center() {
        let f = plan_fit_unscaled((800, 600), (1000, 500));
        assert_eq!(f.src, Rect::new(100, 0, 800, 500));
        assert_eq!(f.dst, Rect::new(0, 50, 800, 500));
        assert!(f.unscaled());
    }

    #[test]
    fn unavailable_window_states() {
        assert!(!unavailable(false, true, false));
        assert!(unavailable(true, true, false));
        assert!(unavailable(false, false, false));
        assert!(unavailable(false, true, true));
    }

    #[test]
    fn events_map_to_worker_reasons() {
        assert_eq!(
            reason_for_error(&SourceError::ItemClosed),
            Some(Reason::TargetClosed)
        );
        assert_eq!(reason_for_error(&SourceError::DeviceLost), None);
        assert_eq!(
            WindowEvent::Minimized.reason(),
            Some(Reason::TargetMinimized)
        );
        assert_eq!(WindowEvent::Restored.reason(), None);
        assert_eq!((even(801), even(600), even(0)), (802, 600, 2));
    }

    /// Live: a flat red test window (never activated) is captured, moved, resized wider and
    /// smaller, minimized, restored and closed. Run with `--ignored`; shows a window briefly.
    #[test]
    #[ignore = "live: shows a test window on the desktop"]
    fn live_window_follow_fit_minimize_close() {
        use windows::Win32::{
            Foundation::{COLORREF, LPARAM, LRESULT, WPARAM},
            Graphics::{
                Direct3D11::{D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_USAGE_STAGING},
                Dxgi::{
                    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
                },
                Gdi::CreateSolidBrush,
            },
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::*,
        };
        use windows::core::w;

        unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            // SAFETY: Default handling.
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        fn pump() {
            // SAFETY: Ordinary message loop on the test thread.
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        fn usage(adapter: &IDXGIAdapter3) -> u64 {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: The output points to a valid structure on the test thread.
            unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }
                .unwrap();
            info.CurrentUsage
        }
        type Shot = (u32, u32, Vec<u8>);
        fn read_frames(src: &mut WindowSource, ms: u64, first: bool) -> Option<Shot> {
            let end = Instant::now() + Duration::from_millis(ms);
            let mut last = None;
            while Instant::now() < end {
                pump();
                let (dev, ctx) = (src.device().clone(), src.context().clone());
                if let Some(f) = src.next_frame(Duration::from_millis(30)).unwrap() {
                    // SAFETY: Read back on the source's own device.
                    unsafe {
                        let mut d = D3D11_TEXTURE2D_DESC::default();
                        f.texture.GetDesc(&mut d);
                        d.Usage = D3D11_USAGE_STAGING;
                        d.BindFlags = 0;
                        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                        let mut st = None;
                        dev.CreateTexture2D(&d, None, Some(&mut st)).unwrap();
                        let st = st.unwrap();
                        ctx.CopyResource(&st, &f.texture);
                        let mut m = Default::default();
                        ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                        let row_bytes = d.Width as usize * 4;
                        let mut px = vec![0u8; row_bytes * d.Height as usize];
                        for y in 0..d.Height as usize {
                            let row = std::slice::from_raw_parts(
                                (m.pData as *const u8).add(y * m.RowPitch as usize),
                                row_bytes,
                            );
                            px[y * row_bytes..][..row_bytes].copy_from_slice(row);
                        }
                        ctx.Unmap(&st, 0);
                        last = Some((d.Width, d.Height, px));
                    }
                    if first {
                        break;
                    }
                }
            }
            last
        }
        /// Frames for `ms`; the last one read back.
        fn settle(src: &mut WindowSource, ms: u64) -> Option<Shot> {
            read_frames(src, ms, false)
        }
        fn first_frame(src: &mut WindowSource, ms: u64) -> Option<Shot> {
            read_frames(src, ms, true)
        }
        let at = |s: &Shot, x: u32, y: u32| {
            let i = ((y * s.0 + x) * 4) as usize;
            (s.2[i + 2], s.2[i + 1], s.2[i])
        };
        let red = |p: (u8, u8, u8)| p.0 > 200 && p.1 < 40 && p.2 < 40;
        let black = |p: (u8, u8, u8)| p.0 < 10 && p.1 < 10 && p.2 < 10;

        // SAFETY: A test window on this thread, shown without activation.
        let hwnd = unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let class = w!("mdcap R6 test");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: inst.into(),
                lpszClassName: class,
                hbrBackground: CreateSolidBrush(COLORREF(0x0000_00FF)),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                class,
                w!("mdcap R6 test"),
                WS_POPUP,
                100,
                100,
                401,
                301,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            hwnd
        };
        // SAFETY: The test window was shown without activation.
        assert_ne!(unsafe { GetForegroundWindow() }, hwnd);
        pump();
        let mut pid = 0;
        // SAFETY: A plain query.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let options = |pid| WindowOptions {
            hwnd,
            pid,
            pointer: false,
            pixel: Pixel::Bgra8,
            hide_border: true,
        };
        // A reused handle (another owner) is refused as gone.
        assert_eq!(
            WindowSource::open(options(pid + 1)).err(),
            Some(SourceError::ItemClosed)
        );
        let adapter: IDXGIAdapter3 = find_output(Target::Region(Rect::new(100, 100, 401, 301)))
            .unwrap()
            .adapter
            .cast()
            .unwrap();
        let memory_before = usage(&adapter);
        let mut src = WindowSource::open(options(pid)).unwrap();
        assert_eq!(src.size(), (402, 302));
        assert_eq!(src.visible_size(), (401, 301));
        let s = settle(&mut src, 500).expect("a first frame");
        let memory_pool = usage(&adapter);
        println!(
            "GPU memory bytes before={memory_before} pool={memory_pool} capacity={:?}",
            src.pool_size
        );
        assert!(red(at(&s, 200, 150)) && red(at(&s, 2, 2)) && red(at(&s, 397, 297)));
        assert_eq!(at(&s, 401, 150), at(&s, 400, 150));
        assert_eq!(at(&s, 200, 301), at(&s, 200, 300));
        assert_eq!(at(&s, 401, 301), at(&s, 400, 300));

        // A move alone sends no new picture, so repaint for the move and shrink checks.
        let repaint = || {
            use windows::Win32::Graphics::Gdi::{RDW_ERASE, RDW_INVALIDATE, RedrawWindow};
            // SAFETY: Invalidates the test window.
            let _ = unsafe { RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ERASE) };
        };
        let reposition = |src: &mut WindowSource, x, y, w, h| {
            // SAFETY: Moves the test window without activating it.
            unsafe { SetWindowPos(hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER) }.unwrap();
            repaint();
            settle(src, 300);
            repaint();
        };
        reposition(&mut src, 300, 200, 400, 300);
        let s = settle(&mut src, 400).expect("frame after move");
        assert!(red(at(&s, 200, 150)) && red(at(&s, 2, 2)));

        // Grow without a second repaint: the first frame must contain the whole new surface.
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                300,
                200,
                800,
                300,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .unwrap();
        // Let the test window process its ordinary resize paint and DWM publish it; there is no
        // extra invalidate after this, so a still window exercises the pool's retained capacity.
        pump();
        std::thread::sleep(Duration::from_millis(150));
        pump();
        let s = first_frame(&mut src, 700).expect("frame after widen");
        let memory_scaled = usage(&adapter);
        let mut scaler_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: The scaler texture is live and belongs to this device.
        unsafe {
            src.scaler
                .as_ref()
                .expect("video processor")
                .input
                .GetDesc(&mut scaler_desc)
        };
        println!(
            "GPU memory bytes scaled={memory_scaled}; scaler texture={}x{}",
            scaler_desc.Width, scaler_desc.Height
        );
        assert_eq!((scaler_desc.Width, scaler_desc.Height), (800, 300));
        assert_eq!((s.0, s.1), (402, 302));
        println!("scaling unavailable: {}", src.scaling_unavailable());
        assert!(black(at(&s, 200, 30)) && black(at(&s, 200, 270)));
        assert!(red(at(&s, 200, 150)));
        if !src.scaling_unavailable() {
            assert!(red(at(&s, 3, 80)) && red(at(&s, 396, 219)));
        }
        let processor = src
            .scaler
            .as_ref()
            .expect("video processor")
            .processor
            .as_raw();
        let video: ID3D11VideoContext = src.context().cast().unwrap();
        let scaler = src.scaler.as_ref().unwrap();
        // SAFETY: The processor and video context belong to the same device.
        unsafe {
            assert!(
                !video
                    .VideoProcessorGetStreamAutoProcessingMode(&scaler.processor, 0)
                    .as_bool()
            );
            assert_eq!(
                video
                    .VideoProcessorGetStreamColorSpace(&scaler.processor, 0)
                    ._bitfield,
                1 << 2
            );
            assert_eq!(
                video
                    .VideoProcessorGetOutputColorSpace(&scaler.processor)
                    ._bitfield,
                1 << 2
            );
        }
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                300,
                200,
                700,
                300,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .unwrap();
        settle(&mut src, 500).expect("frame after another resize");
        assert_eq!(
            processor,
            src.scaler
                .as_ref()
                .expect("reused processor")
                .processor
                .as_raw()
        );

        // Inject a refusal on growth. Recording skips the picture and preserves the old
        // scaler, so a size it supports can be captured again without rebuilding.
        src.allow_crop = false;
        src.pixel = Pixel::Fp16;
        let failures = src.stats().scaling_failures;
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                300,
                200,
                850,
                300,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .unwrap();
        assert!(settle(&mut src, 400).is_none());
        assert_eq!(
            src.scaling_error(),
            Some(&SourceError::Fp16ScalingUnsupported)
        );
        assert!(src.stats().scaling_failures > failures);
        src.pixel = Pixel::Bgra8;
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                300,
                200,
                750,
                300,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .unwrap();
        settle(&mut src, 500).expect("frame after retry");
        assert!(!src.scaling_unavailable());
        assert_eq!(src.scaling_error(), None);
        assert_eq!(src.scaler.as_ref().unwrap().processor.as_raw(), processor);

        reposition(&mut src, 300, 200, 850, 320);
        settle(&mut src, 500).expect("frame after scaler growth");
        assert_eq!(src.scaler.as_ref().unwrap().size, (850, 320));

        // Force an undersized pool to exercise a window growing beyond its capacity. The
        // triggering frame is truncated and must never be returned as a valid picture.
        while let Some(old) = src.try_next().unwrap() {
            let _ = old.Close();
        }
        src.session
            .pool
            .Recreate(
                &src.winrt,
                Pixel::Bgra8.winrt(),
                3,
                SizeInt32 {
                    Width: 401,
                    Height: 301,
                },
            )
            .unwrap();
        src.pool_size = (401, 301);
        src.scaler = None;
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                300,
                200,
                800,
                300,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .unwrap();
        let replacement = first_frame(&mut src, 1200);
        let s = match replacement {
            Some(frame) => frame,
            None => {
                // Recreate does not itself guarantee another WGC frame for still content.
                // Trigger a test-window update and check that the first returned frame is whole.
                println!("pool growth: no frame until test window repainted");
                repaint();
                first_frame(&mut src, 800).expect("complete frame after pool growth")
            }
        };
        assert!(src.pool_size.0 >= 800);
        assert!(black(at(&s, 200, 30)) && red(at(&s, 3, 80)) && red(at(&s, 396, 219)));

        // Smaller: unscaled 200x100, centered at (100, 100).
        reposition(&mut src, 300, 200, 200, 100);
        let s = settle(&mut src, 700).expect("frame after shrink");
        assert!(black(at(&s, 50, 150)) && black(at(&s, 200, 50)));
        assert!(red(at(&s, 101, 101)) && red(at(&s, 298, 198)) && red(at(&s, 200, 150)));

        // Hiding a tray-style window follows the same pause and restore path.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        assert!(settle(&mut src, 300).is_none());
        assert_eq!(src.take_event(), Some(WindowEvent::Minimized));
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        assert!(settle(&mut src, 600).is_some());
        assert_eq!(src.take_event(), Some(WindowEvent::Restored));
        // SAFETY: A plain query while the test window is still alive.
        assert_ne!(unsafe { GetForegroundWindow() }, hwnd);
        // SAFETY: Minimizes the test window without activating anything.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
        settle(&mut src, 400);
        assert_eq!(src.take_event(), Some(WindowEvent::Minimized));
        assert!(src.is_minimized());
        assert!(settle(&mut src, 300).is_none());
        // SAFETY: Restores it without activation.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        assert!(settle(&mut src, 600).is_some());
        assert_eq!(src.take_event(), Some(WindowEvent::Restored));
        assert_eq!(src.take_event(), None);
        // Other applications can change foreground while the test runs, so check our window
        // rather than comparing with a foreground handle sampled several seconds earlier.
        // SAFETY: A plain query while the test window is still alive.
        assert_ne!(unsafe { GetForegroundWindow() }, hwnd);

        // SAFETY: Destroys the test window on its own thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        pump();
        let mut closed = None;
        for _ in 0..20 {
            if let Err(e) = src.next_frame(Duration::from_millis(50)) {
                closed = Some(e);
                break;
            }
        }
        assert_eq!(closed, Some(SourceError::ItemClosed));
        assert_eq!(
            reason_for_error(&closed.unwrap()),
            Some(Reason::TargetClosed)
        );
    }

    #[test]
    fn r16b_canvas_checks_the_reserved_extent_and_even_padding() {
        assert_eq!(canvas_size((401, 307)).unwrap(), (402, 308));
        for invalid in [(0, 1), (u32::MAX, 1), (8192, 8192), (8193, 4095)] {
            assert!(matches!(
                canvas_size(invalid),
                Err(SourceError::GeometryChanged)
            ));
        }
    }

    #[test]
    fn r16b_bound_item_close_signals_a_subscriber_once_and_replays_on_attach() {
        for already_closed in [true, false] {
            let state = WindowClosed::default();
            if already_closed {
                state.signal();
            }
            let (wake, observed) = mpsc::channel();
            state.subscribe(move || wake.send(()).unwrap());
            if already_closed {
                assert_eq!(observed.try_recv(), Ok(()));
            }
            state.signal();
            state.signal();
            assert_eq!(observed.try_iter().count(), usize::from(!already_closed));
        }
    }
}
