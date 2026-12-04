//! p2-diag: where and why the GDI copy and the converted float frame disagree.
//! Records no screen content: only a black/white difference mask, window classes,
//! process names, rectangles and numbers.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use super::super::{Disp, R, e, ratio_of, save_png_rgb};
use super::{Api, acquire_image, conv_px, device, dims, gdi_copy, lut, ms, open, readback};

fn rgb(g: &[u8], i: usize) -> [u8; 3] {
    [g[i * 4 + 2], g[i * 4 + 1], g[i * 4]]
}

/// Float frame with the dup opened before `before` runs; returns (frame, gap ms from end of before to image).
fn pair(d: &Disp, gap: u64) -> R<(Vec<u8>, Vec<u8>, f64)> {
    let (w, h) = dims(d);
    let dp = open(d, Api::Float1)?;
    let dup = dp.dup.clone().unwrap();
    let g = gdi_copy(d.rect.left, d.rect.top, w as i32, h as i32)?;
    let t = Instant::now();
    std::thread::sleep(Duration::from_millis(gap));
    let (a, _, _) = acquire_image(&dup, 0)?;
    let gap_ms = ms(t);
    let (f, _) = readback(&dp.dev, &dp.ctx, a.tex.as_ref().unwrap(), 0, 0, w, h)?;
    drop(a);
    unsafe {
        let _ = dup.ReleaseFrame();
    }
    drop(dup);
    dp.close(true);
    Ok((g, f, gap_ms))
}

fn float_cold(d: &Disp) -> R<Vec<u8>> {
    let (w, h) = dims(d);
    let dp = open(d, Api::Float1)?;
    let dup = dp.dup.clone().unwrap();
    let (a, _, _) = acquire_image(&dup, 0)?;
    let (f, _) = readback(&dp.dev, &dp.ctx, a.tex.as_ref().unwrap(), 0, 0, w, h)?;
    drop(a);
    unsafe {
        let _ = dup.ReleaseFrame();
    }
    drop(dup);
    dp.close(true);
    Ok(f)
}

fn wgc_frame(d: &Disp) -> R<(Vec<u8>, bool, f64)> {
    let (w, h) = dims(d);
    let t = Instant::now();
    let (dev, ctx) = device(d)?;
    unsafe {
        let dxgi: IDXGIDevice = dev.cast().map_err(e("IDXGIDevice"))?;
        let wdev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).map_err(e("WinRT device"))?.cast().map_err(e("cast"))?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(e("interop"))?;
        let mon = d.output.GetDesc().map_err(e("desc"))?.Monitor;
        let item: GraphicsCaptureItem = interop.CreateForMonitor(mon).map_err(e("CreateForMonitor"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&wdev, DirectXPixelFormat::R16G16B16A16Float, 1, item.Size().map_err(e("size"))?)
            .map_err(e("frame pool"))?;
        let session = pool.CreateCaptureSession(&item).map_err(e("session"))?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let no_border = session.SetIsBorderRequired(false).is_ok();
        session.StartCapture().map_err(e("StartCapture"))?;
        let mut out = None;
        while t.elapsed() < Duration::from_millis(1500) {
            if let Ok(f) = pool.TryGetNextFrame() {
                let surf = f.Surface().map_err(e("surface"))?;
                let acc: IDirect3DDxgiInterfaceAccess = surf.cast().map_err(e("access"))?;
                let tex: ID3D11Texture2D = acc.GetInterface().map_err(e("tex"))?;
                let (v, fl) = readback(&dev, &ctx, &tex, 0, 0, w, h)?;
                if !fl {
                    return Err("WGC frame not float".into());
                }
                out = Some(v);
                let _ = f.Close();
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = session.Close();
        let _ = pool.Close();
        ctx.ClearState();
        ctx.Flush();
        if let Ok(d3) = dev.cast::<IDXGIDevice3>() {
            d3.Trim();
        }
        out.map(|v| (v, no_border, ms(t))).ok_or_else(|| "no WGC frame in 1.5 s".into())
    }
}

struct Win {
    class: String,
    process: String,
    rect: RECT,
    ex: u32,
    cloaked: u32,
    affinity: Option<u32>,
}

fn windows_z() -> Vec<Win> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(lp.0 as *mut Vec<HWND>);
            v.push(h);
        }
        TRUE
    }
    let mut hs: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut hs as *mut _ as isize));
    }
    let mut out = Vec::new();
    for h in hs {
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                continue;
            }
            let mut cls = [0u16; 256];
            let n = GetClassNameW(h, &mut cls);
            let mut rect = RECT::default();
            let _ = GetWindowRect(h, &mut rect);
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            let mut aff = 0u32;
            let affinity = GetWindowDisplayAffinity(h, &mut aff).ok().map(|_| aff);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let mut process = format!("pid {pid}");
            if let Ok(ph) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut buf = [0u16; 520];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(ph, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                    let p = String::from_utf16_lossy(&buf[..len as usize]);
                    process = p.rsplit('\\').next().unwrap_or("").to_string();
                }
                let _ = CloseHandle(ph);
            }
            out.push(Win {
                class: String::from_utf16_lossy(&cls[..n.max(0) as usize]),
                process,
                rect,
                ex: GetWindowLongW(h, GWL_EXSTYLE) as u32,
                cloaked,
                affinity,
            });
        }
    }
    out
}

