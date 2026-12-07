//! Capture sources: the small trait the recorder drives, and the Windows Graphics Capture
//! backend for a whole display or a region of one.
//!
//! A duplication backend (R5b, only if the R5 gate fails) implements [`CaptureSource`] too.
//!
//! The pointer is the session's own setting (`SetIsCursorCaptureEnabled`), so it is drawn by the
//! system once or not at all. A region is cut on the GPU from the display frame: the box is
//! clamped to the display, taken in display-local pixels (so a display at a negative origin works)
//! and padded to even width and height, because NV12 needs them.

use mdcap_model::geom::Rect;
use std::{
    fmt,
    sync::mpsc,
    time::Duration,
};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
            GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus,
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                ID3D11Texture2D,
            },
            Dxgi::{
                Common::{
                    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
                    DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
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
                RO_INIT_MULTITHREADED, RoInitialize,
            },
        },
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    },
    core::{IInspectable, Interface, PCWSTR, factory, w},
};

/// What a source captures, in physical desktop pixels (negative origins allowed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The display whose desktop bounds are exactly this rectangle.
    Display(Rect),
    /// A rectangle of the desktop; it is cut from the display it overlaps most.
    Region(Rect),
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
    fn winrt(self) -> DirectXPixelFormat {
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
    /// Whether to ask the system to drop the yellow capture border (the recorder always does;
    /// the gate program turns it off for a positive control).
    pub hide_border: bool,
}

/// A source failure, with the stage that failed in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceError(pub String);

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SourceError {}

fn stage(what: &str) -> impl FnOnce(windows::core::Error) -> SourceError + '_ {
    move |e| SourceError(format!("{what}: {e}"))
}

/// What the system said to the request to drop the yellow capture border.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BorderOutcome {
    /// The answer to the borderless access request, as text, or why it could not be asked.
    pub access: String,
    /// Whether `SetIsBorderRequired(false)` succeeded. The border can still be drawn after
    /// success; the R5 gate looks at the screen.
    pub border_off_accepted: bool,
    /// The failure text of `SetIsBorderRequired(false)`, empty on success.
    pub detail: String,
}

/// One captured picture. It stays valid until the next call to `next_frame` on its source;
/// a display frame also keeps its capture buffer leased until it is dropped.
pub struct Frame {
    /// The picture. For a region this is the padded crop, black where padding was added.
    pub texture: ID3D11Texture2D,
    /// Width of `texture` in pixels (even for a region).
    pub width: u32,
    /// Height of `texture` in pixels (even for a region).
    pub height: u32,
    /// The format of `texture`.
    pub format: DXGI_FORMAT,
    /// The source's own timestamp, converted once to QueryPerformanceCounter ticks.
    pub qpc: i64,
    _lease: Option<Direct3D11CaptureFrame>,
}

/// A capture backend. The recorder owns the device and context for the later GPU stages.
pub trait CaptureSource {
    /// The D3D11 device on the capture adapter.
    fn device(&self) -> &ID3D11Device;
    /// The immediate context of [`CaptureSource::device`].
    fn context(&self) -> &ID3D11DeviceContext;
    /// The size of the pictures delivered, in pixels.
    fn size(&self) -> (u32, u32);
    /// The answer to the border request.
    fn border(&self) -> &BorderOutcome;
    /// Waits up to `timeout` for the next picture; `None` on timeout.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, SourceError>;
}

/// A region cut from a display: the clamped box in display-local pixels, and the padded size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    /// The box to copy, in pixels from the display's top left corner.
    pub src: Rect,
    /// The width of the output, `src.w` rounded up to even.
    pub width: u32,
    /// The height of the output, `src.h` rounded up to even.
    pub height: u32,
}

/// Plans the cut of `region` from `display` (both physical desktop rectangles). `None` when they
/// do not overlap.
pub fn plan_crop(display: Rect, region: Rect) -> Option<Crop> {
    let part = display.intersect(region)?;
    if part.w <= 0 || part.h <= 0 {
        return None;
    }
    let even = |n: i32| ((n as u32) + 1) & !1;
    Some(Crop {
        src: Rect::new(part.x - display.x, part.y - display.y, part.w, part.h),
        width: even(part.w),
        height: even(part.h),
    })
}

/// Converts a Windows Graphics Capture timestamp (100 ns units of the performance counter) to
/// counter ticks at `frequency` ticks per second. Done once, here.
pub fn qpc_ticks(hundred_ns: i64, frequency: i64) -> i64 {
    (i128::from(hundred_ns) * i128::from(frequency) / 10_000_000) as i64
}

