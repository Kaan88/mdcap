//! Narrow diagnostic for comparing screen-copy representations on a real desktop.

use crate::{Clock, desktop::screen_bounds, display_bounds};
use mdcap_model::geom::Rect;
use std::{ffi::c_void, ptr};
use windows::Win32::{Foundation::E_FAIL, Graphics::Gdi::*, UI::HiDpi::*};
use windows::core::{Error, Result};

static VARIANTS: [(&str, u16, bool, bool); 5] = [
    ("DIB32 + CAPTUREBLT", 32, true, false),
    ("DIB32, SRCCOPY", 32, false, false),
    ("DIB24 + CAPTUREBLT", 24, true, false),
    ("Compatible bitmap + CAPTUREBLT", 0, true, false),
    ("Per-display DIB32 + CAPTUREBLT", 32, true, true),
];

/// Measures BitBlt, GdiFlush and compatible-bitmap readback in interleaved rounds.
pub fn benchmark_gdi(rounds: usize) -> Result<Vec<String>> {
    if rounds == 0 {
        return Ok(Vec::new());
    }
    let clock = Clock::new()?;
    // SAFETY: Sets physical coordinate interpretation for this thread alone.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let desktop = [screen_bounds()];
    let displays = display_bounds()?;
    let mut times: [[Vec<u32>; 4]; 5] =
        std::array::from_fn(|_| std::array::from_fn(|_| Vec::new()));
    for round in 0..rounds {
        for step in 0..VARIANTS.len() {
            let i = (round + step) % VARIANTS.len();
            let (_, depth, capture, separate) = VARIANTS[i];
            let regions = if separate {
                displays.as_slice()
            } else {
                &desktop
            };
            let mut totals = [0_u32; 4];
            for &rect in regions {
                let sample = sample(clock, rect, depth, capture)?;
                for (total, sample) in totals.iter_mut().zip(sample) {
                    *total += sample;
                }
            }
            for (metric, sample) in times[i].iter_mut().zip(totals) {
                metric.push(sample);
            }
        }
    }
    Ok(VARIANTS.iter().zip(times.iter_mut()).map(|(&(name,_,_,_),steps)| {
        let stats = steps.each_mut().map(|values| {
            values.sort_unstable();
            let mid = f64::from(values[(rounds-1)/2] + values[rounds/2])/2.0;
            format!("{}/{mid:.1}/{}",values[0],values[rounds-1])
        });
        let [setup,blit,flush,readback] = stats;
        format!("{name} n={rounds} setup_us={setup} blit_us={blit} flush_us={flush} readback_us={readback}")
    }).collect())
}

fn sample(clock: Clock, rect: Rect, depth: u16, capture: bool) -> Result<[u32; 4]> {
    let start = clock.now();
    // SAFETY: Screen/DC/bitmap handles are acquired and released on this thread in reverse order.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(Error::from_thread());
        }
        let result = (|| {
            let dc = CreateCompatibleDC(Some(screen));
            if dc.is_invalid() {
                return Err(Error::from_thread());
            }
            let result = (|| {
                let mut info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: rect.w,
                        biHeight: -rect.h,
                        biPlanes: 1,
                        biBitCount: if depth == 0 { 32 } else { depth },
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = ptr::null_mut::<c_void>();
                let bitmap = if depth == 0 {
                    CreateCompatibleBitmap(screen, rect.w, rect.h)
                } else {
                    CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?
                };
                if bitmap.is_invalid() {
                    return Err(Error::from_thread());
                }
                let old = SelectObject(dc, bitmap.into());
                if old.is_invalid() {
                    let _ = DeleteObject(bitmap.into());
                    return Err(Error::from_thread());
                }
                let ready = clock.now();
                let b = BitBlt(
                    dc,
                    0,
                    0,
                    rect.w,
                    rect.h,
                    Some(screen),
                    rect.x,
                    rect.y,
                    if capture {
                        SRCCOPY | CAPTUREBLT
                    } else {
                        SRCCOPY
                    },
                );
                let copied = clock.now();
                let flush = GdiFlush().ok();
                let flushed = clock.now();
                SelectObject(dc, old);
                let output = (|| {
                    b?;
                    flush?;
                    if depth == 0 {
                        let mut rgba = vec![0_u32; rect.w as usize * rect.h as usize];
                        if GetDIBits(
                            screen,
                            bitmap,
                            0,
                            rect.h as u32,
                            Some(rgba.as_mut_ptr().cast()),
                            &mut info,
                            DIB_RGB_COLORS,
                        ) != rect.h
                        {
                            return Err(Error::new(E_FAIL, "Compatible bitmap readback failed"));
                        }
                        std::hint::black_box(rgba);
                    } else {
                        std::hint::black_box(*(bits.cast::<u8>()));
                    }
                    Ok([
                        clock.us(start, ready),
                        clock.us(ready, copied),
                        clock.us(copied, flushed),
                        if depth == 0 {
                            clock.us(flushed, clock.now())
                        } else {
                            0
                        },
                    ])
                })();
                let _ = DeleteObject(bitmap.into());
                output
            })();
            let _ = DeleteDC(dc);
            result
        })();
        ReleaseDC(None, screen);
        result
    }
}
