//! Deferred desktop duplication and the corresponding GDI comparison sample.

use crate::{
    Capture, Clock, desktop,
    hdr::{Float, LateFrame, Output, rotate},
};
use mdcap_model::geom::Rect;
use std::{
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::Display::*,
        Foundation::{ERROR_SUCCESS, HLOCAL, HMODULE, LocalFree},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::{DEVMODE_DISPLAY_ORIENTATION, DMDO_90, DMDO_180, DMDO_270},
        },
        System::{
            Power::*,
            SystemInformation::GetTickCount,
            SystemServices::{GUID_VIDEO_POWERDOWN_TIMEOUT, GUID_VIDEO_SUBGROUP},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
        },
    },
    core::{GUID, Interface},
};

const LIMIT: Duration = Duration::from_millis(400);

/// The consumer side of one background capture.
pub struct GpuJob(mpsc::Receiver<(Instant, Result<LateFrame, String>)>);

/// Cancels a pending GPU capture when its overlay is dismissed or unwinds.
pub struct GpuCancel {
    cancelled: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
}

impl GpuCancel {
    /// Stops work at the next native checkpoint.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Reports whether the owner has withdrawn this request.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Reports whether the native thread has returned and released its resources.
    pub fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }
}

impl Drop for GpuCancel {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl GpuJob {
    /// Starts acquisition after the durable original. A test may supply a verified awake display.
    pub fn start(display: Rect, display_verified_awake: bool) -> (Self, GpuCancel) {
        Self::spawn(move |time| acquire_desktop(display, display_verified_awake, time))
    }

    fn spawn(
        work: impl FnOnce(Deadline<'_>) -> Result<LateFrame, String> + Send + 'static,
    ) -> (Self, GpuCancel) {
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancelled);
        let (send, receive) = mpsc::channel();
        let start = Instant::now();
        let worker = thread::spawn(move || {
            let result = work(Deadline {
                start,
                cancel: &token,
            });
            let _ = send.send((Instant::now(), result));
        });
        (Self(receive), GpuCancel { cancelled, worker })
    }

    /// Waits off the interface thread. Frames completed after the confirm deadline are ignored.
    pub fn until(self, deadline: Instant) -> Result<LateFrame, String> {
        let (completed, result) = self
            .0
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => "GPU frame missed the confirm deadline",
                mpsc::RecvTimeoutError::Disconnected => "GPU capture worker stopped",
            })?;
        if completed > deadline {
            return Err("GPU frame missed the confirm deadline".into());
        }
        result
    }
}

/// Time since real input and the current display-idle limit, when available.
pub fn display_idle_ms() -> Option<(u32, Option<u32>)> {
    // SAFETY: These calls read the active power scheme and session input timestamp.
    // PowerGetActiveScheme allocates the GUID; LocalFree releases it on the same path.
    unsafe {
        let mut input = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            ..Default::default()
        };
        if !GetLastInputInfo(&mut input).as_bool() {
            return None;
        }
        let idle = GetTickCount().wrapping_sub(input.dwTime);
        let mut scheme = ptr::null_mut::<GUID>();
        if PowerGetActiveScheme(None, &mut scheme) != ERROR_SUCCESS || scheme.is_null() {
            return Some((idle, None));
        }
        let mut source = SYSTEM_POWER_STATUS::default();
        let mut seconds = 0;
        let (group, setting) = (GUID_VIDEO_SUBGROUP, GUID_VIDEO_POWERDOWN_TIMEOUT);
        let args = (
            Some(scheme.cast_const()),
            Some(&raw const group),
            Some(&raw const setting),
        );
        let ok = if GetSystemPowerStatus(&mut source).is_ok() && source.ACLineStatus == 0 {
            PowerReadDCValueIndex(None, args.0, args.1, args.2, &mut seconds) == 0
        } else {
            PowerReadACValueIndex(None, args.0, args.1, args.2, &mut seconds) == ERROR_SUCCESS
        };
        let _ = LocalFree(Some(HLOCAL(scheme.cast())));
        Some((
            idle,
            (ok && seconds != 0).then(|| seconds.saturating_mul(1_000)),
        ))
    }
}

pub(crate) struct Deadline<'a> {
    pub(crate) start: Instant,
    pub(crate) cancel: &'a AtomicBool,
}