struct Found {
    adapter: IDXGIAdapter1,
    bounds: Rect,
    monitor: windows::Win32::Graphics::Gdi::HMONITOR,
}

fn find_output(target: Target) -> Result<Found, SourceError> {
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
                let score = match target {
                    Target::Display(want) => i64::from(want == bounds),
                    Target::Region(want) => bounds
                        .intersect(want)
                        .map_or(0, |i| i64::from(i.w) * i64::from(i.h)),
                };
                if score > best.as_ref().map_or(0, |(s, _)| *s) {
                    best = Some((
                        score,
                        Found {
                            adapter: adapter.clone(),
                            bounds,
                            monitor: desc.Monitor,
                        },
                    ));
                }
            }
        }
    }
    best.map(|(_, f)| f)
        .ok_or_else(|| SourceError("No attached display matches the capture target".into()))
}

fn pin_capture_runtime() -> Result<(), SourceError> {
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

/// Asks for a border-free session. The access request is made first, as the overlay does; the
/// session is then asked to drop the border whatever the answer, and the outcome is recorded.
fn request_borderless(session: &GraphicsCaptureSession) -> BorderOutcome {
    let access = match GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
        .and_then(|operation| operation.join())
    {
        Ok(status) => match status {
            AppCapabilityAccessStatus::Allowed => "Allowed".to_string(),
            other => format!("{other:?}"),
        },
        Err(e) => format!("request failed: {e}"),
    };
    let set = session.SetIsBorderRequired(false);
    BorderOutcome {
        access,
        border_off_accepted: set.is_ok(),
        detail: set.err().map(|e| e.to_string()).unwrap_or_default(),
    }
}

/// Windows Graphics Capture of one display, optionally cut to a region.
pub struct WgcSource {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    arrived: mpsc::Receiver<()>,
    item_size: (u32, u32),
    crop: Option<(Crop, Vec<ID3D11Texture2D>, usize)>,
    pixel: Pixel,
    frequency: i64,
    border: BorderOutcome,
}

impl WgcSource {
    /// Opens the source and starts capturing. The caller's thread joins the multithreaded
    /// apartment if it has none.
    pub fn open(options: SourceOptions) -> Result<Self, SourceError> {
        // SAFETY: Thread-local DPI and apartment settings; a changed apartment mode is tolerated.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        pin_capture_runtime()?;
        let found = find_output(options.target)?;
        let crop = match options.target {
            Target::Display(_) => None,
            Target::Region(want) => Some(
                plan_crop(found.bounds, want)
                    .ok_or_else(|| SourceError("The region is outside the display".into()))?,
            ),
        };
        // SAFETY: The native interfaces are created and used by this source only.
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(
                &found.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .map_err(stage("D3D11CreateDevice"))?;
            let (device, context) = dev
                .zip(ctx)
                .ok_or_else(|| SourceError("D3D11 returned no device".into()))?;
            let dx: IDXGIDevice = device.cast().map_err(stage("DXGI device"))?;
            let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)
                .and_then(|d| d.cast())
                .map_err(stage("WinRT device"))?;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(stage("Capture factory"))?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(found.monitor)
                .map_err(stage("Capture display"))?;
            let size = item.Size().map_err(stage("Capture size"))?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt,
                options.pixel.winrt(),
                3,
                size,
            )
            .map_err(stage("Frame pool"))?;
            let session = pool.CreateCaptureSession(&item).map_err(stage("Session"))?;
            session
                .SetIsCursorCaptureEnabled(options.pointer)
                .map_err(stage("Pointer setting"))?;
            let border = if options.hide_border {
                request_borderless(&session)
            } else {
                BorderOutcome {
                    access: "not requested".into(),
                    ..Default::default()
                }
            };
            let (tx, arrived) = mpsc::sync_channel(1);
            let token = pool
                .FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                    move |_, _| {
                        let _ = tx.try_send(());
                        Ok(())
                    },
                ))
                .map_err(stage("Frame event"))?;
            let crop = match crop {
                None => None,
                Some(plan) => {
                    let ring = (0..4)
                        .map(|_| {
                            blank_texture(&device, &context, plan.width, plan.height, options.pixel)
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Some((plan, ring, 0))
                }
            };
            let mut frequency = 0;
            QueryPerformanceFrequency(&mut frequency).map_err(stage("Counter frequency"))?;
            session.StartCapture().map_err(stage("Start capture"))?;
            Ok(Self {
                device,
                context,
                pool,
                session,
                token,
                arrived,
                item_size: (size.Width as u32, size.Height as u32),
                crop,
                pixel: options.pixel,
                frequency,
                border,
            })
        }
    }

    fn try_next(&self) -> Result<Option<Direct3D11CaptureFrame>, SourceError> {
        match self.pool.TryGetNextFrame() {
            Ok(frame) => Ok(Some(frame)),
            // WGC reports "no frame yet" as a null result with a success code.
            Err(e) if e.code().is_ok() => Ok(None),
            Err(e) => Err(stage("Read frame")(e)),
        }
    }
}

