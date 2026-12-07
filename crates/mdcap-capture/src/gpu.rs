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
    let mut pointer_frames = 0;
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
                        pointer_frames,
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
                let acquired = image(&dup, &time, &mut pointer_frames).map_err(|e| {
                    format!("{e} acquiring desktop image (opened at {opened} ms, {pointer_frames} pointer-only)")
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
                    pointer_frames,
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
            if std::env::var_os("MDCAP_D3D_PREVENT_THREADING").is_some() {
                D3D11_CREATE_DEVICE_BGRA_SUPPORT
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS
            } else {
                D3D11_CREATE_DEVICE_BGRA_SUPPORT
            },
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

pub(crate) enum ImageStatus {
    Image(Acquired, u64),
    PointerOnly,
    Empty,
}

/// Whether an acquired frame carries a desktop image. A duplication's first frame is the whole
/// desktop even when nothing has presented since it opened, which DXGI reports as a zero
/// LastPresentTime on a static desktop.
pub(crate) fn carries_image(last_present: i64, first: bool) -> bool {
    last_present != 0 || first
}

pub(crate) fn image_once(
    dup: &IDXGIOutputDuplication,
    timeout: u32,
) -> windows::core::Result<ImageStatus> {
    image_once_as(dup, timeout, false)
}

/// Like [`image_once`], for the first acquisition after the duplication opened.
pub(crate) fn image_once_as(
    dup: &IDXGIOutputDuplication,
    timeout: u32,
    first: bool,
) -> windows::core::Result<ImageStatus> {
    let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
    let mut resource = None;
    // SAFETY: The caller serializes acquisition and release. The output buffers are writable.
    unsafe {
        match dup.AcquireNextFrame(timeout, &mut info, &mut resource) {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(ImageStatus::Empty),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        if !carries_image(info.LastPresentTime, first) {
            dup.ReleaseFrame()?;
            return Ok(ImageStatus::PointerOnly);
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
                let _ = dup.ReleaseFrame();
                Err(error)
            }
        }
    }
}

pub(crate) fn image(
    dup: &IDXGIOutputDuplication,
    deadline: &Deadline<'_>,
    pointers: &mut u32,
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
        match image_once(dup, timeout).map_err(context("AcquireNextFrame"))? {
            ImageStatus::Empty => {}
            ImageStatus::PointerOnly => *pointers += 1,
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
    // SAFETY: The source texture is live while the copy is queued.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        let desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            MiscFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..desc
        };
        let mut staging = None;
        dev.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging: ID3D11Texture2D = staging.ok_or_else(|| {
            windows::core::Error::new(DXGI_ERROR_INVALID_CALL, "No staging texture")
        })?;
        ctx.CopyResource(&staging, tex);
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

pub(crate) fn white_levels() -> Vec<([u16; 32], f64)> {
    // SAFETY: DisplayConfig receives the documented buffers and writes into initialized structures.
    unsafe {
        let (mut count, mut modes) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut count, &mut modes)
            != ERROR_SUCCESS
        {
            return Vec::new();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); count as usize];
        let mut mode_info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut count,
            paths.as_mut_ptr(),
            &mut modes,
            mode_info.as_mut_ptr(),
            None,
        ) != ERROR_SUCCESS
        {
            return Vec::new();
        }
        paths.truncate(count as usize);
        paths
            .iter()
            .filter_map(|path| {
                let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
                src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
                src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
                src.header.adapterId = path.sourceInfo.adapterId;
                src.header.id = path.sourceInfo.id;
                if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                    return None;
                }
                let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
                white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
                white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
                white.header.adapterId = path.targetInfo.adapterId;
                white.header.id = path.targetInfo.id;
                if DisplayConfigGetDeviceInfo(&mut white.header) != 0 || white.SDRWhiteLevel == 0 {
                    return None;
                }
                Some((
                    src.viewGdiDeviceName,
                    f64::from(white.SDRWhiteLevel) / 1000.0,
                ))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_frame_with_no_present_time_still_carries_the_desktop() {
        assert!(carries_image(0, true));
        assert!(carries_image(42, true));
        assert!(carries_image(42, false));
        // Later, a zero present time means only the pointer moved.
        assert!(!carries_image(0, false));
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
