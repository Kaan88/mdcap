use super::fast;
use crate::{
    Clock, Result, Timings,
    capture::{Capture, half_to_float, srgb},
    gdi::{Dib, Method, PaintWindow, View},
    height, width,
};
use std::{
    fs,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::Duration,
};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_SUCCESS, RECT};
use windows::Win32::Graphics::{
    Direct3D11::*,
    Dwm::DwmFlush,
    Dxgi::{Common::*, *},
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SW_SHOWNOACTIVATE, ShowWindow};

unsafe fn white_ratio(name: &str) -> Result<f32> {
    for _ in 0..3 {
        let (mut paths_len, mut modes_len) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len)
            != ERROR_SUCCESS
        {
            return Err("GetDisplayConfigBufferSizes failed".into());
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len as usize];
        let status = QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths_len,
            paths.as_mut_ptr(),
            &mut modes_len,
            modes.as_mut_ptr(),
            None,
        );
        if status != ERROR_SUCCESS {
            continue;
        }
        for path in &paths[..paths_len as usize] {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = path.sourceInfo.adapterId;
            src.header.id = path.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                continue;
            }
            let gdi = String::from_utf16_lossy(&src.viewGdiDeviceName);
            if !gdi.trim_end_matches('\0').eq_ignore_ascii_case(name) {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
            white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
            white.header.adapterId = path.targetInfo.adapterId;
            white.header.id = path.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel > 0 {
                return Ok(white.SDRWhiteLevel as f32 / 1000.0);
            }
        }
        break;
    }
    Err(format!("SDR white level unavailable for {name}").into())
}

fn card(rect: RECT) -> Vec<u32> {
    let mut seed = 0x1234_5678u32;
    let mut pixels = Vec::with_capacity((width(rect) * height(rect)) as usize);
    for y in 0..height(rect) {
        for x in 0..width(rect) {
            let rgb = match y / 16 {
                0 => x * 0x010101,
                1 => x << 16,
                2 => x << 8,
                3 => x,
                _ => {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    seed >> 8
                }
            };
            pixels.push(0xff000000 | rgb);
        }
    }
    pixels
}

fn bytes(pixels: &[u32]) -> Vec<u8> {
    pixels
        .iter()
        .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8])
        .collect()
}

fn compare(name: &str, a: &[u8], b: &[u8]) {
    let mut pixels = 0;
    let mut channels = 0;
    let mut max = 0;
    for (a, b) in a.chunks_exact(3).zip(b.chunks_exact(3)) {
        pixels += usize::from(a == b);
        for (&a, &b) in a.iter().zip(b) {
            channels += usize::from(a == b);
            max = max.max(a.abs_diff(b));
        }
    }
    println!(
        "COLOUR {name} exact_pixels={pixels}/{} exact_channels={channels}/{} max_delta={max}",
        a.len() / 3,
        a.len()
    );
}

fn fixture_rect(display: RECT) -> RECT {
    let left = display.left + width(display) as i32 / 3;
    let top = display.top + height(display) as i32 / 4;
    RECT {
        left,
        top,
        right: left + 256,
        bottom: top + 128,
    }
}

fn lut(ratio: f32) -> Vec<u8> {
    (0..=u16::MAX)
        .map(|word| srgb(half_to_float(word) / ratio))
        .collect()
}

fn primer_rect(rect: RECT) -> RECT {
    RECT {
        left: rect.right + 8,
        top: rect.top,
        right: rect.right + 24,
        bottom: rect.top + 16,
    }
}

struct Primer {
    _window: PaintWindow,
    _chain: IDXGISwapChain1,
}

unsafe fn prime(capture: &Capture, rect: RECT) -> Result<Primer> {
    let window = PaintWindow::with_affinity(rect, false)?;
    let adapter = &capture.adapters[0];
    let chain = capture.factory.CreateSwapChainForHwnd(
        &adapter.device,
        window.0,
        &DXGI_SWAP_CHAIN_DESC1 {
            Width: width(rect),
            Height: height(rect),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        },
        None,
        None,
    )?;
    let texture: ID3D11Texture2D = chain.GetBuffer(0)?;
    let mut view = None;
    adapter
        .device
        .CreateRenderTargetView(&texture, None, Some(&mut view))?;
    let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
    adapter
        .context
        .ClearRenderTargetView(&view.unwrap(), &[0.0, 1.0, 0.0, 1.0]);
    chain.Present(1, DXGI_PRESENT(0)).ok()?;
    DwmFlush()?;
    Ok(Primer {
        _window: window,
        _chain: chain,
    })
}