/// A texture the capture can be copied into and the padding stays black.
unsafe fn blank_texture(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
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
    // SAFETY: The caller passes a live device and context; the descriptor is fully initialised.
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(stage("Crop texture"))?;
        let texture = texture.ok_or_else(|| SourceError("No crop texture".into()))?;
        let mut view = None;
        device
            .CreateRenderTargetView(&texture, None, Some(&mut view))
            .map_err(stage("Crop view"))?;
        if let Some(view) = view {
            context.ClearRenderTargetView(&view, &[0.0, 0.0, 0.0, 1.0]);
        }
        Ok(texture)
    }
}

impl CaptureSource for WgcSource {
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

    fn border(&self) -> &BorderOutcome {
        &self.border
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, SourceError> {
        let frame = match self.try_next()? {
            Some(frame) => frame,
            None => {
                let _ = self.arrived.recv_timeout(timeout);
                match self.try_next()? {
                    Some(frame) => frame,
                    None => return Ok(None),
                }
            }
        };
        let content = frame.ContentSize().map_err(stage("Frame size"))?;
        if (content.Width as u32, content.Height as u32) != self.item_size {
            return Err(SourceError("The display geometry changed".into()));
        }
        let qpc = qpc_ticks(
            frame.SystemRelativeTime().map_err(stage("Frame time"))?.Duration,
            self.frequency,
        );
        let access: IDirect3DDxgiInterfaceAccess = frame
            .Surface()
            .and_then(|s| s.cast())
            .map_err(stage("Frame surface"))?;
        // SAFETY: The frame owns the surface; it is read here or kept leased in the result.
        let whole: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(stage("Texture"))?;
        let format = self.pixel.dxgi();
        let Some((plan, ring, next)) = self.crop.as_mut() else {
            return Ok(Some(Frame {
                texture: whole,
                width: self.item_size.0,
                height: self.item_size.1,
                format,
                qpc,
                _lease: Some(frame),
            }));
        };
        let out = ring[*next % ring.len()].clone();
        *next += 1;
        let src = D3D11_BOX {
            left: plan.src.x as u32,
            top: plan.src.y as u32,
            front: 0,
            right: (plan.src.x + plan.src.w) as u32,
            bottom: (plan.src.y + plan.src.h) as u32,
            back: 1,
        };
        // SAFETY: Both textures belong to this device; the box is inside the display frame.
        unsafe {
            self.context
                .CopySubresourceRegion(&out, 0, 0, 0, 0, &whole, 0, Some(&src));
        }
        let _ = frame.Close();
        Ok(Some(Frame {
            texture: out,
            width: plan.width,
            height: plan.height,
            format,
            qpc,
            _lease: None,
        }))
    }
}

impl Drop for WgcSource {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_is_display_local_even_padded_and_clamped() {
        let display = Rect::new(-1920, 0, 1920, 1080);
        // Fully inside, odd size: padded up, box keeps the odd size.
        let c = plan_crop(display, Rect::new(-1000, 101, 301, 201)).unwrap();
        assert_eq!(c.src, Rect::new(920, 101, 301, 201));
        assert_eq!((c.width, c.height), (302, 202));
        // Hanging off the left edge: clamped.
        let c = plan_crop(display, Rect::new(-2000, 10, 100, 100)).unwrap();
        assert_eq!(c.src, Rect::new(0, 10, 20, 100));
        assert_eq!((c.width, c.height), (20, 100));
        // Elsewhere: nothing.
        assert!(plan_crop(display, Rect::new(0, 0, 100, 100)).is_none());
    }

    #[test]
    fn qpc_conversion_scales_by_the_counter_frequency() {
        assert_eq!(qpc_ticks(10_000_000, 10_000_000), 10_000_000);
        assert_eq!(qpc_ticks(10_000_000, 48_000), 48_000);
        assert_eq!(qpc_ticks(5, 1_000_000_000), 500);
        // Large boot-relative values do not overflow.
        assert_eq!(
            qpc_ticks(i64::MAX / 2, 10_000_000),
            i64::MAX / 2
        );
    }
}
