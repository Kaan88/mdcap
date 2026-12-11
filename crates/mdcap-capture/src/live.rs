//! Windows Graphics Capture sessions for the overlay's live view.

use crate::{Wake, desktop, gpu, hdr};
use mdcap_model::geom::Rect;
use std::{
    os::windows::io::AsRawHandle,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
            GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus,
    Win32::{
        Foundation::{FreeLibrary, HANDLE, HMODULE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D},
            Dxgi::{
                Common::{DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_MODE_ROTATION_IDENTITY},
                CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, IDXGIOutput6,
            },
        },
        System::{
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
                GetModuleHandleExW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            },
            Threading::{ExitProcess, GetCurrentProcess, TerminateProcess, WaitForSingleObject},
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
                RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
            },
        },
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    },
    core::{Interface, PCWSTR, factory, w},
};

type Frames = Result<LiveSample, String>;
enum Request {
    Sample(Vec<Rect>, mpsc::Sender<Frames>),
    Elements(ElementRequest, mpsc::Sender<Result<Vec<LiveCrop>, String>>),
}

struct ElementRequest {
    grab: Rect,
    after: i64,
    deadline: Instant,
    canceled: Arc<AtomicBool>,
}

/// Access to the same WGC sessions that supplied a refrozen sample.
#[derive(Clone)]
pub struct LiveSampler(std::sync::Weak<mpsc::Sender<Request>>);

pub(crate) struct LiveCrop {
    pub display: Rect,
    pub bounds: Rect,
    pub rgba: Vec<u16>,
    pub white: f64,
    pub hdr: bool,
}

impl LiveSampler {
    pub(crate) fn recapture(
        &self,
        grab: Rect,
        after: i64,
        deadline: Instant,
        canceled: Arc<AtomicBool>,
    ) -> Option<Vec<LiveCrop>> {
        let (reply, receive) = mpsc::channel();
        let request = ElementRequest {
            grab,
            after,
            deadline,
            canceled,
        };
        self.0
            .upgrade()?
            .send(Request::Elements(request, reply))
            .ok()?;
        receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()?
            .ok()
    }
}

/// A group of display frames and window geometry sampled before GPU readback.
pub struct LiveSample {
    /// Most recent frame for each requested display.
    pub frames: Vec<LiveFrame>,
    /// Window frames read alongside the capture, before conversion.
    pub windows: Vec<desktop::Window>,
}

/// The sRGB view and scene-linear pixels of a sampled display.
pub struct LiveFrame {
    /// Display bounds in physical desktop coordinates.
    pub bounds: Rect,
    /// Top-down BGRA for the overlay and sRGB output.
    pub bgra: Vec<u8>,
    /// Top-down half-float linear RGBA, or empty when the source supplied SDR bytes.
    pub rgba: Vec<u16>,
    /// Whether the display's output colour space is HDR.
    pub hdr: bool,
    /// Reference white on this display, in units of 80 nits.
    pub white: f64,
}

impl LiveFrame {
    pub(crate) fn from_float(bounds: Rect, rgba: Vec<u16>, white: f64, hdr: bool) -> Self {
        let table = hdr::srgb_table(white);
        let threshold = hdr::white_limit(white);
        let bgra = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| (hdr::pack_float(p, &table, threshold) | 0xff00_0000).to_le_bytes())
            .collect();
        Self {
            bounds,
            bgra,
            rgba,
            white,
            hdr,
        }
    }
}

/// Converts an eight-bit mask sample to half-float opacity.
pub fn half_opacity(alpha: u8) -> u16 {
    hdr::to_half(f64::from(alpha) / 255.0)
}

/// Normalizes a live crop to the first intersected HDR display's white.
pub fn live_hdr(selection: Rect, frames: &[LiveFrame], pieces: &[Rect]) -> Option<Vec<u16>> {
    let order: Vec<_> = frames.iter().map(|frame| frame.bounds).collect();
    live_hdr_ordered(selection, frames, pieces, &order)
}

