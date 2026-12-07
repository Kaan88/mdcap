use crate::{
    capture::{self, Source},
    fail,
    gpu::{Converter, Gpu},
    telemetry::{self, Clock},
    timing::GpuTimer,
    Config,
};
use std::{
    io::{BufWriter, Write},
    path::Path,
    time::{Duration, Instant},
};
use windows::{
    core::*,
    Win32::{
        Graphics::{
            Direct3D::{Fxc::*, *},
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::*,
    },
};

const SHADER: &str = include_str!("tone-map.hlsl");

unsafe fn compile(source: &str, entry: PCSTR, profile: PCSTR) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    if let Err(e) = D3DCompile(
        source.as_ptr().cast(),
        source.len(),
        PCSTR::null(),
        None,
        None::<&ID3DInclude>,
        entry,
        profile,
        D3DCOMPILE_OPTIMIZATION_LEVEL3,
        0,
        &mut code,
        Some(&mut errors),
    ) {
        if let Some(errors) = errors {
            let bytes = std::slice::from_raw_parts(
                errors.GetBufferPointer().cast::<u8>(),
                errors.GetBufferSize(),
            );
            eprintln!("{}", String::from_utf8_lossy(bytes));
        }
        return Err(e);
    }
    Ok(code.unwrap())
}