impl Deadline<'_> {
    pub(crate) fn remaining(&self) -> Result<Duration, String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err("GPU capture cancelled".into());
        }
        LIMIT
            .checked_sub(self.start.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| "GPU step exceeded 400 ms".into())
    }
}

impl<'a> Deadline<'a> {
    pub(crate) fn expires_at(expires: Instant, cancel: &'a AtomicBool) -> Self {
        let expires = expires.min(Instant::now() + LIMIT);
        Self {
            start: expires - LIMIT,
            cancel,
        }
    }
}

fn acquire_desktop(
    expected: Rect,
    display_verified_awake: bool,
    time: Deadline<'_>,
) -> Result<LateFrame, String> {
    time.remaining()?;
    // SAFETY: DuplicateOutput1 needs per-monitor awareness on its calling thread.
    // The UI's DPI context does not carry over to this worker.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if !display_verified_awake
        && let Some((idle, Some(limit))) = display_idle_ms()
        && idle >= limit
    {
        return Err(format!(
            "display idle timeout passed ({idle} ms idle, limit {limit} ms)"
        ));
    }
    desktop::check_input_desktop().map_err(context("GPU input desktop"))?;
    let clock = Clock::new().map_err(context("QPC"))?;
    let whites = white_levels();
    let mut skipped = Skipped::default();
    // SAFETY: COM interfaces are owned and used only on this worker. All out pointers are local.
    unsafe {
        time.remaining()?;
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(context("CreateDXGIFactory1"))?;
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            adapter_index += 1;
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                output_index += 1;
                time.remaining()?;
                let output: IDXGIOutput6 = output.cast().map_err(context("DXGI output"))?;
                let desc = output.GetDesc1().map_err(context("GetDesc1"))?;
                let rect = desktop::physical(desc.DesktopCoordinates);
                if !desc.AttachedToDesktop.as_bool() || expected != rect {
                    continue;
                }
                if desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
                    return Ok(LateFrame {
                        acquired_qpc: None,
                        outputs: vec![Output {
                            rect,
                            gdi: Vec::new(),
                            float: None,
                        }],
                        elapsed_ms: time.start.elapsed().as_millis(),
                        pointer_frames: skipped.pointer,
                        unclear_frames: skipped.unclear,
                        sampled_at: Instant::now(),
                    });
                }
                let white = whites
                    .iter()
                    .find(|(name, _)| *name == desc.DeviceName)
                    .map(|(_, white)| *white)
                    .ok_or("DisplayConfig did not supply the SDR white level")?;
                time.remaining()?;
                let (device, ctx) = d3d(&adapter)?;
                time.remaining()
                    .map_err(|e| format!("{e} creating D3D11 device"))?;
                // DXGI requires the common BGRA format in the list. Readback still rejects
                // any negotiated format other than FP16 for an HDR output.
                let dup = output
                    .DuplicateOutput1(
                        &device,
                        0,
                        &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM],
                    )
                    .map_err(context("DuplicateOutput1 refused"))?;
                let opened = time.start.elapsed().as_millis();
                let acquired = image(&dup, &time, &mut skipped).map_err(|e| {
                    format!(
                        "{e} acquiring desktop image (opened at {opened} ms, {} pointer-only, {} unclear)",
                        skipped.pointer, skipped.unclear
                    )
                })?;
                let acquired_qpc = Some(clock.now());
                time.remaining()?;
                let gdi = late_gdi(clock, rect)?;
                let sampled_at = Instant::now();
                desktop::check_input_desktop().map_err(context("Comparison input desktop"))?;
                let rgba = readback(&device, &ctx, &acquired.texture, rect, desc.Rotation, &time)
                    .map_err(|e| {
                    format!(
                        "{e} reading FP16 after {} ms",
                        time.start.elapsed().as_millis()
                    )
                })?;
                time.remaining()?;
                return Ok(LateFrame {
                    acquired_qpc,
                    outputs: vec![Output {
                        rect,
                        gdi,
                        float: Some(Float { rgba, white }),
                    }],
                    elapsed_ms: time.start.elapsed().as_millis(),
                    pointer_frames: skipped.pointer,
                    unclear_frames: skipped.unclear,
                    sampled_at,
                });
            }
        }
    }
    Err("Display topology changed during the GPU capture".into())
}