#[derive(Default)]
struct Agg {
    n: usize,
    sum: [i64; 3],
    max: [i32; 3],
    gdi_black: usize,
    flt_black: usize,
    pairs: HashMap<(u8, u8), usize>,
    wgc_eq_gdi: usize,
    wgc_eq_flt: usize,
    wgc_neither: usize,
    bbox: (u32, u32, u32, u32),
}

pub fn diag(d: &Disp) -> R<()> {
    let (w, h) = dims(d);
    let n = (w * h) as usize;
    let lut = lut(ratio_of(d));
    let wins = windows_z();

    // Controls.
    let g_a = gdi_copy(d.rect.left, d.rect.top, w as i32, h as i32)?;
    std::thread::sleep(Duration::from_millis(250));
    let g_b = gdi_copy(d.rect.left, d.rect.top, w as i32, h as i32)?;
    let gdi_ctl = (0..n).filter(|&i| rgb(&g_a, i) != rgb(&g_b, i)).count();
    let t = Instant::now();
    let f_a = float_cold(d)?;
    let t_fa = ms(t);
    std::thread::sleep(Duration::from_millis(250));
    let f_b = float_cold(d)?;
    let flt_ctl = (0..n).filter(|&i| f_a[i * 8..i * 8 + 6] != f_b[i * 8..i * 8 + 6]).count();
    println!("controls: two GDI copies 250 ms apart differ in {gdi_ctl} pixels; two float frames ~{:.0} ms apart differ in {flt_ctl} pixels", 250.0 + t_fa);

    // Pairs at different gaps.
    let mut main = None;
    for gap in [20u64, 250, 500] {
        let (g, f, gm) = pair(d, gap)?;
        let diff = (0..n).filter(|&i| conv_px(&f, i, &lut) != rgb(&g, i)).count();
        println!("pair GDI then float, gap {gm:.0} ms: differing {diff} of {n}");
        if gap == 250 {
            main = Some((g, f));
        }
    }
    let (g, f) = main.unwrap();
    // Is the GDI copy different from either float control the same way? (methods vs time)
    let d_fa = (0..n).filter(|&i| conv_px(&f_a, i, &lut) != rgb(&g_a, i)).count();
    println!("GDI control copy vs float control frame: differing {d_fa}");

    // Third opinion.
    let wgc = match wgc_frame(d) {
        Ok((v, nb, t)) => {
            println!("WGC frame (R16G16B16A16Float) in {t:.0} ms, border disabled: {nb}");
            Some(v)
        }
        Err(err) => {
            println!("WGC frame failed: {err}");
            None
        }
    };

    // Mask and ownership.
    let mut owner = vec![u16::MAX; n];
    for (k, wi) in wins.iter().enumerate().rev() {
        if wi.cloaked != 0 {
            continue;
        }
        let x0 = (wi.rect.left - d.rect.left).clamp(0, w as i32) as u32;
        let x1 = (wi.rect.right - d.rect.left).clamp(0, w as i32) as u32;
        let y0 = (wi.rect.top - d.rect.top).clamp(0, h as i32) as u32;
        let y1 = (wi.rect.bottom - d.rect.top).clamp(0, h as i32) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                owner[(y * w + x) as usize] = k as u16;
            }
        }
    }
    let mut mask = Vec::with_capacity(n);
    let mut aggs: HashMap<u16, Agg> = HashMap::new();
    let (mut wg_all_g, mut wg_all_f, mut total) = (0usize, 0usize, 0usize);
    for i in 0..n {
        let gp = rgb(&g, i);
        let fp = conv_px(&f, i, &lut);
        let wp = wgc.as_ref().map(|v| conv_px(v, i, &lut));
        if let Some(wp) = wp {
            wg_all_g += (wp == gp) as usize;
            wg_all_f += (wp == fp) as usize;
        }
        if gp == fp {
            mask.push([0, 0, 0]);
            continue;
        }
        total += 1;
        mask.push([255, 255, 255]);
        let a = aggs.entry(owner[i]).or_insert_with(|| Agg { bbox: (u32::MAX, u32::MAX, 0, 0), ..Default::default() });
        a.n += 1;
        let (x, y) = (i as u32 % w, i as u32 / w);
        a.bbox = (a.bbox.0.min(x), a.bbox.1.min(y), a.bbox.2.max(x), a.bbox.3.max(y));
        for c in 0..3 {
            let dv = gp[c] as i32 - fp[c] as i32;
            a.sum[c] += dv as i64;
            if dv.abs() > a.max[c].abs() {
                a.max[c] = dv;
            }
        }
        a.gdi_black += (gp == [0, 0, 0]) as usize;
        a.flt_black += (fp == [0, 0, 0]) as usize;
        *a.pairs.entry((gp[1], fp[1])).or_insert(0) += 1;
        if let Some(wp) = wp {
            if wp == gp {
                a.wgc_eq_gdi += 1;
            } else if wp == fp {
                a.wgc_eq_flt += 1;
            } else {
                a.wgc_neither += 1;
            }
        }
    }
    let p = super::super::out_dir().join("p2-diag-mask.png");
    save_png_rgb(&p, w, h, &mask)?;
    println!("differing pixels (GDI 250 ms before float): {total}; mask written to out\\p2-diag-mask.png");
    if wgc.is_some() {
        println!("whole screen: WGC equals GDI in {wg_all_g} pixels, equals duplication in {wg_all_f}, of {n}");
    }
    let mut v: Vec<_> = aggs.into_iter().collect();
    v.sort_by(|a, b| b.1.n.cmp(&a.1.n));
    println!("by topmost window covering the pixel (z-order rectangles; GDI minus float, G channel pairs gdi->float):");
    for (k, a) in v {
        let desc = if k == u16::MAX {
            "no window (desktop)".to_string()
        } else {
            let wi = &wins[k as usize];
            format!(
                "z{k} class \"{}\" process {} rect ({},{})-({},{}) exstyle {:#010x}{}{}{} affinity {}",
                wi.class,
                wi.process,
                wi.rect.left,
                wi.rect.top,
                wi.rect.right,
                wi.rect.bottom,
                wi.ex,
                if wi.ex & WS_EX_LAYERED.0 != 0 { " LAYERED" } else { "" },
                if wi.ex & WS_EX_TOPMOST.0 != 0 { " TOPMOST" } else { "" },
                if wi.ex & WS_EX_NOREDIRECTIONBITMAP.0 != 0 { " NOREDIRECTIONBITMAP" } else { "" },
                wi.affinity.map(|a| format!("{a:#x}")).unwrap_or("?".into())
            )
        };
        let mean: Vec<String> = (0..3).map(|c| format!("{:+.1}", a.sum[c] as f64 / a.n as f64)).collect();
        let mut pairs: Vec<_> = a.pairs.into_iter().collect();
        pairs.sort_by(|x, y| y.1.cmp(&x.1));
        let ps: Vec<String> = pairs.iter().take(8).map(|((g, f), c)| format!("{g}->{f}:{c}")).collect();
        println!("  {desc}");
        println!(
            "    differing {} in bbox ({},{})-({},{}); mean RGB {}; max RGB {:+} {:+} {:+}; GDI black {}, float black {}; WGC agrees with GDI {}, with float {}, neither {}",
            a.n,
            a.bbox.0,
            a.bbox.1,
            a.bbox.2,
            a.bbox.3,
            mean.join(" "),
            a.max[0],
            a.max[1],
            a.max[2],
            a.gdi_black,
            a.flt_black,
            a.wgc_eq_gdi,
            a.wgc_eq_flt,
            a.wgc_neither
        );
        println!("    G pairs: {}", ps.join(" "));
    }
    println!("all visible top-level windows on this display (z-order, top first):");
    for (k, wi) in wins.iter().enumerate() {
        if wi.rect.right <= d.rect.left || wi.rect.left >= d.rect.right || wi.rect.bottom <= d.rect.top || wi.rect.top >= d.rect.bottom {
            continue;
        }
        println!(
            "  z{k} \"{}\" {} ({},{})-({},{}) ex {:#010x} cloaked {} affinity {}",
            wi.class,
            wi.process,
            wi.rect.left,
            wi.rect.top,
            wi.rect.right,
            wi.rect.bottom,
            wi.ex,
            wi.cloaked,
            wi.affinity.map(|a| format!("{a:#x}")).unwrap_or("?".into())
        );
    }
    Ok(())
}