/// Converts using the first selected HDR display in the supplied Windows display order.
pub fn live_hdr_ordered(
    selection: Rect,
    frames: &[LiveFrame],
    pieces: &[Rect],
    order: &[Rect],
) -> Option<Vec<u16>> {
    let clipped = frames.iter().flat_map(|frame| {
        pieces.iter().filter_map(move |part| {
            Some((frame, frame.bounds.intersect(*part)?.intersect(selection)?))
        })
    });
    let reference = order
        .iter()
        .find_map(|bounds| {
            clipped.clone().find_map(|(frame, _)| {
                (frame.bounds == *bounds && frame.hdr).then_some(frame.white)
            })
        })
        .unwrap_or(1.0);
    let offset = |bounds: Rect, x: i32, y: i32| {
        ((y - bounds.y) as usize * bounds.w as usize + (x - bounds.x) as usize) * 4
    };
    if !clipped.clone().any(|(frame, r)| {
        let white = hdr::white_limit(frame.white);
        (r.y..r.bottom()).any(|y| {
            let from = offset(frame.bounds, r.x, y);
            frame
                .rgba
                .get(from..from + r.w as usize * 4)
                .is_some_and(|row| {
                    row.as_chunks::<4>()
                        .0
                        .iter()
                        .any(|p| p[..3].iter().any(|v| *v < 0x7c00 && *v > white))
                })
        })
    }) {
        return None;
    }
    let len = (selection.w as usize)
        .checked_mul(selection.h as usize)?
        .checked_mul(4)?;
    let mut words = vec![0; len];
    let sdr: [u16; 256] = std::array::from_fn(|i| hdr::to_half(hdr::linear(i as u8) * reference));
    for (frame, r) in clipped {
        for y in r.y..r.bottom() {
            let from = offset(frame.bounds, r.x, y);
            let to = offset(selection, r.x, y);
            let n = r.w as usize * 4;
            if frame.rgba.is_empty() {
                let src = frame.bgra.get(from..from + n)?;
                for (dst, pixel) in words[to..to + n]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0)
                {
                    dst.copy_from_slice(&[
                        sdr[pixel[2] as usize],
                        sdr[pixel[1] as usize],
                        sdr[pixel[0] as usize],
                        0x3c00,
                    ]);
                }
                continue;
            }
            let src = frame.rgba.get(from..from + n)?;
            if reference == frame.white {
                words[to..to + n].copy_from_slice(src);
            } else {
                for (dst, pixel) in words[to..to + n]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0.iter())
                {
                    for i in 0..3 {
                        dst[i] = hdr::signed_half(hdr::half(pixel[i]) * reference / frame.white);
                    }
                    dst[3] = pixel[3];
                }
            }
        }
    }
    Some(words)
}

/// A capture-worker connection. Dropping it closes the capture sessions after queued work.
pub struct LiveCapture {
    tx: Arc<mpsc::Sender<Request>>,
    notices: mpsc::Receiver<LiveNotice>,
}

/// Lifecycle events from the native capture worker.
pub enum LiveNotice {
    /// The first frames have arrived, independently of the borderless request.
    Ready(Instant),
    /// The user declined the later borderless request.
    ConsentDeclined,
    /// Native capture could not start or the worker stopped.
    Failed(String),
}

