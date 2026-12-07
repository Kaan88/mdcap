//! R5 gate program. A standalone exe (no package) that opens the WGC source on the real desktop
//! and checks, in the pixels of the delivered frames and of the screen:
//!
//! 1. no yellow capture border on screen (GDI screen grab of the display edges, with and without
//!    capture) and none in frames;
//! 2. the pointer is in the frames when asked for and absent when not;
//! 3. a `WDA_EXCLUDEFROMCAPTURE` window is absent from the frames while an ordinary window next
//!    to it is present.
//!
//! Run: `cargo run -p mdcap-media --example r5_gate --release -- <outdir>`. Test windows are
//! shown for a few seconds and closed. PNG evidence goes to `<outdir>`.

#![cfg(windows)]

use mdcap_clip::{Pixels, png};
use mdcap_media::{CaptureSource, Pixel, SourceOptions, Target, WgcSource};
use mdcap_model::geom::Rect;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::{
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
                ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
            },
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
                CreateCompatibleDC, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject,
                GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

type R<T> = Result<T, Box<dyn std::error::Error>>;

/// A decoded picture: BGRA bytes, top-down.
struct Shot {
    w: usize,
    h: usize,
    bgra: Vec<u8>,
}

impl Shot {
    fn px(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.w + x) * 4;
        [self.bgra[i + 2], self.bgra[i + 1], self.bgra[i]] // r, g, b
    }

    fn save(&self, path: &PathBuf) {
        let mut rgba = self.bgra.clone();
        for p in rgba.as_chunks_mut::<4>().0.iter_mut() {
            p.swap(0, 2);
            p[3] = 255;
        }
        if let Some(px) = Pixels::new(self.w as u32, self.h as u32, &rgba) {
            let _ = std::fs::write(path, png(&px));
        }
    }
}

unsafe fn readback(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
) -> R<Shot> {
    unsafe {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut d);
        d.Usage = D3D11_USAGE_STAGING;
        d.BindFlags = 0;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        d.MiscFlags = 0;
        let mut staging = None;
        dev.CreateTexture2D(&d, None, Some(&mut staging))?;
        let staging = staging.ok_or("no staging")?;
        ctx.CopyResource(&staging, tex);
        let mut m = Default::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let (w, h) = (d.Width as usize, d.Height as usize);
        let mut bgra = vec![0u8; w * h * 4];
        for y in 0..h {
            let row = std::slice::from_raw_parts(
                (m.pData as *const u8).add(y * m.RowPitch as usize),
                w * 4,
            );
            bgra[y * w * 4..(y + 1) * w * 4].copy_from_slice(row);
        }
        ctx.Unmap(&staging, 0);
        Ok(Shot { w, h, bgra })
    }
}

/// A GDI grab of a desktop rectangle (what is on the screen, composed by the system).
unsafe fn screen_grab(r: Rect) -> R<Shot> {
    unsafe {
        let dc = GetDC(None);
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, r.w, r.h);
        let old = SelectObject(mem, bmp.into());
        BitBlt(mem, 0, 0, r.w, r.h, Some(dc), r.x, r.y, SRCCOPY)?;
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: r.w,
                biHeight: -r.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; r.w as usize * r.h as usize * 4];
        GetDIBits(
            mem,
            bmp,
            0,
            r.h as u32,
            Some(bgra.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, dc);
        Ok(Shot {
            w: r.w as usize,
            h: r.h as usize,
            bgra,
        })
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// A topmost, flat-colour, non-activating window at a desktop rectangle.
unsafe fn flat_window(r: Rect, rgb: (u8, u8, u8), exclude: bool, class: PCWSTR) -> R<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: CreateSolidBrush(COLORREF(
                rgb.0 as u32 | (rgb.1 as u32) << 8 | (rgb.2 as u32) << 16,
            )),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("mdcap R5 gate"),
            WS_POPUP,
            r.x,
            r.y,
            r.w,
            r.h,
            None,
            None,
            Some(inst.into()),
            None,
        )?;
        if exclude {
            SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

fn pump(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Captures frames for `ms` milliseconds; returns the last one read back.
fn grab(
    opts: SourceOptions,
    ms: u64,
    with_screen: Option<Rect>,
) -> R<(Shot, Option<Shot>, String, usize)> {
    let mut src = WgcSource::open(opts)?;
    let (dev, ctx) = (src.device().clone(), src.context().clone());
    let end = Instant::now() + Duration::from_millis(ms);
    let mut last = None;
    let mut count = 0;
    let mut screen = None;
    let mid = Instant::now() + Duration::from_millis(ms / 2);
    while Instant::now() < end {
        if let Some(f) = src.next_frame(Duration::from_millis(50))? {
            count += 1;
            last = Some(unsafe { readback(&dev, &ctx, &f.texture)? });
        }
        if screen.is_none()
            && Instant::now() > mid
            && src.border().resolved
            && let Some(r) = with_screen
        {
            screen = Some(unsafe { screen_grab(r)? });
        }
        pump(0);
    }
    let b = src.border().clone();
    let st = src.stats();
    let info = format!(
        "access={} resolved={} border_off_accepted={} {} stats={st:?} size={:?} visible={:?}",
        b.access,
        b.resolved,
        b.border_off_accepted,
        b.detail,
        src.size(),
        src.visible_size()
    );
    Ok((last.ok_or("no frame delivered")?, screen, info, count))
}

fn is_yellow(p: [u8; 3]) -> bool {
    p[0] > 200 && p[1] > 150 && p[2] < 90
}

/// Counts yellow pixels in the outer `band` pixels of a picture.
fn yellow_in_edges(s: &Shot, band: usize) -> usize {
    let mut n = 0;
    for y in 0..s.h {
        for x in 0..s.w {
            if (x < band || y < band || x + band >= s.w || y + band >= s.h) && is_yellow(s.px(x, y))
            {
                n += 1;
            }
        }
    }
    n
}

fn count_in(
    s: &Shot,
    r: (usize, usize, usize, usize),
    f: impl Fn([u8; 3]) -> bool,
) -> (usize, usize) {
    let (x0, y0, w, h) = r;
    let mut n = 0;
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            n += f(s.px(x, y)) as usize;
        }
    }
    (n, w * h)
}

