//! Windowless standby experiment. HWNDs exist only during a timed capture.

use crate::{
    Capture, Clock, desktop,
    flip::{Flip, frozen_texture, pump},
    gpu::{Deadline, d3d, image, readback, white_levels},
    hdr, rebuild,
};
use mdcap_model::geom::Rect;
use std::{
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    },
    core::Interface,
};

struct Output {
    output: IDXGIOutput6,
    rect: Rect,
    float: bool,
    duplication: Option<IDXGIOutputDuplication>,
    name: [u16; 32],
}

impl Output {
    fn open(&self, dev: &ID3D11Device) -> windows::core::Result<IDXGIOutputDuplication> {
        // SAFETY: Adapter, context and output belong to the standby thread.
        unsafe {
            if self.float {
                self.output.DuplicateOutput1(
                    dev,
                    0,
                    &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM],
                )
            } else {
                self.output.DuplicateOutput(dev)
            }
        }
    }
}

struct Adapter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    outputs: Vec<Output>,
}

/// Devices and optional duplications held between experimental captures.
pub struct Warm {
    factory: IDXGIFactory1,
    adapters: Vec<Adapter>,
    hold_duplication: bool,
}

impl Warm {
    /// Opens devices for the attached outputs without creating a window.
    pub fn new(hold_duplication: bool) -> Result<Self, String> {
        // SAFETY: Per-monitor awareness applies to this thread. DXGI owns the queried interfaces.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
            let mut adapters = Vec::new();
            for index in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(index) else {
                    break;
                };
                let mut outputs = Vec::new();
                for index in 0.. {
                    let Ok(output) = adapter.EnumOutputs(index) else {
                        break;
                    };
                    let output: IDXGIOutput6 = output.cast().map_err(|e| e.to_string())?;
                    let desc = output.GetDesc1().map_err(|e| e.to_string())?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                        return Err("Warm experiment supports unrotated outputs".into());
                    }
                    let rect = desktop::physical(desc.DesktopCoordinates);
                    outputs.push(Output {
                        output,
                        rect,
                        name: desc.DeviceName,
                        float: desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                        duplication: None,
                    });
                }
                if outputs.is_empty() {
                    continue;
                }
                let (device, context) = d3d(&adapter)?;
                if hold_duplication {
                    for output in &mut outputs {
                        output.duplication = Some(output.open(&device).map_err(|e| e.to_string())?);
                    }
                }
                adapters.push(Adapter {
                    device,
                    context,
                    outputs,
                });
            }
            if adapters.is_empty() {
                return Err("No attached output".into());
            }
            Ok(Self {
                factory,
                adapters,
                hold_duplication,
            })
        }
    }

    /// Copies the acquired GPU texture and shows it directly through a flip chain.
    pub fn capture(&mut self, clock: Clock, key: u64) -> Result<(u32, u32), String> {
        let cancel = AtomicBool::new(false);
        let time = Deadline {
            start: Instant::now(),
            cancel: &cancel,
        };
        let mut frozen = Vec::new();
        for adapter in &mut self.adapters {
            for output in &mut adapter.outputs {
                let duplication = match &output.duplication {
                    Some(held) => held.clone(),
                    None => output.open(&adapter.device).map_err(|e| e.to_string())?,
                };
                let mut pointer_frames = 0;
                let frame = match image(&duplication, &time, &mut pointer_frames) {
                    Ok(frame) => frame,
                    Err(error) => {
                        output.duplication = None;
                        return Err(error);
                    }
                };
                let (texture, desc) =
                    frozen_texture(&adapter.device, &adapter.context, &frame.texture)
                        .map_err(|e| e.to_string())?;
                drop(frame);
                if self.hold_duplication {
                    output.duplication = Some(duplication);
                }
                frozen.push((
                    output.rect,
                    desc.Format,
                    texture,
                    &adapter.device,
                    &adapter.context,
                ));
            }
        }
        let pixels = clock.ms(key, clock.now());
        let mut windows = Vec::new();
        for (rect, format, texture, device, context) in frozen {
            let window =
                Flip::new(&self.factory, device, rect, format, true).map_err(|e| e.to_string())?;
            window.copy(context, &texture).map_err(|e| e.to_string())?;
            window.show().map_err(|e| e.to_string())?;
            windows.push(window);
        }
        let visible = clock.ms(key, clock.now());
        let hold = Instant::now();
        while hold.elapsed() < Duration::from_millis(70) {
            pump();
            thread::sleep(Duration::from_millis(5));
        }
        Ok((pixels, visible))
    }
}