impl LiveCapture {
    /// Starts the native sessions without waiting on the interface thread.
    pub fn start(displays: Vec<Rect>, wake: Wake) -> (Self, JoinHandle<()>) {
        let (tx, rx) = mpsc::channel::<Request>();
        let (notify, notices) = mpsc::channel();
        let thread = thread::spawn(move || {
            let started = publish_first_frames(
                begin(&displays),
                |notice| {
                    let sent = notify.send(notice).is_ok();
                    wake.post();
                    sent
                },
                || {
                    GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
                        .ok()
                },
            );
            if let Some(((mut outputs, _runtime), mut consent)) = started {
                let bounds = displays
                    .iter()
                    .copied()
                    .reduce(Rect::union)
                    .expect("open displays");
                let mut windows = LatestWindows::default();
                windows.refresh(true, || {
                    desktop::windows(bounds, Default::default(), Default::default())
                });
                loop {
                    // WinRT AsyncStatus::Started is zero. A pending prompt leaves capture running.
                    if let Some(operation) = &consent
                        && !operation.Status().is_ok_and(|status| status.0 == 0)
                    {
                        let access = use_borderless(operation.GetResults().ok());
                        consent = None;
                        match access {
                            Ok(false) => {}
                            Ok(true) => {
                                for output in &outputs {
                                    let _ = output.session.SetIsBorderRequired(false);
                                }
                            }
                            Err(_) => {
                                let _ = notify.send(LiveNotice::ConsentDeclined);
                                wake.post();
                                break;
                            }
                        }
                    }
                    match rx.recv_timeout(Duration::from_millis(16)) {
                        Ok(Request::Sample(targets, reply)) => {
                            let _ = reply.send(sample_outputs(
                                &mut outputs,
                                &targets,
                                bounds,
                                &mut windows,
                            ));
                            wake.post();
                        }
                        Ok(Request::Elements(request, reply)) => {
                            let _ = reply.send(element_crops(
                                &mut outputs,
                                bounds,
                                &mut windows,
                                &request,
                            ));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let _ = refresh_outputs(&mut outputs, bounds, &mut windows);
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                if let Some(operation) = consent {
                    let _ = operation.Cancel();
                }
                drop(outputs);
            }
        });
        (
            Self {
                tx: Arc::new(tx),
                notices,
            },
            thread,
        )
    }

    /// Receives the first-frame result or a subsequent consent refusal without waiting.
    pub fn notice(&self) -> Option<LiveNotice> {
        match self.notices.try_recv() {
            Ok(notice) => Some(notice),
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(LiveNotice::Failed("Live capture worker stopped".into()))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    /// Queues the latest available frame from each selected display.
    pub fn sample(&self, displays: Vec<Rect>) -> mpsc::Receiver<Frames> {
        let (tx, rx) = mpsc::channel();
        if let Err(mpsc::SendError(Request::Sample(_, reply))) =
            self.tx.send(Request::Sample(displays, tx))
        {
            let _ = reply.send(Err("Live capture worker stopped".into()));
        }
        rx
    }

    /// Returns a connection usable by a background element scan.
    pub fn element_sampler(&self) -> LiveSampler {
        LiveSampler(Arc::downgrade(&self.tx))
    }
}

fn element_crops(
    outputs: &mut [Output],
    bounds: Rect,
    latest: &mut LatestWindows,
    request: &ElementRequest,
) -> Result<Vec<LiveCrop>, String> {
    let start = Instant::now();
    let ElementRequest {
        grab,
        after,
        deadline: expires,
        canceled: cancel,
    } = request;
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= *expires {
            return Err("No fresh WGC frame before the element deadline".into());
        }
        refresh_outputs(outputs, bounds, latest)?;
        let ready = outputs
            .iter()
            .filter(|output| output.bounds.intersect(*grab).is_some())
            .all(|output| {
                output
                    .last
                    .as_ref()
                    .and_then(|frame| frame.SystemRelativeTime().ok())
                    .is_some_and(|time| time.Duration > *after)
            });
        if ready {
            break;
        }
        // Leave the live service responsive to a new user sample.
        if start.elapsed() >= Duration::from_millis(16) {
            return Err("The retained WGC frame predates the element walk".into());
        }
        thread::sleep(Duration::from_millis(1));
    }
    let deadline = gpu::Deadline::expires_at(*expires, cancel);
    outputs
        .iter()
        .filter_map(|output| {
            output
                .bounds
                .intersect(*grab)
                .map(|bounds| (output, bounds))
        })
        .map(|(output, bounds)| {
            if Instant::now() >= *expires {
                return Err("WGC crop missed its deadline".into());
            }
            let texture = output.texture()?;
            let crop = Rect::new(
                bounds.x - output.bounds.x,
                bounds.y - output.bounds.y,
                bounds.w,
                bounds.h,
            );
            let staging = gpu::stage_rect(&output.dev, &output.context, &texture, Some(crop))
                .map_err(gpu::context("Stage WGC element crop"))?;
            let rgba = gpu::map_staging(
                &output.context,
                &staging,
                DXGI_MODE_ROTATION_IDENTITY,
                &deadline,
            )?;
            Ok(LiveCrop {
                display: output.bounds,
                bounds,
                rgba,
                white: output.white,
                hdr: output.hdr,
            })
        })
        .collect()
}

fn publish_first_frames<T, U>(
    frames: Result<T, String>,
    notify: impl FnOnce(LiveNotice) -> bool,
    request_consent: impl FnOnce() -> U,
) -> Option<(T, U)> {
    match frames {
        Ok(frames) => {
            notify(LiveNotice::Ready(Instant::now())).then(|| (frames, request_consent()))
        }
        Err(error) => {
            notify(LiveNotice::Failed(error));
            None
        }
    }
}

/// Waits for a live worker's native thread to exit, including native thread teardown.
pub fn wait_for_live_worker(
    worker: &JoinHandle<()>,
    timeout: Duration,
) -> windows::core::Result<bool> {
    let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: The JoinHandle keeps the native thread handle valid throughout the wait.
    match unsafe { WaitForSingleObject(HANDLE(worker.as_raw_handle()), ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(windows::core::Error::from_thread()),
    }
}

/// Exits the shot child immediately, leaving DLL shutdown to process teardown.
pub fn terminate_shot_process(code: u32) -> ! {
    // SAFETY: This role owns the process. Its final protocol line has already been flushed.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), code);
        // TerminateProcess does not return when successful on the calling process.
        ExitProcess(code)
    }
}

#[derive(Default)]
struct LatestWindows(Vec<desktop::Window>);

impl LatestWindows {
    fn refresh(&mut self, frame_advanced: bool, sample: impl FnOnce() -> Vec<desktop::Window>) {
        if frame_advanced {
            self.0 = sample();
        }
    }
}

fn refresh_outputs(
    outputs: &mut [Output],
    bounds: Rect,
    windows: &mut LatestWindows,
) -> Result<(), String> {
    let mut advanced = false;
    for output in outputs {
        advanced |= output.drain()?;
    }
    windows.refresh(advanced, || {
        desktop::windows(bounds, Default::default(), Default::default())
    });
    Ok(())
}

fn sample_outputs(
    outputs: &mut [Output],
    targets: &[Rect],
    bounds: Rect,
    latest: &mut LatestWindows,
) -> Frames {
    let start = Instant::now();
    // Retain the latest frame on every output before starting any CPU readback.
    refresh_outputs(outputs, bounds, latest)?;
    let windows = latest.0.clone();
    let frames = outputs
        .iter_mut()
        .filter(|o| targets.contains(&o.bounds))
        .map(|o| o.sample(start))
        .collect::<Result<_, _>>()?;
    Ok(LiveSample { frames, windows })
}

struct Runtime;
impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: This worker owns one successful RoInitialize call.
        unsafe { RoUninitialize() };
    }
}

fn begin(targets: &[Rect]) -> Result<(Vec<Output>, Runtime), String> {
    // SAFETY: DPI and apartment settings are local to this capture worker.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        RoInitialize(RO_INIT_MULTITHREADED).map_err(gpu::context("Live capture apartment"))?;
    }
    let runtime = Runtime;
    pin_capture_runtime()?;
    let mut outputs = open_outputs(targets)?;
    let deadline = Instant::now() + Duration::from_millis(600);
    while outputs.iter().any(|output| output.last.is_none()) {
        if Instant::now() >= deadline {
            return Err("Live capture supplied no frame".into());
        }
        for output in &mut outputs {
            output.drain()?;
        }
        if outputs.iter().any(|output| output.last.is_none()) {
            thread::sleep(Duration::from_millis(5));
        }
    }
    Ok((outputs, runtime))
}

fn pin_capture_runtime() -> Result<(), String> {
    // A native WGC thread can outlive apartment teardown and still execute this DLL's code.
    // Keep the system DLL mapped until the short-lived shot process exits.
    // SAFETY: Load only from System32. With FROM_ADDRESS the loader interprets the module
    // base as an address, not a string. Release our temporary load after the pin attempt.
    unsafe {
        let module = LoadLibraryExW(
            w!("GraphicsCapture.dll"),
            None,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
        .map_err(gpu::context("Load live capture runtime"))?;
        let mut pinned = HMODULE::default();
        let result = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            PCWSTR(module.0.cast()),
            &mut pinned,
        );
        let _ = FreeLibrary(module);
        result.map_err(gpu::context("Keep live capture runtime loaded"))
    }
}

fn use_borderless(status: Option<AppCapabilityAccessStatus>) -> Result<bool, String> {
    match status {
        Some(AppCapabilityAccessStatus::Allowed) => Ok(true),
        Some(AppCapabilityAccessStatus::DeniedByUser) => {
            Err("The user declined borderless live capture".into())
        }
        // Undeclared capability, unavailable API, and system policy leave the Windows border on.
        _ => Ok(false),
    }
}

fn open_outputs(targets: &[Rect]) -> Result<Vec<Output>, String> {
    let whites = gpu::white_levels();
    let mut outputs = Vec::new();
    // SAFETY: The native interfaces are acquired and used only on this capture worker.
    unsafe {
        let dxgi: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(gpu::context("Live DXGI factory"))?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(gpu::context("Live capture factory"))?;
        for ai in 0.. {
            let Ok(adapter) = dxgi.EnumAdapters1(ai) else {
                break;
            };
            let mut device = None;
            for oi in 0.. {
                let Ok(output) = adapter.EnumOutputs(oi) else {
                    break;
                };
                let desc = output
                    .GetDesc()
                    .map_err(gpu::context("Live display bounds"))?;
                let bounds = desktop::physical(desc.DesktopCoordinates);
                if !desc.AttachedToDesktop.as_bool()
                    || !targets.contains(&bounds)
                    || outputs.iter().any(|o: &Output| o.bounds == bounds)
                {
                    continue;
                }
                if device.is_none() {
                    device = Some(gpu::d3d(&adapter)?);
                }
                let (dev, context) = device.as_ref().expect("display device exists");
                let dx: IDXGIDevice = dev.cast().map_err(gpu::context("Live device interface"))?;
                let wdev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)
                    .and_then(|i| i.cast())
                    .map_err(gpu::context("Live WinRT device"))?;
                let item: GraphicsCaptureItem = interop
                    .CreateForMonitor(desc.Monitor)
                    .map_err(gpu::context("Capture live display"))?;
                let size = item.Size().map_err(gpu::context("Live display size"))?;
                if (size.Width, size.Height) != (bounds.w, bounds.h) {
                    return Err("Live display geometry changed".into());
                }
                let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &wdev,
                    DirectXPixelFormat::R16G16B16A16Float,
                    3,
                    size,
                )
                .map_err(gpu::context("Live frame pool"))?;
                let session = pool
                    .CreateCaptureSession(&item)
                    .map_err(gpu::context("Live session"))?;
                let hdr = output
                    .cast::<IDXGIOutput6>()
                    .and_then(|o| o.GetDesc1())
                    .is_ok_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
                let white = if hdr {
                    whites
                        .iter()
                        .find(|(name, _)| *name == desc.DeviceName)
                        .map(|(_, v)| *v)
                        .ok_or("Live HDR display did not report its SDR white")?
                } else {
                    1.0
                };
                let output = Output {
                    bounds,
                    pool,
                    session,
                    dev: dev.clone(),
                    context: context.clone(),
                    white,
                    hdr,
                    last: None,
                };
                output
                    .session
                    .SetIsCursorCaptureEnabled(false)
                    .map_err(gpu::context("Live cursor exclusion"))?;
                output
                    .session
                    .StartCapture()
                    .map_err(gpu::context("Start live capture"))?;
                outputs.push(output);
            }
        }
    }
    if outputs.len() != targets.len() || outputs.is_empty() {
        return Err("Live capture could not open every display".into());
    }
    Ok(outputs)
}