fn near(p: [u8; 3], c: (u8, u8, u8)) -> bool {
    let d = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 6;
    d(p[0], c.0) && d(p[1], c.1) && d(p[2], c.2)
}

fn main() -> R<()> {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "r5-out".into()));
    std::fs::create_dir_all(&out)?;
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };

    // The primary display: bounds from the system.
    let (dw, dh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let display = Rect::new(0, 0, dw, dh);
    println!("display {}x{}", dw, dh);

    // Two flat windows in the middle of the display: A control (green), B excluded (magenta).
    let (aw, ah) = (400, 300);
    let ax = dw / 2 - aw - 20;
    let bx = dw / 2 + 20;
    let ay = dh / 2 - ah / 2;
    let green = (0, 200, 0);
    let magenta = (255, 0, 255);
    let wa = unsafe { flat_window(Rect::new(ax, ay, aw, ah), green, false, w!("MdcapR5A"))? };
    let wb = unsafe { flat_window(Rect::new(bx, ay, aw, ah), magenta, true, w!("MdcapR5B"))? };
    pump(400);
    // Region covering both windows plus a margin; odd size on purpose.
    let region = Rect::new(ax - 31, ay - 17, (bx + aw) - ax + 63, ah + 35);
    println!("region {:?} (odd size {}x{})", region, region.w, region.h);

    // The pointer sits over A, away from its edges; the original position is restored.
    let mut saved = POINT::default();
    unsafe { GetCursorPos(&mut saved)? };
    let hot = (ax + aw / 2, ay + ah / 2);
    unsafe { SetCursorPos(hot.0, hot.1)? };
    pump(200);

    // Position of A and B inside the region frame.
    let a_in = (
        (ax - region.x) as usize,
        (ay - region.y) as usize,
        aw as usize,
        ah as usize,
    );
    let b_in = (
        (bx - region.x) as usize,
        (ay - region.y) as usize,
        aw as usize,
        ah as usize,
    );
    let hot_in = ((hot.0 - region.x) as usize, (hot.1 - region.y) as usize);

    let mut verdicts: Vec<(&str, bool, String)> = Vec::new();

    // Baseline screen edges with no capture running.
    let base = unsafe { screen_grab(display)? };
    let base_yellow = yellow_in_edges(&base, 8);
    base.save(&out.join("screen-baseline.png"));

    for pointer in [true, false] {
        let tag = if pointer { "on" } else { "off" };
        let opts = SourceOptions {
            target: Target::Region(region),
            pointer,
            pixel: Pixel::Bgra8,
            hide_border: true,
        };
        let (shot, _, info, n) = grab(opts, 1500, None)?;
        shot.save(&out.join(format!("region-pointer-{tag}.png")));
        println!(
            "region pointer={tag}: {}x{} frames={n} [{info}]",
            shot.w, shot.h
        );
        // A: green fill; pointer pixels are those near the hotspot that are not green.
        let win = (hot_in.0 - 12, hot_in.1 - 12, 40, 40);
        let (diff, total) = count_in(&shot, win, |p| !near(p, green));
        println!("  non-green pixels within 40x40 of the hotspot: {diff} of {total}");
        let (g, gt) = count_in(&shot, a_in, |p| near(p, green));
        let (m, _) = count_in(&shot, b_in, |p| near(p, magenta));
        let (m_all, _) = count_in(&shot, (0, 0, shot.w, shot.h), |p| near(p, magenta));
        println!(
            "  control window A green: {g} of {gt}; excluded window B magenta pixels in B area: {m}, anywhere: {m_all}"
        );
        // Padding: odd region, frame is even-sized and the extra column/row is black.
        println!(
            "  frame size {}x{} (region {}x{})",
            shot.w, shot.h, region.w, region.h
        );
        if pointer {
            verdicts.push((
                "pointer on is visible",
                diff > 20,
                format!("{diff} non-green px near hotspot"),
            ));
        } else {
            verdicts.push((
                "pointer off is absent",
                diff == 0,
                format!("{diff} non-green px near hotspot"),
            ));
        }
        verdicts.push((
            if pointer {
                "exclusion (run with pointer on)"
            } else {
                "exclusion (run with pointer off)"
            },
            m_all == 0 && g > gt * 9 / 10,
            format!("magenta px {m_all}, control green {g}/{gt}"),
        ));
        verdicts.push((
            "region frame even-sized and exact",
            shot.w % 2 == 0
                && shot.h % 2 == 0
                && shot.w == (region.w as usize + 1) & !1
                && shot.h == (region.h as usize + 1) & !1,
            format!("{}x{}", shot.w, shot.h),
        ));
    }

    // Display capture with the screen grabbed while the session is live.
    let opts = SourceOptions {
        target: Target::Display(display),
        pointer: false,
        pixel: Pixel::Bgra8,
        hide_border: true,
    };
    let (shot, screen, info, n) = grab(opts, 2500, Some(display))?;
    shot.save(&out.join("display-frame.png"));
    let screen = screen.ok_or("no screen grab")?;
    screen.save(&out.join("screen-during-capture.png"));
    let frame_yellow = yellow_in_edges(&shot, 8);
    let screen_yellow = yellow_in_edges(&screen, 8);
    println!("display capture frames={n} [{info}]");
    println!(
        "yellow pixels in 8px edge band: screen baseline {base_yellow}, screen during capture {screen_yellow}, frame {frame_yellow}"
    );
    verdicts.push((
        "no capture border on screen",
        screen_yellow <= base_yellow,
        format!("screen edge yellow {base_yellow} -> {screen_yellow} while capturing; {info}"),
    ));
    verdicts.push((
        "no capture border in frames",
        frame_yellow <= base_yellow,
        format!("frame edge yellow {frame_yellow}"),
    ));
    let (m_disp, _) = count_in(
        &shot,
        (bx as usize, ay as usize, aw as usize, ah as usize),
        |p| near(p, magenta),
    );
    verdicts.push((
        "exclusion in the display frame",
        m_disp == 0,
        format!("magenta px in B area {m_disp}"),
    ));

    // Brief FP16 smoke open (the HDR path of R7): one frame arrives in the half-float format.
    {
        let mut fp = WgcSource::open(SourceOptions {
            pixel: Pixel::Fp16,
            ..opts
        })?;
        let end = Instant::now() + Duration::from_millis(1500);
        let mut seen = None;
        while seen.is_none() && Instant::now() < end {
            if let Some(f) = fp.next_frame(Duration::from_millis(50))? {
                seen = Some((f.format, f.width, f.height));
            }
        }
        println!("fp16 smoke: {seen:?}");
        verdicts.push((
            "FP16 source opens and delivers a half-float frame",
            seen.is_some_and(|(f, _, _)| {
                f == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT
            }),
            format!("{seen:?}"),
        ));
    }

    // Positive control: the same capture without asking for the border to go. If the screen grab
    // cannot see a border here, the "no border" verdict above says nothing.
    let ctl = SourceOptions {
        hide_border: false,
        ..opts
    };
    let (_, ctl_screen, ctl_info, _) = grab(ctl, 2500, Some(display))?;
    let ctl_screen = ctl_screen.ok_or("no control grab")?;
    ctl_screen.save(&out.join("screen-control-border-requested.png"));
    let ctl_yellow = yellow_in_edges(&ctl_screen, 8);
    println!("control (border not hidden) [{ctl_info}]: yellow in 8px edge band = {ctl_yellow}");
    verdicts.push((
        "control: screen grab can see a border when one is requested",
        ctl_yellow > 100,
        format!("{ctl_yellow} yellow px with the border left on"),
    ));

    unsafe {
        let _ = SetCursorPos(saved.x, saved.y);
        let _ = DestroyWindow(wa);
        let _ = DestroyWindow(wb);
    }
    pump(100);

    println!("\nVERDICTS");
    for (name, ok, why) in &verdicts {
        println!("  {}  {name}: {why}", if *ok { "PASS" } else { "FAIL" });
    }
    Ok(())
}