fn late_gdi(clock: Clock, rect: Rect) -> Result<Vec<u32>, String> {
    let copy = Capture::take_rect(clock, rect).map_err(context("Comparison BitBlt"))?;
    copy.flush(clock).map_err(context("Comparison GdiFlush"))?;
    Ok(copy.pixels().to_vec())
}

pub(crate) fn context(what: &str) -> impl FnOnce(windows::core::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

pub(crate) fn d3d(adapter: &IDXGIAdapter1) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let (mut dev, mut ctx) = (None, None);
    // SAFETY: Win32 writes the two owned interfaces to these local variables.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .map_err(context("D3D11CreateDevice"))?;
    }
    dev.zip(ctx)
        .ok_or_else(|| "D3D11 did not return a device and context".into())
}

pub(crate) struct Acquired {
    dup: Option<IDXGIOutputDuplication>,
    pub(crate) texture: ID3D11Texture2D,
}

impl Acquired {
    pub(crate) fn release(mut self) -> windows::core::Result<()> {
        self.release_frame()
    }

    fn release_frame(&mut self) -> windows::core::Result<()> {
        // SAFETY: This object owns exactly one acquired frame.
        match self.dup.take() {
            Some(dup) => unsafe { dup.ReleaseFrame() },
            None => Ok(()),
        }
    }
}

impl Drop for Acquired {
    fn drop(&mut self) {
        let _ = self.release_frame();
    }
}

/// One `AcquireNextFrame` result. `Image` carries the frame and its `LastPresentTime`.
pub(crate) enum ImageStatus<F = Acquired> {
    Image(F, u64),
    /// A frame with neither a present time nor accumulated frames: only the pointer changed.
    PointerOnly,
    /// A frame without an image whose metadata disagrees: a present time with no accumulated
    /// frames, or accumulated frames with no present time. It is not an image, and it is not
    /// proof that nothing was presented either.
    Unclear,
    /// The wait timed out: nothing new since the last acquisition.
    Empty,
}

/// A pointer-only acquisition is not a desktop image, even on the first acquisition.
pub(crate) fn carries_image(last_present: i64, accumulated: u32) -> bool {
    last_present != 0 && accumulated > 0
}

/// Classifies a frame that does not [carry an image](carries_image). Only a frame with neither a
/// present time nor accumulated frames is pointer-only; the mixed pairs are [`ImageStatus::Unclear`].
pub(crate) fn without_image<F>(last_present: i64, accumulated: u32) -> ImageStatus<F> {
    if last_present == 0 && accumulated == 0 {
        ImageStatus::PointerOnly
    } else {
        ImageStatus::Unclear
    }
}

pub(crate) fn image_once(
    dup: &IDXGIOutputDuplication,
    timeout: u32,
) -> windows::core::Result<ImageStatus> {
    image_once_phased(dup, timeout, &mut |_| {})
}

/// Like [`image_once`], naming each native step for the standby crash marker first.
pub(crate) fn image_once_phased(
    dup: &IDXGIOutputDuplication,
    timeout: u32,
    phase: &mut dyn FnMut(&str),
) -> windows::core::Result<ImageStatus> {
    let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
    let mut resource = None;
    phase("acquire");
    // SAFETY: The caller serializes acquisition and release. The output buffers are writable.
    unsafe {
        match dup.AcquireNextFrame(timeout, &mut info, &mut resource) {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(ImageStatus::Empty),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        if !carries_image(info.LastPresentTime, info.AccumulatedFrames) {
            phase("release");
            dup.ReleaseFrame()?;
            return Ok(without_image(info.LastPresentTime, info.AccumulatedFrames));
        }
        let texture = resource
            .ok_or_else(|| {
                windows::core::Error::new(DXGI_ERROR_INVALID_CALL, "DXGI returned no texture")
            })
            .and_then(|resource| resource.cast());
        match texture {
            Ok(texture) => Ok(ImageStatus::Image(
                Acquired {
                    dup: Some(dup.clone()),
                    texture,
                },
                info.LastPresentTime as u64,
            )),
            Err(error) => {
                phase("release");
                let _ = dup.ReleaseFrame();
                Err(error)
            }
        }
    }
}

/// Frames without an image that an acquisition loop skipped, counted by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Skipped {
    /// True pointer-only frames.
    pub pointer: u32,
    /// Frames with mixed metadata ([`ImageStatus::Unclear`]).
    pub unclear: u32,
}