struct Output {
    bounds: Rect,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    dev: ID3D11Device,
    context: ID3D11DeviceContext,
    white: f64,
    hdr: bool,
    last: Option<Direct3D11CaptureFrame>,
}

impl Output {
    fn drain(&mut self) -> Result<bool, String> {
        let mut advanced = false;
        for _ in 0..3 {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    advanced = true;
                    if let Some(old) = self.last.replace(frame) {
                        let _ = old.Close();
                    }
                }
                Err(error) if error.code().is_ok() => break,
                Err(error) => return Err(gpu::context("Read live frame")(error)),
            }
        }
        Ok(advanced)
    }

    fn texture(&self) -> Result<ID3D11Texture2D, String> {
        let frame = self.last.as_ref().ok_or("Live capture supplied no frame")?;
        let size = frame
            .ContentSize()
            .map_err(gpu::context("Live frame size"))?;
        if size.Width != self.bounds.w || size.Height != self.bounds.h {
            return Err("Live display geometry changed".into());
        }
        let surface = frame
            .Surface()
            .map_err(gpu::context("Live frame surface"))?;
        let access = surface
            .cast::<IDirect3DDxgiInterfaceAccess>()
            .map_err(gpu::context("Live surface access"))?;
        // SAFETY: The frame owns the surface until readback completes on this worker.
        unsafe { access.GetInterface() }.map_err(gpu::context("Live texture"))
    }

    fn sample(&mut self, start: Instant) -> Result<LiveFrame, String> {
        let texture = self.texture()?;
        let cancel = AtomicBool::new(false);
        let deadline = gpu::Deadline {
            start,
            cancel: &cancel,
        };
        let rgba = gpu::readback(
            &self.dev,
            &self.context,
            &texture,
            self.bounds,
            DXGI_MODE_ROTATION_IDENTITY,
            &deadline,
        )?;
        Ok(LiveFrame::from_float(
            self.bounds,
            rgba,
            self.white,
            self.hdr,
        ))
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(frame) = self.last.take() {
            let _ = frame.Close();
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pending_borderless_consent_does_not_gate_the_first_live_frame() {
        use super::*;
        let (publish, notice) = mpsc::channel();
        let (allow, consent) = mpsc::channel();
        let worker = thread::spawn(move || {
            publish_first_frames(
                Ok("bordered frame"),
                |event| publish.send(event).is_ok(),
                || consent.recv().unwrap(),
            )
        });
        assert!(matches!(
            notice.recv_timeout(Duration::from_secs(5)),
            Ok(LiveNotice::Ready(_))
        ));
        assert!(!worker.is_finished());
        allow.send(AppCapabilityAccessStatus::Allowed).unwrap();
        assert_eq!(
            worker.join().unwrap(),
            Some(("bordered frame", AppCapabilityAccessStatus::Allowed))
        );
    }

    #[test]
    fn reusing_a_live_frame_preserves_its_window_geometry() {
        use super::*;
        let snapshot = |x| {
            vec![desktop::Window {
                identity: (2, 9),
                rect: Rect::new(x, 0, 10, 10),
                rounded: None,
                pass_through: None,
            }]
        };
        let mut latest = LatestWindows::default();
        latest.refresh(true, || snapshot(3));
        latest.refresh(false, || panic!("resampled geometry for a retained frame"));
        assert_eq!(latest.0[0].rect.x, 3);
        latest.refresh(true, || snapshot(6));
        assert_eq!(latest.0[0].rect.x, 6);
    }

    #[test]
    fn borderless_live_capture_requires_granted_access() {
        use super::*;
        assert_eq!(
            use_borderless(Some(AppCapabilityAccessStatus::Allowed)),
            Ok(true)
        );
        assert!(use_borderless(Some(AppCapabilityAccessStatus::DeniedByUser)).is_err());
    }

    #[test]
    fn undeclared_borderless_access_starts_bordered_live_capture() {
        use super::*;
        for status in [
            None,
            Some(AppCapabilityAccessStatus::NotDeclaredByApp),
            Some(AppCapabilityAccessStatus::DeniedBySystem),
            Some(AppCapabilityAccessStatus::UserPromptRequired),
        ] {
            assert_eq!(use_borderless(status), Ok(false));
        }
    }

    #[test]
    fn half_opacity_keeps_transparent_and_opaque_endpoints() {
        assert_eq!(super::half_opacity(0), 0);
        assert_eq!(super::half_opacity(255), 0x3c00);
        assert!((0x3800..0x3810).contains(&super::half_opacity(128)));
    }

    #[test]
    fn live_hdr_keeps_highlights_and_normalizes_the_other_display() {
        use super::*;
        let display = |x, white, value| LiveFrame {
            bounds: Rect::new(x, 0, 1, 1),
            white,
            hdr: true,
            bgra: Vec::new(),
            rgba: vec![hdr::to_half(value), 0, 0, 0x3c00],
        };
        let frames = [display(-2, 3.0, 4.0), display(0, 1.0, 1.0)];
        let bounds = Rect::new(-2, 0, 3, 1);
        let result = live_hdr(bounds, &frames, &[bounds]).unwrap();
        assert_eq!(result[0], hdr::to_half(4.0));
        assert_eq!(result[4..8], [0; 4]);
        assert_eq!(result[8], hdr::to_half(3.0));
    }

    #[test]
    fn an_hdr_crop_lifts_sdr_display_pixels_from_bgra_when_linear_pixels_are_absent() {
        use super::*;
        let hdr = LiveFrame {
            bounds: Rect::new(-1, 0, 1, 1),
            white: 3.0,
            hdr: true,
            bgra: Vec::new(),
            rgba: vec![hdr::to_half(4.0), 0, 0, 0x3c00],
        };
        let sdr = LiveFrame {
            bounds: Rect::new(0, 0, 1, 1),
            white: 1.0,
            hdr: false,
            bgra: vec![0, 128, 255, 0],
            rgba: Vec::new(),
        };
        let bounds = Rect::new(-1, 0, 2, 1);
        let result = live_hdr(bounds, &[hdr, sdr], &[bounds]).unwrap();
        assert_eq!(
            &result[4..8],
            &[
                hdr::to_half(3.0),
                hdr::to_half(hdr::linear(128) * 3.0),
                0,
                0x3c00
            ]
        );
    }

    #[test]
    fn hdr_reference_uses_display_order_and_accepts_white_one() {
        use super::*;
        let make = |x, white, red| LiveFrame {
            bounds: Rect::new(x, 0, 1, 1),
            white,
            hdr: true,
            bgra: vec![0; 4],
            rgba: vec![hdr::to_half(red), 0, 0, 0x3c00],
        };
        let frames = [make(1, 3.0, 4.0), make(0, 1.0, 2.0)];
        let bounds = Rect::new(0, 0, 2, 1);
        let result = live_hdr_ordered(
            bounds,
            &frames,
            &[bounds],
            &[frames[1].bounds, frames[0].bounds],
        )
        .unwrap();
        assert_eq!(result[0], hdr::to_half(2.0));
        assert_eq!(result[4], hdr::to_half(4.0 / 3.0));
    }

    #[test]
    fn fp16_sdr_frame_does_not_choose_the_hdr_reference_white() {
        use super::*;
        let sdr = LiveFrame {
            bounds: Rect::new(0, 0, 1, 1),
            bgra: vec![0; 4],
            rgba: vec![hdr::to_half(1.0), 0, 0, 0x3c00],
            white: 1.0,
            hdr: false,
        };
        let hdr_frame = LiveFrame {
            bounds: Rect::new(1, 0, 1, 1),
            bgra: vec![0; 4],
            rgba: vec![hdr::to_half(4.0), 0, 0, 0x3c00],
            white: 3.0,
            hdr: true,
        };
        let bounds = Rect::new(0, 0, 2, 1);
        let result = live_hdr(bounds, &[sdr, hdr_frame], &[bounds]).unwrap();
        assert_eq!(result[0], hdr::to_half(3.0));
        assert_eq!(result[4], hdr::to_half(4.0));
    }
}
