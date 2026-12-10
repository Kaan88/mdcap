//! Desktop composition phase in the same monotonic time domain as the preview clock.

use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::HWND,
    Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo},
    System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
};

/// The compositor's vblank phase and interval. DWM exposes a desktop-wide
/// phase on current Windows. The editor also knows its own monitor's rate.
pub fn composition_timing() -> Option<(Instant, Duration)> {
    let mut timing = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    let (mut frequency, mut qpc) = (0, 0);
    // SAFETY: These calls fill stack values with their documented sizes.
    unsafe {
        DwmGetCompositionTimingInfo(HWND::default(), &mut timing).ok()?;
        QueryPerformanceFrequency(&mut frequency).ok()?;
        QueryPerformanceCounter(&mut qpc).ok()?;
    }
    let now = Instant::now();
    let period = timing.qpcRefreshPeriod;
    let blank = timing.qpcVBlank;
    if frequency <= 0 || period == 0 || blank == 0 {
        return None;
    }
    let duration = |ticks: u64| Duration::try_from_secs_f64(ticks as f64 / frequency as f64).ok();
    let qpc = u64::try_from(qpc).ok()?;
    let phase = if blank <= qpc {
        now.checked_sub(duration(qpc - blank)?)?
    } else {
        now.checked_add(duration(blank - qpc)?)?
    };
    Some((phase, duration(period)?))
}