pub unsafe fn colour(clock: Clock) -> Result<()> {
    let _classes = fast::Classes::register()?;
    let mut timing = Timings::default();
    let mut capture = Capture::open(clock, &mut timing)?;
    let output = &capture.adapters[0].outputs[0];
    let ratio = white_ratio(&output.name)?;
    let rect = fixture_rect(output.rect);
    let expected = card(rect);
    let mut view = View::new(rect, Method::Layered)?;
    view.frame.pixels_mut().copy_from_slice(&expected);
    let fg = GetForegroundWindow();
    let gate = clock.now();
    view.present(clock, false)?;
    view.raise()?;
    DwmFlush()?;
    let dib = Dib::grab(rect, false, true, clock)?.0;
    let dd = Dib::grab(rect, true, true, clock)?.0.read_dib()?;
    let no_cap = Dib::grab(rect, false, false, clock)?.0;
    let expected = bytes(&expected);
    let gdi = dib.rgb(rect);
    compare("dib-CAPTUREBLT-vs-known", &gdi, &expected);
    compare("ddb-CAPTUREBLT-vs-known", &dd.rgb(rect), &expected);
    compare("dib-SRCCOPY-vs-known", &no_cap.rgb(rect), &expected);

    // A solid layered marker over a corner differentiates capture of the overlay from the card below.
    let marker = RECT {
        left: rect.right - 32,
        top: rect.bottom - 32,
        ..rect
    };
    let mut layer = View::new(marker, Method::Layered)?;
    layer.frame.pixels_mut().fill(0xffff00ff);
    layer.present(clock, false)?;
    layer.raise()?;
    DwmFlush()?;
    let with = Dib::grab(marker, false, true, clock)?.0;
    let without = Dib::grab(marker, false, false, clock)?.0;
    layer.hide();
    DwmFlush()?;
    let prime_start = clock.now().max(gate);
    let primer = prime(&capture, primer_rect(rect))?;
    let float = match capture.freeze_for(clock, &mut timing, false, prime_start, 100) {
        Ok(frames) => {
            let adapter = &capture.adapters[0];
            let raw = adapter.outputs[0].read_fp16(adapter, rect)?;
            let table = lut(ratio);
            let float: Vec<_> = raw.iter().map(|&x| table[x as usize]).collect();
            println!(
                "COLOUR sdr_white_nits={:.2} ratio={ratio:.4} protected={}",
                ratio * 80.0,
                frames[0].protected
            );
            compare("float-rule-vs-known", &float, &expected);
            compare("gdi-vs-float-rule", &gdi, &float);
            Some((raw, float))
        }
        Err(error) => {
            eprintln!(
                "FLOAT_CARD unavailable at SDR white {:.2} nits: {error}",
                ratio * 80.0
            );
            None
        }
    };
    drop(primer);
    view.hide();
    for (label, dib) in [("CAPTUREBLT", &with), ("SRCCOPY", &without)] {
        println!(
            "LAYERED {label} exact_marker_pixels={}/1024",
            dib.pixels()
                .iter()
                .filter(|&&p| p & 0xffffff == 0xff00ff)
                .count()
        );
    }
    println!(
        "COLOUR card_dwell_ms={:.2} marker_dwell_ms={:.2} foreground_same={}",
        clock.ms(clock.since(view.shown)),
        clock.ms(clock.since(layer.shown)),
        fg == GetForegroundWindow()
    );
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/r3-grey.csv");
    let mut out = BufWriter::new(fs::File::create(path)?);
    writeln!(
        out,
        "known,gdi_r,gdi_g,gdi_b,float_r,float_g,float_b,gdi_r_error,gamma22_prediction_error"
    )?;
    for i in 0..256 {
        let offset = i * 3;
        write!(
            out,
            "{i},{},{},{},",
            gdi[offset],
            gdi[offset + 1],
            gdi[offset + 2]
        )?;
        if let Some((raw, float)) = &float {
            let gamma = (255.0
                * (half_to_float(raw[offset]) / ratio)
                    .clamp(0.0, 1.0)
                    .powf(1.0 / 2.2))
            .round() as i32;
            writeln!(
                out,
                "{},{},{},{},{}",
                float[offset],
                float[offset + 1],
                float[offset + 2],
                i32::from(gdi[offset]) - i as i32,
                gamma - i as i32
            )?;
        } else {
            writeln!(out, ",,,{},", i32::from(gdi[offset]) - i as i32)?;
        }
    }
    out.flush()?;
    capture.release();
    Ok(())
}