/// Measures the native GDI versus FP16 response and a changing patch at known colours.
pub fn fp16_fixture() -> Result<String, String> {
    let warm = Warm::new(false)?;
    let (adapter, output) = warm
        .adapters
        .iter()
        .find_map(|a| a.outputs.iter().find(|o| o.float).map(|o| (a, o)))
        .ok_or("No unrotated HDR output")?;
    let white = white_levels()
        .into_iter()
        .find(|(name, _)| *name == output.name)
        .map(|(_, white)| white)
        .ok_or("SDR white level unavailable")?;
    let rect = Rect::new(output.rect.x + 24, output.rect.bottom() - 160, 256, 96);
    let clock = Clock::new().map_err(|e| e.to_string())?;
    let card = [[51, 51, 51], [65, 81, 99], [120, 72, 117], [235, 235, 235]];
    let ordinary = Rect::new(168, 62, 32, 32);
    let ordinary_desktop = ordinary.translate(rect.x, rect.y);
    let still_page = |x: i32, y: i32| (200..248).contains(&x) && (12..32).contains(&y);
    let expected = |x: i32, y: i32, blink: bool| {
        if ordinary.contains(mdcap_model::geom::Pt::new(x, y)) {
            [45, 225, 45]
        } else if still_page(x, y) {
            if x < 216 {
                [224; 3]
            } else if x < 232 {
                [0, 102, 204]
            } else {
                [255; 3]
            }
        } else if (24..40).contains(&x) && (20..64).contains(&y) {
            if blink { card[0] } else { card[2] }
        } else if (128..144).contains(&x) && (20..64).contains(&y) {
            if blink { card[1] } else { [255; 3] }
        } else if x > 215 {
            [252; 3]
        } else {
            card[(x / 64) as usize]
        }
    };
    let frame = |blink| {
        (0..rect.h)
            .flat_map(|y| {
                (0..rect.w).flat_map(move |x| {
                    let [r, g, b] =
                        expected(x, y, blink).map(|c| hdr::to_half(hdr::linear(c) * white));
                    [r, g, b, 0x3c00]
                })
            })
            .collect::<Vec<_>>()
    };
    let flip = Flip::new(
        &warm.factory,
        &adapter.device,
        rect,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        false,
    )
    .map_err(|e| e.to_string())?;
    flip.pixels(&adapter.context, rect.w as u32, &frame(false))
        .map_err(|e| e.to_string())?;
    flip.show().map_err(|e| e.to_string())?;
    let sdr = crate::Witness::new(ordinary_desktop).map_err(|e| e.to_string())?;
    crate::flip::pump();
    // SAFETY: Wait for the fixture and ordinary SDR swatch to be composed.
    unsafe {
        windows::Win32::Graphics::Dwm::DwmFlush().map_err(|e| e.to_string())?;
    }
    let a = Capture::take_rect(clock, rect).map_err(|e| e.to_string())?;
    a.flush(clock).map_err(|e| e.to_string())?;
    let dup = output.open(&adapter.device).map_err(|e| e.to_string())?;
    // Drive the late sample by presenting a new colour before acquiring.
    let cancel = AtomicBool::new(false);
    let time = Deadline {
        start: Instant::now(),
        cancel: &cancel,
    };
    let mut pointers = 0;
    flip.pixels(&adapter.context, rect.w as u32, &frame(true))
        .map_err(|e| e.to_string())?;
    flip.show().map_err(|e| e.to_string())?;
    let acquired = image(&dup, &time, &mut pointers)?;
    let b = Capture::take_rect(clock, rect).map_err(|e| e.to_string())?;
    b.flush(clock).map_err(|e| e.to_string())?;
    let pixels = readback(
        &adapter.device,
        &adapter.context,
        &acquired.texture,
        output.rect,
        DXGI_MODE_ROTATION_IDENTITY,
        &time,
    )?;
    drop(acquired);
    drop(sdr);
    drop(flip);
    let table = hdr::srgb_table(white);
    let mut gpu = Vec::new();
    let mut late_wrong = 0;
    for y in 0..rect.h {
        let start =
            (((rect.y - output.rect.y + y) * output.rect.w + rect.x - output.rect.x) * 4) as usize;
        for (x, p) in pixels[start..start + rect.w as usize * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
        {
            let c = [
                table[p[0] as usize],
                table[p[1] as usize],
                table[p[2] as usize],
            ];
            late_wrong += usize::from(c != expected(x as i32, y, true));
            gpu.push(rebuild::pack(c));
        }
    }
    let rebuilt = rebuild::rebuild(
        rect,
        a.pixels(),
        b.pixels(),
        &gpu,
        &[ordinary_desktop, rect],
        white,
        || true,
    )
    .ok_or("Fixture reconstruction failed")?;
    let mut incorrect = 0;
    let mut unclipped_errors = 0;
    let mut max_unclipped_error = 0;
    let mut ordinary_delta = 0_u8;
    let mut still_page_mismatches = 0;
    for (i, &p) in rebuilt.rgb.iter().enumerate() {
        let target = expected(i as i32 % rect.w, i as i32 / rect.w, false);
        let actual = rebuild::rgb(p);
        incorrect += usize::from(target != actual);
        if rebuilt.clipped[i] == 0 && target != actual {
            unclipped_errors += 1;
            for (a, b) in actual.into_iter().zip(target) {
                max_unclipped_error = max_unclipped_error.max(a.abs_diff(b));
            }
        }
        let pt = mdcap_model::geom::Pt::new(i as i32 % rect.w, i as i32 / rect.w);
        if still_page(pt.x, pt.y) {
            still_page_mismatches += usize::from(target != actual);
        }
        if ordinary.contains(pt) {
            for (c, key) in actual.into_iter().zip(rebuild::rgb(a.pixels()[i])) {
                ordinary_delta = ordinary_delta.max(c.abs_diff(key));
            }
        }
    }
    let counts = rebuilt.counts();
    let samples = [8, 72, 136, 200].map(|i| rebuild::rgb(a.pixels()[i]));
    let recomposited = Clock::new().map_err(|e| e.to_string())?;
    let mut bitmap = Vec::with_capacity(rebuilt.rgb.len() * 4);
    for &colour in &rebuilt.rgb {
        bitmap.extend_from_slice(&(colour | 0xff00_0000).to_le_bytes());
    }
    let overlay = crate::Overlay::open(&a, &[rect], clock, crate::EarlyKeys::register(false))
        .map_err(|e| e.to_string())?;
    let paint = recomposited.now();
    overlay
        .repaint(rect, &[rect], &bitmap)
        .map_err(|e| e.to_string())?;
    let repaint = recomposited.us(paint, recomposited.now());
    let key_to_repaint = clock.ms(a.held, clock.now());
    drop(overlay);
    let information = format!(
        "white_ratio={white} known={card:?} gdi={samples:?} converted_mismatches={late_wrong} rebuilt_mismatches={incorrect} still_page_mismatches={still_page_mismatches} unclipped_errors={unclipped_errors} max_unclipped_error={max_unclipped_error} ordinary_delta={ordinary_delta} fixture_repaint_us={repaint} fixture_capture_to_repaint_ms={key_to_repaint} counts={counts:?} profiles={:?}",
        rebuilt.profiles
    );
    if late_wrong != 0 || still_page_mismatches != 0 || max_unclipped_error > 1 {
        return Err(information);
    }
    Ok(information)
}