impl Skipped {
    fn note<F>(&mut self, status: &ImageStatus<F>) {
        match status {
            ImageStatus::PointerOnly => self.pointer += 1,
            ImageStatus::Unclear => self.unclear += 1,
            ImageStatus::Empty | ImageStatus::Image(..) => {}
        }
    }
}

pub(crate) fn image(
    dup: &IDXGIOutputDuplication,
    deadline: &Deadline<'_>,
    skipped: &mut Skipped,
) -> Result<Acquired, String> {
    let mut first = true;
    loop {
        let remaining = deadline.remaining()?;
        let timeout = if first {
            0
        } else {
            remaining.as_millis().min(20) as u32
        };
        first = false;
        let status = image_once(dup, timeout).map_err(context("AcquireNextFrame"))?;
        skipped.note(&status);
        match status {
            ImageStatus::Empty | ImageStatus::PointerOnly | ImageStatus::Unclear => {}
            ImageStatus::Image(frame, _) => {
                deadline.remaining()?;
                return Ok(frame);
            }
        }
    }
}

pub(crate) fn readback(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    rect: Rect,
    rotation: DXGI_MODE_ROTATION,
    deadline: &Deadline<'_>,
) -> Result<Vec<u16>, String> {
    readback_as(
        dev,
        ctx,
        tex,
        rect,
        rotation,
        deadline,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
    )
}

fn readback_as<T: Copy + Default>(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    rect: Rect,
    rotation: DXGI_MODE_ROTATION,
    deadline: &Deadline<'_>,
    format: DXGI_FORMAT,
) -> Result<Vec<T>, String> {
    // SAFETY: The acquired texture remains valid throughout the staging copy. Map is paired with Unmap.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        let turns = turns(rotation)?;
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let (out_w, out_h) = if turns % 2 == 0 { (w, h) } else { (h, w) };
        if desc.Format != format || (out_w, out_h) != (rect.w as usize, rect.h as usize) {
            return Err("GPU texture format or dimensions did not match the display".into());
        }
        deadline.remaining()?;
        let staging = stage(dev, ctx, tex).map_err(context("Create staging texture"))?;
        map_staging(ctx, &staging, rotation, deadline)
    }
}

/// Queues a copy of `tex` into a new CPU-readable texture, so the source can be released at once.
pub(crate) fn stage(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
) -> windows::core::Result<ID3D11Texture2D> {
    stage_rect(dev, ctx, tex, None)
}

pub(crate) fn stage_rect(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    crop: Option<Rect>,
) -> windows::core::Result<ID3D11Texture2D> {
    // SAFETY: The source texture is live while the copy is queued.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        let mut desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            MiscFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..desc
        };
        if let Some(crop) = crop {
            if desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT
                || Rect::new(0, 0, desc.Width as i32, desc.Height as i32).intersect(crop)
                    != Some(crop)
            {
                return Err(windows::core::Error::new(
                    DXGI_ERROR_INVALID_CALL,
                    "Invalid staging crop",
                ));
            }
            desc.Width = crop.w as u32;
            desc.Height = crop.h as u32;
        }
        let mut staging = None;
        dev.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging: ID3D11Texture2D = staging.ok_or_else(|| {
            windows::core::Error::new(DXGI_ERROR_INVALID_CALL, "No staging texture")
        })?;
        if let Some(crop) = crop {
            let source = D3D11_BOX {
                left: crop.x as u32,
                top: crop.y as u32,
                front: 0,
                right: crop.right() as u32,
                bottom: crop.bottom() as u32,
                back: 1,
            };
            ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, Some(&source));
        } else {
            ctx.CopyResource(&staging, tex);
        }
        ctx.Flush();
        Ok(staging)
    }
}