pub unsafe fn run(
    g: &Gpu,
    out: &IDXGIOutput6,
    backend: &str,
    duration: Duration,
    trace: &Path,
    white: f32,
) -> Result<()> {
    let r = g.display.DesktopCoordinates;
    let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
    let c = Config {
        fps: 143,
        size: (width, height),
    };
    let source = if backend == "synthetic" {
        None
    } else {
        Some(Source::new(g, out, backend, None)?)
    };
    let ty = MFCreateMediaType()?;
    ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    ty.SetUINT64(
        &MF_MT_FRAME_SIZE,
        u64::from(width) << 32 | u64::from(height),
    )?;
    ty.SetUINT64(&MF_MT_FRAME_RATE, 143 << 32 | 1)?;
    ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
    ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    let cv = Converter::new(g, &c, &ty)?;
    let fp16 = capture::texture(g, width, height, false, D3D11_BIND_SHADER_RESOURCE.0 as u32)?;
    let pattern = capture::texture(g, width, height, false, D3D11_BIND_RENDER_TARGET.0 as u32)?;
    let mut pattern_view = None;
    g.device
        .CreateRenderTargetView(&pattern, None, Some(&mut pattern_view))?;
    let pattern_view = pattern_view.unwrap();
    let mut input = None;
    g.device
        .CreateShaderResourceView(&fp16, None, Some(&mut input))?;
    let inputs = [input];
    let mut target = None;
    g.device
        .CreateRenderTargetView(&cv.bgra, None, Some(&mut target))?;
    let targets = [target];
    let source_code = format!("#define WHITE {:.9}\n{}", white / 80., SHADER);
    let vs = compile(&source_code, s!("vertex"), s!("vs_5_0"))?;
    let ps = compile(&source_code, s!("tone_map"), s!("ps_5_0"))?;
    let mut vertex = None;
    let mut pixel = None;
    g.device.CreateVertexShader(
        std::slice::from_raw_parts(vs.GetBufferPointer().cast::<u8>(), vs.GetBufferSize()),
        None::<&ID3D11ClassLinkage>,
        Some(&mut vertex),
    )?;
    g.device.CreatePixelShader(
        std::slice::from_raw_parts(ps.GetBufferPointer().cast::<u8>(), ps.GetBufferSize()),
        None::<&ID3D11ClassLinkage>,
        Some(&mut pixel),
    )?;
    g.ctx
        .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    g.ctx.VSSetShader(vertex.as_ref(), None);
    g.ctx.PSSetShader(pixel.as_ref(), None);
    g.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        Width: width as f32,
        Height: height as f32,
        MaxDepth: 1.,
        ..Default::default()
    }]));
    let tone_map = || {
        g.ctx.PSSetShaderResources(0, Some(&inputs));
        g.ctx
            .OMSetRenderTargets(Some(&targets), None::<&ID3D11DepthStencilView>);
        g.ctx.Draw(3, 0);
        g.ctx
            .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        g.ctx.PSSetShaderResources(0, Some(&[None]));
    };

    let clock = Clock::new()?;
    let warm = Instant::now();
    if let Some(source) = &source {
        while warm.elapsed() < Duration::from_secs(2) {
            drop(source.next(&clock, 20)?);
        }
    }
    let mut timer = GpuTimer::new(g)?;
    let mut rows = Vec::new();
    let cpu = telemetry::cpu()?;
    let start = Instant::now();
    let total = duration.as_secs() * 143;
    let mut next = 0;
    let mut expired = 0;
    let mut converted = 0;
    let mut repeated_stamps = 0;
    let mut last_stamp = 0;
    let mut first_frame = true;
    println!("hdr_begin_hns={} backend={backend} size={width}x{height} sdr_white_nits={white:.2} input=FP16 output=NV12", clock.now()?);
    while start.elapsed() < duration {
        let frame = if let Some(source) = &source {
            match source.next(&clock, 12)? {
                Some(f) if f.stamp > last_stamp => {
                    last_stamp = f.stamp;
                    Some(f)
                }
                Some(f) if f.stamp != 0 => {
                    repeated_stamps += 1;
                    continue;
                }
                _ => continue,
            }
        } else {
            if next == total {
                std::thread::sleep(duration.saturating_sub(start.elapsed()));
                break;
            }
            let due = Duration::from_nanos(next * 1_000_000_000 / 143);
            std::thread::sleep(due.saturating_sub(start.elapsed()));
            let slot = ((start.elapsed().as_nanos() * 143 / 1_000_000_000) as u64).min(total);
            expired += slot.saturating_sub(next);
            next = slot + 1;
            if slot == total {
                break;
            }
            let light = 0.03 + (slot % 17) as f32 * 0.5;
            g.ctx
                .ClearRenderTargetView(&pattern_view, &[light, 0.65, -0.05, 1.]);
            None
        };
        let (input, stamp) = frame
            .as_ref()
            .map_or((&pattern, 0), |f| (&f.texture, f.stamp));
        if first_frame {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            input.GetDesc(&mut d);
            if (d.Width, d.Height, d.Format) != (width, height, DXGI_FORMAT_R16G16B16A16_FLOAT) {
                return Err(fail("HDR probe source does not provide native-size FP16"));
            }
            first_frame = false;
        }
        let begun = clock.now()?;
        let pair = timer.start()?;
        g.ctx.CopyResource(&fp16, input);
        drop(frame);
        tone_map();
        let sample = cv.convert()?;
        timer.end(pair);
        g.ctx.Flush();
        drop(sample);
        rows.push((stamp, begun, clock.now()?));
        converted += 1;
    }
    let elapsed = start.elapsed().as_secs_f64();
    let process_cpu = 100. * (telemetry::cpu()? - cpu) / elapsed;
    let completed = timer.finish()?;
    println!("hdr_end_hns={} wall_s={elapsed:.4} submitted={converted} completed={} completed_fps={:.3} schedule_misses={expired} repeated_source_stamps={repeated_stamps} process_cpu_pct_core={process_cpu:.2}",
        clock.now()?, completed.len(), completed.len() as f64 / elapsed);
    telemetry::gpu_distribution("gpu_fp16_copy_tone_map_nv12", completed);
    telemetry::distribution(
        "caller_fp16_copy_tone_map_nv12",
        rows.iter().map(|r| (r.2 - r.1) as f64 / 10_000.).collect(),
    );
    let mut log = BufWriter::new(std::fs::File::create(trace)?);
    writeln!(log, "source_hns,begin_hns,submit_end_hns")?;
    for (s, b, e) in rows {
        writeln!(log, "{s},{b},{e}")?;
    }
    if converted == 0 {
        return Err(fail("no HDR frames converted"));
    }
    // Validate the RGB checkpoint after the measurement using one known FP16
    // highlight and a one-pixel GPU readback.
    g.ctx
        .ClearRenderTargetView(&pattern_view, &[white / 40., white / 160., -0.125, 1.]);
    g.ctx.CopyResource(&fp16, &pattern);
    tone_map();
    let mut pixel = None;
    g.device.CreateTexture2D(
        &D3D11_TEXTURE2D_DESC {
            Width: 1,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        },
        None,
        Some(&mut pixel),
    )?;
    let pixel = pixel.unwrap();
    g.ctx.CopySubresourceRegion(
        &pixel,
        0,
        0,
        0,
        0,
        &cv.bgra,
        0,
        Some(&D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: 1,
            bottom: 1,
            back: 1,
        }),
    );
    let mut data = D3D11_MAPPED_SUBRESOURCE::default();
    g.ctx.Map(&pixel, 0, D3D11_MAP_READ, 0, Some(&mut data))?;
    let result = *data.pData.cast::<[u8; 4]>();
    g.ctx.Unmap(&pixel, 0);
    println!("tone_map_checkpoint_bgra={result:?} expected=[0, 137, 255, 255]");
    if result[0] != 0 || result[1].abs_diff(137) > 1 || result[2..] != [255, 255] {
        return Err(fail("tone-map RGB checkpoint mismatch"));
    }
    Ok(())
}
