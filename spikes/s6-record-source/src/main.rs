mod capture;
#[allow(dead_code)]
#[path = "../../s4-encoder/src/gpu.rs"]
mod gpu;
mod hdr;
mod motion;
mod telemetry;
#[path = "../../s4-encoder/src/timing.rs"]
mod timing;

use std::{path::Path, time::Duration};
use windows::{
    core::*,
    Win32::{
        Devices::Display::*,
        Foundation::ERROR_SUCCESS,
        Graphics::{
            Dxgi::{Common::*, *},
            Gdi::*,
        },
        Media::MediaFoundation::*,
        System::WinRT::*,
        UI::HiDpi::*,
    },
};

struct Config {
    fps: u32,
    size: (u32, u32),
}

fn fail(message: &str) -> Error {
    Error::new(HRESULT(0x80004005u32 as i32), message)
}

fn stage<T>(result: Result<T>, name: &str) -> Result<T> {
    result.map_err(|e| Error::new(e.code(), format!("{name}: {e}")))
}

unsafe fn display(gpu: &gpu::Gpu) -> Result<IDXGIOutput6> {
    let dx: IDXGIDevice = gpu.device.cast()?;
    let adapter = dx.GetAdapter()?;
    let output: IDXGIOutput6 = adapter.EnumOutputs(0)?.cast()?;
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(gpu.display.Monitor, &mut monitor).as_bool() || monitor.dwFlags & 1 == 0 {
        return Err(fail(
            "S4's adapter/output does not correspond to the primary monitor",
        ));
    }
    let desc = output.GetDesc1()?;
    let adapter = adapter.GetDesc()?;
    println!(
        "primary rect={:?} rotation={:?} output_color_space={:?} bits={} adapter_luid={:x}:{:x}",
        desc.DesktopCoordinates,
        desc.Rotation,
        desc.ColorSpace,
        desc.BitsPerColor,
        adapter.AdapterLuid.HighPart,
        adapter.AdapterLuid.LowPart
    );
    if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
        return Err(fail("this probe expects an unrotated display"));
    }
    Ok(output)
}

unsafe fn display_config(gpu: &gpu::Gpu) -> Result<f32> {
    let (mut path_count, mut mode_count) = (0, 0);
    if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        != ERROR_SUCCESS
    {
        return Err(fail("get active display buffer sizes"));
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
        return Err(fail("query active display paths"));
    }
    for path in &paths[..path_count as usize] {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        };
        if DisplayConfigGetDeviceInfo(&mut source.header) != 0
            || source.viewGdiDeviceName != gpu.display.DeviceName
        {
            continue;
        }
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
        white.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        };
        if DisplayConfigGetDeviceInfo(&mut white.header) != 0 {
            return Err(fail("read the primary display's SDR white"));
        }
        let white_nits = white.SDRWhiteLevel as f32 * 0.08;
        let hz = path.targetInfo.refreshRate;
        println!(
            "display_refresh={}/{} sdr_white_nits={white_nits:.2}",
            hz.Numerator, hz.Denominator
        );
        return Ok(white_nits);
    }
    Err(fail("no active path matched the primary display GDI name"))
}

unsafe fn run() -> Result<()> {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    RoInitialize(RO_INIT_MULTITHREADED)?;
    MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    let args: Vec<_> = std::env::args().skip(1).collect();
    let seconds = |s: &str| -> Result<Duration> {
        let n = s
            .parse::<u64>()
            .map_err(|_| fail("expected duration in seconds"))?;
        if !(1..=120).contains(&n) {
            return Err(fail("expected duration 1–120 seconds"));
        }
        Ok(Duration::from_secs(n))
    };
    let result = (|| {
        let gpu = stage(gpu::Gpu::new(), "create display D3D11 device")?;
        let output = display(&gpu)?;
        let display_white = display_config(&gpu);
        match args.as_slice() {
            [mode] if mode == "display-info" => display_white.map(|_| ()),
            [mode, duration, trace] if mode == "motion" || mode == "motion-window" =>
                motion::run(&gpu, seconds(duration)?, Path::new(trace), mode == "motion-window"),
            [mode, backend, target, duration, trace] if mode == "capture" =>
                capture::run(&gpu, &output, backend, target, seconds(duration)?, Path::new(trace)),
            [mode, backend, duration, trace, white] if mode == "hdr" => {
                let white = if white == "auto" { display_white? } else {
                    white.parse::<f32>().map_err(|_| fail("expected SDR white in nits or auto"))?
                };
                if !white.is_finite() || white < 80. {
                    return Err(fail("expected SDR white of at least 80 nits"));
                }
                hdr::run(&gpu, &output, backend, seconds(duration)?, Path::new(trace), white)
            }
            _ => Err(fail("motion|motion-window SECONDS TRACE | capture wgc|dup display|region|window SECONDS TRACE | hdr wgc|dup|synthetic SECONDS TRACE WHITE_NITS")),
        }
    })();
    let shutdown = MFShutdown();
    RoUninitialize();
    result.and(shutdown)
}

fn main() {
    if let Err(e) = unsafe { run() } {
        eprintln!("ERROR {e}");
        std::process::exit(1);
    }
}