/// Reads a staging texture filled by [`stage`], checking the deadline while the copy drains.
pub(crate) fn map_staging<T: Copy + Default>(
    ctx: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    rotation: DXGI_MODE_ROTATION,
    deadline: &Deadline<'_>,
) -> Result<Vec<T>, String> {
    // SAFETY: The staging texture is CPU-readable. Map is paired with Unmap.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        staging.GetDesc(&mut desc);
        let turns = turns(rotation)?;
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let mut result = vec![
            T::default();
            w.checked_mul(h)
                .and_then(|n| n.checked_mul(4))
                .ok_or("Oversized display")?
        ];
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        loop {
            deadline.remaining()?;
            match ctx.Map(
                staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut map),
            ) {
                Ok(()) => break,
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(e) => return Err(context("Readback map")(e)),
            }
        }
        for (y, row) in result.chunks_exact_mut(w * 4).enumerate() {
            if y % 32 == 0
                && let Err(error) = deadline.remaining()
            {
                ctx.Unmap(staging, 0);
                return Err(error);
            }
            ptr::copy_nonoverlapping(
                (map.pData.cast::<u8>()).add(y * map.RowPitch as usize),
                row.as_mut_ptr().cast(),
                std::mem::size_of_val(row),
            );
        }
        ctx.Unmap(staging, 0);
        deadline.remaining()?;
        Ok(rotate(result, w, h, turns))
    }
}

fn turns(rotation: DXGI_MODE_ROTATION) -> Result<u8, String> {
    Ok(match rotation {
        DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED => 0,
        DXGI_MODE_ROTATION_ROTATE90 => 1,
        DXGI_MODE_ROTATION_ROTATE180 => 2,
        DXGI_MODE_ROTATION_ROTATE270 => 3,
        _ => return Err("Unexpected output rotation".into()),
    })
}

/// Checks an acquired texture against the display before it is staged.
pub(crate) fn matches_display(
    tex: &ID3D11Texture2D,
    rect: Rect,
    rotation: DXGI_MODE_ROTATION,
    format: DXGI_FORMAT,
) -> Result<(), String> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: The texture is live and GetDesc writes the local descriptor.
    unsafe { tex.GetDesc(&mut desc) };
    let (w, h) = (desc.Width as usize, desc.Height as usize);
    let (out_w, out_h) = if turns(rotation)? % 2 == 0 {
        (w, h)
    } else {
        (h, w)
    };
    if desc.Format != format || (out_w, out_h) != (rect.w as usize, rect.h as usize) {
        return Err("GPU texture format or dimensions did not match the display".into());
    }
    Ok(())
}

fn display_paths() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    // SAFETY: DisplayConfig writes to the initialized buffers of the supplied lengths.
    unsafe {
        let (mut path_count, mut mode_count) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            != ERROR_SUCCESS
        {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        Some((paths, modes))
    }
}

fn sdr_white(path: &DISPLAYCONFIG_PATH_INFO) -> Option<f64> {
    let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
    white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
    white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
    white.header.adapterId = path.targetInfo.adapterId;
    white.header.id = path.targetInfo.id;
    // SAFETY: The header describes the initialized structure the API writes to.
    (unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 && white.SDRWhiteLevel != 0)
        .then_some(f64::from(white.SDRWhiteLevel) / 1000.0)
}

pub(crate) fn white_levels() -> Vec<([u16; 32], f64)> {
    let Some((paths, _)) = display_paths() else {
        return Vec::new();
    };
    paths
        .iter()
        .filter_map(|path| {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = path.sourceInfo.adapterId;
            src.header.id = path.sourceInfo.id;
            // SAFETY: The header describes the initialized structure the API writes to.
            if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } != 0 {
                return None;
            }
            Some((src.viewGdiDeviceName, sdr_white(path)?))
        })
        .collect()
}

/// A recorded display's state in a single active DisplayConfig snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RecordingDisplaySample {
    Present { white: Option<f64> },
    GeometryChanged,
    Missing,
    Unavailable,
}

/// Identity and fixed canvas of the monitor bound when the take starts.
pub struct RecordingDisplay {
    device_path: [u16; 128],
    size: (u32, u32),
    rotation: DISPLAYCONFIG_ROTATION,
}