pub struct FloatFrame {
    ready: i64,
    copied: i64,
    read: i64,
    outputs: Vec<FloatOutput>,
}

struct FloatOutput {
    rect: RECT,
    ratio: f32,
    values: Vec<u16>,
    masked: bool,
}

pub unsafe fn grab_float(clock: Clock) -> Result<FloatFrame> {
    grab(clock, None, || {}, || {})
}

unsafe fn grab(
    clock: Clock,
    prime_rect: Option<RECT>,
    on_ready: impl FnOnce(),
    on_copy: impl FnOnce(),
) -> Result<FloatFrame> {
    let device_start = clock.now();
    let mut timing = Timings::default();
    let mut capture = Capture::open(clock, &mut timing)?;
    let ready = clock.now();
    on_ready();
    let gate = if prime_rect.is_some() { clock.now() } else { 0 };
    let primer = prime_rect.map(|rect| prime(&capture, rect)).transpose()?;
    let result = capture.freeze_for(
        clock,
        &mut timing,
        false,
        gate,
        if primer.is_some() { 105 } else { 40 },
    );
    println!(
        "HDR_ACQUIRE device_and_duplication_ms={:.2} attempted_ms={:.2} success={}",
        clock.ms(ready - device_start),
        clock.ms(clock.since(ready)),
        result.is_ok()
    );
    let frames = result?;
    let copied = clock.now();
    drop(primer);
    on_copy();
    let mut outputs = Vec::new();
    for ((adapter, output), log) in capture
        .adapters
        .iter()
        .flat_map(|a| a.outputs.iter().map(move |o| (a, o)))
        .zip(frames)
    {
        if output.hdr {
            outputs.push(FloatOutput {
                rect: output.rect,
                ratio: white_ratio(&output.name)?,
                values: output.read_fp16(adapter, output.rect)?,
                masked: log.protected,
            });
        }
    }
    let read = clock.now();
    capture.release();
    if outputs.is_empty() {
        return Err("no HDR output for comparison".into());
    }
    Ok(FloatFrame {
        ready,
        copied,
        read,
        outputs,
    })
}

pub fn check(
    clock: Clock,
    start: i64,
    gdi: &Dib,
    frame: &FloatFrame,
    areas: &[(&str, RECT)],
) -> Result<()> {
    let begin = clock.now();
    let mut counters = vec![(0usize, 0usize); areas.len()];
    let mut whole = (0usize, 0usize);
    let virtual_rect = gdi.rect;
    for output in &frame.outputs {
        let table = lut(output.ratio);
        let mut max = f32::NEG_INFINITY;
        let mut above = 0;
        let mut blackened = 0;
        let mut identical = 0;
        let rect = output.rect;
        if rect.left < virtual_rect.left
            || rect.top < virtual_rect.top
            || rect.right > virtual_rect.right
            || rect.bottom > virtual_rect.bottom
        {
            return Err("display layout changed before the HDR comparison".into());
        }
        for y in rect.top..rect.bottom {
            let oi = (y - rect.top) as usize * width(rect) as usize;
            let gi = (y - virtual_rect.top) as usize * width(virtual_rect) as usize;
            let gdi_row = &gdi.pixels()[gi + (rect.left - virtual_rect.left) as usize..]
                [..width(rect) as usize];
            let float_row = &output.values[oi * 3..][..width(rect) as usize * 3];
            for (x, (&g, rgb)) in gdi_row.iter().zip(float_row.chunks_exact(3)).enumerate() {
                let actual = (u32::from(table[rgb[0] as usize]) << 16)
                    | (u32::from(table[rgb[1] as usize]) << 8)
                    | u32::from(table[rgb[2] as usize]);
                let g = g & 0xffffff;
                let equal = g == actual;
                identical += usize::from(equal);
                blackened += usize::from(actual == 0 && g != 0);
                for &word in rgb {
                    let channel = half_to_float(word);
                    max = max.max(channel);
                    above += usize::from(channel > output.ratio);
                }
                let x = x as i32 + rect.left;
                for ((_, area), (same, total)) in areas.iter().zip(&mut counters) {
                    if x >= area.left && x < area.right && y >= area.top && y < area.bottom {
                        *same += usize::from(equal);
                        *total += 1;
                    }
                }
            }
        }
        let total = width(rect) as usize * height(rect) as usize;
        whole.0 += identical;
        whole.1 += total;
        println!(
            "HDR_OUTPUT exact={identical}/{total} blackened={blackened} protected={} max_scrgb={max:.5} sdr_white={:.5} channels_above_white={above}",
            output.masked, output.ratio
        );
    }
    println!(
        "HDR_WHOLE exact={}/{} share={:.6}%",
        whole.0,
        whole.1,
        whole.0 as f64 * 100.0 / whole.1 as f64
    );
    for ((label, rect), (same, total)) in areas.iter().zip(counters) {
        println!(
            "HDR_RECT {label} exact={same}/{total} unchanged={}",
            total > 0 && total == width(*rect) as usize * height(*rect) as usize && same == total
        );
    }
    println!(
        "HDR_TIME device_ready_ms={:.2} float_held_ms={:.2} cpu_read_ms={:.2} comparison_ms={:.2} total_ms={:.2}",
        clock.ms(frame.ready - start),
        clock.ms(frame.copied - start),
        clock.ms(frame.read - frame.copied),
        clock.ms(clock.since(begin)),
        clock.ms(clock.since(start))
    );
    Ok(())
}

pub unsafe fn fixture(clock: Clock, blink: bool) -> Result<()> {
    let _classes = fast::Classes::register()?;
    let rect = fixture_rect(crate::gdi::virtual_desktop());
    let square = RECT {
        right: rect.left + 32,
        bottom: rect.top + 32,
        ..rect
    };
    let stable = RECT {
        left: rect.left + 32,
        ..rect
    };
    let mut card_view = View::new(rect, Method::Layered)?;
    card_view.frame.pixels_mut().copy_from_slice(&card(rect));
    let mut blink_view = View::new(square, Method::Layered)?;
    blink_view.frame.pixels_mut().fill(0xffee1111);
    card_view.present(clock, false)?;
    blink_view.present(clock, false)?;
    card_view.raise()?;
    blink_view.raise()?;
    DwmFlush()?;
    let start = clock.now();
    let session = fast::open(
        clock,
        start,
        fast::Options::parse("plane")?,
        "hdr-fixture",
        true,
    )?;
    let deadline = card_view.shown + clock.ticks(420);
    let (copied, wait_for_copy) = mpsc::sync_channel(1);
    let (ready, wait_until_ready) = mpsc::sync_channel(1);
    let (changed, wait_for_change) = mpsc::sync_channel(1);
    let trigger = primer_rect(rect);
    let grabber = thread::spawn(move || unsafe {
        grab(
            clock,
            Some(trigger),
            || {
                let _ = ready.send(());
                let _ = wait_for_change.recv_timeout(Duration::from_millis(45));
            },
            || {
                let _ = copied.send(());
            },
        )
        .map_err(|error| error.to_string())
    });
    let budget = Duration::from_secs_f64(
        clock.ms((deadline - clock.ticks(55) - clock.now()).max(0)) / 1000.0,
    );
    if wait_until_ready.recv_timeout(budget).is_ok() {
        if blink {
            blink_view.frame.pixels_mut().fill(0xff1155ee);
            blink_view.redraw()?;
        }
        DwmFlush()?;
        // Independent live control for the fixture when DXGI cannot return a float frame.
        let later = Dib::grab(rect, false, true, clock)?.0;
        for (label, region) in [
            ("whole-card", rect),
            ("including-square", square),
            ("excluding-square", stable),
        ] {
            compare(
                &format!("gdi-control-{label}"),
                &session.original.rgb(region),
                &later.rgb(region),
            );
        }
    }
    let _ = changed.send(());
    let while_visible = wait_for_copy
        .recv_timeout(Duration::from_secs_f64(
            clock.ms((deadline - clock.now()).max(0)) / 1000.0,
        ))
        .is_ok();
    session.hide();
    blink_view.hide();
    card_view.hide();
    println!(
        "HDR_FIXTURE blinking={blink} float_copied_while_visible={while_visible} overlay_dwell_ms={:.2} fixture_dwell_ms={:.2}",
        clock.ms(clock.since(session.shown)),
        clock.ms(clock.since(card_view.shown))
    );
    let frame = grabber.join().map_err(|_| "HDR worker panicked")??;
    let areas = [
        ("whole-card", rect),
        ("including-square", square),
        ("excluding-square", stable),
        ("primer", trigger),
    ];
    check(clock, start, &session.original, &frame, &areas)?;
    Ok(())
}