impl RecordingDisplay {
    pub(crate) fn new(
        device_path: [u16; 128],
        bounds: Rect,
        orientation: DEVMODE_DISPLAY_ORIENTATION,
    ) -> Self {
        let rotation = match orientation {
            DMDO_90 => DISPLAYCONFIG_ROTATION_ROTATE90,
            DMDO_180 => DISPLAYCONFIG_ROTATION_ROTATE180,
            DMDO_270 => DISPLAYCONFIG_ROTATION_ROTATE270,
            _ => DISPLAYCONFIG_ROTATION_IDENTITY,
        };
        Self {
            device_path,
            size: (bounds.w as u32, bounds.h as u32),
            rotation,
        }
    }

    /// Reads one active topology snapshot independently of desktop position.
    pub fn sample(&self) -> RecordingDisplaySample {
        let Some((paths, modes)) = display_paths() else {
            return RecordingDisplaySample::Unavailable;
        };
        self.sample_paths(&paths, &modes, target_device_path, sdr_white)
    }

    fn sample_paths(
        &self,
        paths: &[DISPLAYCONFIG_PATH_INFO],
        modes: &[DISPLAYCONFIG_MODE_INFO],
        device_path: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> Option<[u16; 128]>,
        white: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> Option<f64>,
    ) -> RecordingDisplaySample {
        use RecordingDisplaySample::*;
        let mut unavailable = false;
        for path in paths {
            let Some(current) = device_path(path) else {
                unavailable = true;
                continue;
            };
            if !device_paths_match(&self.device_path, &current) {
                continue;
            }
            if path.targetInfo.rotation != self.rotation {
                return GeometryChanged;
            }
            // SAFETY: Without QDC_VIRTUAL_MODE_AWARE the source union stores modeInfoIdx.
            let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
            let Some(mode) = modes
                .get(index as usize)
                .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            else {
                return Unavailable;
            };
            // SAFETY: infoType identifies sourceMode as the active member.
            let source = unsafe { mode.Anonymous.sourceMode };
            return if (source.width, source.height) == self.size {
                Present { white: white(path) }
            } else {
                GeometryChanged
            };
        }
        if unavailable { Unavailable } else { Missing }
    }
}

fn target_device_path(path: &DISPLAYCONFIG_PATH_INFO) -> Option<[u16; 128]> {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    name.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    name.header.adapterId = path.targetInfo.adapterId;
    name.header.id = path.targetInfo.id;
    // SAFETY: The header describes the initialized structure the API writes to.
    let found = unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0;
    (found && name.monitorDevicePath[0] != 0).then_some(name.monitorDevicePath)
}

fn device_paths_match(left: &[u16], right: &[u16]) -> bool {
    let fold = |c: u16| u8::try_from(c).map_or(c, |c| u16::from(c.to_ascii_lowercase()));
    left.iter()
        .copied()
        .take_while(|&c| c != 0)
        .map(fold)
        .eq(right.iter().copied().take_while(|&c| c != 0).map(fold))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_follows_the_device_when_monitors_are_rearranged() {
        use RecordingDisplaySample::*;
        use windows::Win32::{Foundation::POINTL, Graphics::Gdi::DMDO_DEFAULT};

        fn mode(x: i32, y: i32, width: u32, height: u32) -> DISPLAYCONFIG_MODE_INFO {
            DISPLAYCONFIG_MODE_INFO {
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                    sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                        width,
                        height,
                        position: POINTL { x, y },
                        ..Default::default()
                    },
                },
                ..Default::default()
            }
        }
        let mut primary = [0; 128];
        primary[..3].copy_from_slice(&[b'A' as u16, b'B' as u16, b'C' as u16]);
        let mut lower = primary;
        lower[0] = b'a' as u16;
        let mut other = primary;
        other[0] = b'z' as u16;
        let display = RecordingDisplay::new(primary, Rect::new(0, 0, 1920, 1080), DMDO_DEFAULT);
        let mut path = DISPLAYCONFIG_PATH_INFO::default();
        path.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
        let mut replacement = path;
        replacement.targetInfo.id = 2;
        replacement.sourceInfo.Anonymous.modeInfoIdx = 1;
        let lookup = |path: &DISPLAYCONFIG_PATH_INFO| {
            Some(if path.targetInfo.id == 2 {
                other
            } else {
                lower
            })
        };
        let white = |_: &DISPLAYCONFIG_PATH_INFO| Some(2.0);
        assert_eq!(
            display.sample_paths(
                &[replacement, path],
                &[mode(-1920, 2160, 1920, 1080), mode(0, 0, 1920, 1080)],
                lookup,
                white
            ),
            Present { white: Some(2.0) },
        );
        assert_eq!(
            display.sample_paths(
                &[replacement],
                &[mode(-1920, 2160, 1920, 1080), mode(0, 0, 1920, 1080)],
                lookup,
                white
            ),
            Missing,
        );
        assert_eq!(
            display.sample_paths(&[path], &[mode(0, 0, 1280, 720)], lookup, white),
            GeometryChanged,
        );
        path.targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE180;
        assert_eq!(
            display.sample_paths(&[path], &[mode(0, 0, 1920, 1080)], lookup, white),
            GeometryChanged,
        );
    }

    #[test]
    fn skipped_frames_count_pointer_only_and_unclear_apart() {
        let mut skipped = Skipped::default();
        for status in [
            ImageStatus::PointerOnly,
            without_image(0, 0),
            without_image(42, 0),
            without_image(0, 1),
            ImageStatus::Empty,
            ImageStatus::Image((), 5),
        ] {
            skipped.note(&status);
        }
        assert_eq!(
            skipped,
            Skipped {
                pointer: 2,
                unclear: 2
            }
        );
    }

    #[test]
    fn a_pointer_only_first_frame_does_not_carry_the_desktop() {
        assert!(!carries_image(0, 0));
        assert!(carries_image(42, 1));
        assert!(carries_image(42, 2));
        assert!(!carries_image(42, 0));
        // A zero present time means only the pointer moved.
        assert!(!carries_image(0, 1));
    }

    #[test]
    fn cancellation_and_elapsed_budget_stop_new_gpu_commands() {
        let cancel = AtomicBool::new(false);
        let active = Deadline {
            start: Instant::now(),
            cancel: &cancel,
        };
        assert!(active.remaining().is_ok());
        let expired = Deadline {
            start: Instant::now() - LIMIT,
            cancel: &cancel,
        };
        assert!(expired.remaining().unwrap_err().contains("400 ms"));
        cancel.store(true, Ordering::Release);
        assert!(active.remaining().unwrap_err().contains("cancelled"));
    }

    #[test]
    fn explicit_cancellation_keeps_native_completion_observable() {
        let (release, wait) = mpsc::channel();
        let (job, control) = GpuJob::spawn(move |time| {
            wait.recv().unwrap();
            time.remaining()?;
            Err("native work unexpectedly continued".into())
        });
        assert!(!control.is_cancelled());
        assert!(!control.is_finished());
        control.cancel();
        assert!(control.is_cancelled());
        assert!(!control.is_finished());
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            job.until(deadline).err().as_deref(),
            Some("GPU capture cancelled")
        );
        while !control.is_finished() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
    }

    #[test]
    fn dropping_the_consumer_guard_cancels_inflight_capture_at_the_next_checkpoint() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (continue_tx, continue_rx) = mpsc::channel();
        let (job, guard) = GpuJob::spawn(move |time| {
            entered_tx.send(()).unwrap();
            continue_rx.recv().unwrap();
            time.remaining()?;
            Err("readback should not have started".into())
        });
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(guard);
        continue_tx.send(()).unwrap();
        assert_eq!(
            job.until(Instant::now() + Duration::from_secs(1))
                .err()
                .as_deref(),
            Some("GPU capture cancelled")
        );
    }

    #[test]
    fn confirmation_ignores_a_frame_that_completed_after_its_deadline() {
        let cutoff = Instant::now();
        let (tx, rx) = mpsc::channel();
        tx.send((cutoff + Duration::from_millis(1), Err("late".into())))
            .unwrap();
        assert_eq!(
            GpuJob(rx).until(cutoff).err().as_deref(),
            Some("GPU frame missed the confirm deadline")
        );
        let (tx, rx) = mpsc::channel();
        tx.send((
            cutoff - Duration::from_millis(1),
            Err("earlier refusal".into()),
        ))
        .unwrap();
        assert_eq!(
            GpuJob(rx).until(cutoff).err().as_deref(),
            Some("earlier refusal")
        );
    }
}
