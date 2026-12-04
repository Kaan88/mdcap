//! Part two: can the float frame taken ~250 ms after the key confirm a GDI copy?
//!
//! p2-first    first AcquireNextFrame on a static desktop, cold opens, both APIs, timeouts 0/50/500
//! p2-exclude  capture-excluded opaque and layered full-screen windows: are they in the frame?
//! p2-equal    GDI copy vs converted float frame over the whole display; animated square
//! p2-cost     time and memory of the whole check for 3440x1440 and 800x600 selections, Trim

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[path = "diag.rs"]
mod diag;

use super::{Disp, R, Rule, convert, e, h2f, ratio_of};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn qpc() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut v);
    }
    v
}
fn qpf() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut v);
    }
    v
}

fn private_mib() -> f64 {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        );
        c.PrivateUsage as f64 / 1048576.0
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Api {
    Old8,
    Float1,
}

struct Dup {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: Option<IDXGIOutputDuplication>,
    t_dev: f64,
    t_open: f64,
}

fn device(d: &Disp) -> R<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(
            &d.adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .map_err(e("D3D11CreateDevice"))?;
        Ok((dev.unwrap(), ctx.unwrap()))
    }
}

fn open_dup(d: &Disp, dev: &ID3D11Device, api: Api) -> R<IDXGIOutputDuplication> {
    unsafe {
        match api {
            Api::Old8 => d.output.DuplicateOutput(dev).map_err(e("DuplicateOutput")),
            Api::Float1 => d
                .output
                .DuplicateOutput1(dev, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT])
                .map_err(e("DuplicateOutput1")),
        }
    }
}

fn open(d: &Disp, api: Api) -> R<Dup> {
    let t = Instant::now();
    let (dev, ctx) = device(d)?;
    let t_dev = ms(t);
    let t = Instant::now();
    let dup = open_dup(d, &dev, api)?;
    Ok(Dup { dev, ctx, dup: Some(dup), t_dev, t_open: ms(t) })
}

impl Dup {
    /// Releases everything; with `trim`, clears the context and trims the DXGI device first.
    fn close(mut self, trim: bool) {
        unsafe {
            self.dup = None;
            self.ctx.ClearState();
            self.ctx.Flush();
            if trim {
                if let Ok(d3) = self.dev.cast::<IDXGIDevice3>() {
                    d3.Trim();
                }
            }
        }
    }
}

struct Acq {
    /// Ok(true) a frame was acquired (must be released), Ok(false) timed out.
    got: bool,
    info: DXGI_OUTDUPL_FRAME_INFO,
    tex: Option<ID3D11Texture2D>,
    t: f64,
}

fn acquire(dup: &IDXGIOutputDuplication, timeout: u32) -> R<Acq> {
    let t = Instant::now();
    unsafe {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        match dup.AcquireNextFrame(timeout, &mut info, &mut res) {
            Ok(()) => {
                let tex = res.map(|r| r.cast::<ID3D11Texture2D>()).transpose().map_err(e("tex"))?;
                Ok(Acq { got: true, info, tex, t: ms(t) })
            }
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(Acq { got: false, info, tex: None, t: ms(t) }),
            Err(err) => Err(format!("AcquireNextFrame: {err}")),
        }
    }
}

/// The method under test: first acquire with `first_timeout`; if it gives no image
/// (timeout, or pointer-only), release and acquire again (100 ms) up to 4 times.
/// Returns (acq with image, attempts, total ms).
fn acquire_image(dup: &IDXGIOutputDuplication, first_timeout: u32) -> R<(Acq, u32, f64)> {
    let t = Instant::now();
    let mut to = first_timeout;
    for n in 1..=5 {
        let a = acquire(dup, to)?;
        if a.got && a.info.LastPresentTime != 0 {
            return Ok((a, n, ms(t)));
        }
        if a.got {
            unsafe {
                let _ = dup.ReleaseFrame();
            }
        }
        to = 100;
    }
    Err(format!("no image after 5 acquires, {:.0} ms", ms(t)))
}

fn readback(dev: &ID3D11Device, ctx: &ID3D11DeviceContext, tex: &ID3D11Texture2D, x: u32, y: u32, w: u32, h: u32) -> R<(Vec<u8>, bool)> {
    unsafe {
        let mut td = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut td);
        let float = td.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        let bpp = if float { 8 } else { 4 };
        let sd = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: td.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut st = None;
        dev.CreateTexture2D(&sd, None, Some(&mut st)).map_err(e("staging"))?;
        let st: ID3D11Texture2D = st.unwrap();
        let bx = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        ctx.CopySubresourceRegion(&st, 0, 0, 0, 0, tex, 0, Some(&bx));
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).map_err(e("Map"))?;
        let row = (w * bpp) as usize;
        let mut v = vec![0u8; row * h as usize];
        for yy in 0..h as usize {
            std::ptr::copy_nonoverlapping((m.pData as *const u8).add(yy * m.RowPitch as usize), v.as_mut_ptr().add(yy * row), row);
        }
        ctx.Unmap(&st, 0);
        Ok((v, float))
    }
}

/// Half-float bits -> 8-bit sRGB by the S2 rule, for every half value.
fn lut(ratio: f64) -> Vec<u8> {
    (0..=0xffffu32)
        .map(|h| {
            let f = h2f(h as u16);
            if f.is_nan() { 0 } else { convert(Rule::Srgb, f, ratio) }
        })
        .collect()
}

/// GDI BitBlt of a screen rectangle (physical pixels), BGRA top-down.
fn gdi_copy(x: i32, y: i32, w: i32, h: i32) -> R<Vec<u8>> {
    unsafe {
        let sdc = GetDC(None);
        let mdc = CreateCompatibleDC(Some(sdc));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(mdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(e("DIB"))?;
        let old = SelectObject(mdc, bmp.into());
        let r = BitBlt(mdc, 0, 0, w, h, Some(sdc), x, y, SRCCOPY);
        let _ = GdiFlush();
        let v = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
        SelectObject(mdc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mdc);
        ReleaseDC(None, sdc);
        r.map_err(e("BitBlt"))?;
        Ok(v)
    }
}

/// Converted float pixel (RGB 8-bit) at index i of an RGBA-half buffer.
fn conv_px(f: &[u8], i: usize, lut: &[u8]) -> [u8; 3] {
    let g = |k: usize| lut[u16::from_le_bytes([f[i * 8 + k], f[i * 8 + k + 1]]) as usize];
    [g(0), g(2), g(4)]
}

struct Diff {
    equal: usize,
    differ: usize,
    max: i32,
    tiles: Vec<(u32, u32, usize)>, // 64-px tile x, y (pixels), differing count
}

fn compare(fl: &[u8], gdi: &[u8], w: u32, h: u32, lut: &[u8]) -> Diff {
    let tw = w.div_ceil(64);
    let mut tiles = vec![0usize; (tw * h.div_ceil(64)) as usize];
    let (mut equal, mut differ, mut max) = (0, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            let c = conv_px(fl, i, lut);
            let g = [gdi[i * 4 + 2], gdi[i * 4 + 1], gdi[i * 4]];
            if c == g {
                equal += 1;
            } else {
                differ += 1;
                tiles[((y / 64) * tw + x / 64) as usize] += 1;
                for k in 0..3 {
                    max = max.max((c[k] as i32 - g[k] as i32).abs());
                }
            }
        }
    }
    let tiles = tiles
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(t, n)| ((t as u32 % tw) * 64, (t as u32 / tw) * 64, *n))
        .collect();
    Diff { equal, differ, max, tiles }
}

fn tiles_str(t: &[(u32, u32, usize)]) -> String {
    let mut s: Vec<String> = t.iter().take(12).map(|(x, y, n)| format!("({x},{y}):{n}")).collect();
    if t.len() > 12 {
        s.push(format!("... {} tiles in all", t.len()));
    }
    s.join(" ")
}

// ------------------------------------------------------------------ windows

static COLOR: AtomicU32 = AtomicU32::new(0x808080);
static ANIM: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_TIMER => {
                let n = ANIM.fetch_add(1, Ordering::Relaxed);
                COLOR.store([0x0000ff, 0x00ff00, 0xff0000, 0x00ffff][(n % 4) as usize], Ordering::Relaxed);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let b = CreateSolidBrush(COLORREF(COLOR.load(Ordering::Relaxed)));
                FillRect(dc, &ps.rcPaint, b);
                let _ = DeleteObject(b.into());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn make_window(x: i32, y: i32, w: i32, h: i32, layered: bool, exclude: bool, color: u32) -> R<(HWND, String)> {
    make_window_a(x, y, w, h, if layered { 128 } else { 255 }, exclude, color)
}

fn make_window_a(x: i32, y: i32, w: i32, h: i32, alpha: u8, exclude: bool, color: u32) -> R<(HWND, String)> {
    COLOR.store(color, Ordering::Relaxed);
    let layered = alpha < 255;
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(e("module"))?;
        let cls = w!("mdcap_s2_p2");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: cls, ..Default::default() };
        RegisterClassW(&wc);
        let mut ex = WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        if layered {
            ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
        }
        let hwnd = CreateWindowExW(ex, cls, w!("mdcap S2 p2"), WS_POPUP, x, y, w, h, None, None, Some(hinst.into()), None)
            .map_err(e("CreateWindowExW"))?;
        if layered {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA).map_err(e("SetLayeredWindowAttributes"))?;
        }
        let aff = if exclude {
            match SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                Ok(()) => {
                    let mut a = 0u32;
                    let _ = GetWindowDisplayAffinity(hwnd, &mut a);
                    format!("WDA_EXCLUDEFROMCAPTURE set, affinity reads back {a:#x}")
                }
                Err(err) => format!("SetWindowDisplayAffinity failed: {err}"),
            }
        } else {
            "no affinity".into()
        };
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
        Ok((hwnd, aff))
    }
}

fn pump_for(d: Duration) {
    let t = Instant::now();
    unsafe {
        while t.elapsed() < d {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}

// ------------------------------------------------------------------ commands

pub fn run(cmd: &str, ds: &[Disp], idx: usize) -> R<()> {
    let d = ds.get(idx).ok_or("no such display")?;
    if cmd == "p2-idle" {
        println!("{}", idle_ms());
        return Ok(());
    }
    println!("[{cmd}: last user input {:.1} s ago at start]", idle_ms() as f64 / 1000.0);
    let r = run_inner(cmd, d);
    println!("[{cmd}: last user input {:.1} s ago at end]", idle_ms() as f64 / 1000.0);
    r
}

pub fn idle_ms() -> u32 {
    unsafe {
        let mut l = windows::Win32::UI::Input::KeyboardAndMouse::LASTINPUTINFO {
            cbSize: size_of::<windows::Win32::UI::Input::KeyboardAndMouse::LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::GetLastInputInfo(&mut l);
        windows::Win32::System::SystemInformation::GetTickCount().wrapping_sub(l.dwTime)
    }
}

fn run_inner(cmd: &str, d: &Disp) -> R<()> {
    match cmd {
        "p2-first" => first(d),
        "p2-diag" => diag::diag(d),
        "p2-exclude" => with_kicker(d, || exclude(d)),
        "p2-equal" => with_kicker(d, || equal(d)),
        "p2-cost" => with_kicker(d, || cost(d)),
        "p2-kick" => kick_test(d),
        _ => Err("unknown p2 command".into()),
    }
}

fn dims(d: &Disp) -> (u32, u32) {
    ((d.rect.right - d.rect.left) as u32, (d.rect.bottom - d.rect.top) as u32)
}

/// 1. First AcquireNextFrame after a cold open on a static desktop. Prints only at the end.
fn first(d: &Disp) -> R<()> {
    let f = qpf() as f64;
    let mut lines = Vec::new();
    let mut summary = Vec::new();
    for api in [Api::Old8, Api::Float1] {
        for to in [0u32, 50, 500] {
            let (mut full, mut timeouts, mut ptr_only, mut rescued) = (0, 0, 0, 0);
            let mut times = Vec::new();
            for i in 0..10 {
                let t_all = Instant::now();
                let dp = open(d, api)?;
                let dup = dp.dup.clone().unwrap();
                let a = acquire(&dup, to)?;
                let now = qpc();
                let mut line = format!(
                    "{} to={to:>3} #{i}: dev {:.1} ms, open {:.1} ms, acquire {:.1} ms -> ",
                    if api == Api::Old8 { "DuplicateOutput      " } else { "DuplicateOutput1 FP16" },
                    dp.t_dev,
                    dp.t_open,
                    a.t
                );
                let have_image = a.got && a.info.LastPresentTime != 0;
                if !a.got {
                    timeouts += 1;
                    line += "TIMEOUT";
                } else {
                    line += &format!(
                        "LastPresentTime {} (image {:.0} ms old), AccumulatedFrames {}, pointer update {}, masked {}",
                        if a.info.LastPresentTime != 0 { "set" } else { "0" },
                        if a.info.LastPresentTime != 0 { (now - a.info.LastPresentTime) as f64 / f * 1000.0 } else { 0.0 },
                        a.info.AccumulatedFrames,
                        a.info.LastMouseUpdateTime != 0,
                        a.info.ProtectedContentMaskedOut.as_bool()
                    );
                    if have_image {
                        full += 1;
                    } else {
                        ptr_only += 1;
                    }
                    unsafe {
                        let _ = dup.ReleaseFrame();
                    }
                }
                if !have_image {
                    // Method: release and acquire again.
                    match acquire_image(&dup, 100) {
                        Ok((b, n, t)) => {
                            rescued += 1;
                            line += &format!("; re-acquire got image after {n} more acquire(s), {t:.1} ms");
                            drop(b);
                            unsafe {
                                let _ = dup.ReleaseFrame();
                            }
                        }
                        Err(err) => line += &format!("; re-acquire: {err}"),
                    }
                }
                times.push(ms(t_all));
                drop(dup);
                dp.close(true);
                lines.push(line);
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            summary.push(format!(
                "{:<22} timeout {to:>3} ms: full image on first acquire {full}/10, timeout {timeouts}, pointer-only {ptr_only}, rescued by re-acquire {rescued}; open+acquire total min {:.0} / median {:.0} / max {:.0} ms",
                if api == Api::Old8 { "DuplicateOutput" } else { "DuplicateOutput1 FP16" },
                times[0],
                times[5],
                times[9]
            ));
        }
    }
    for l in lines {
        println!("{l}");
    }
    println!();
    for s in summary {
        println!("{s}");
    }
    Ok(())
}

/// Full float frame of the display, cold open.
fn float_frame(d: &Disp) -> R<(Vec<u8>, DXGI_OUTDUPL_FRAME_INFO, f64, u32)> {
    let (w, h) = dims(d);
    let t = Instant::now();
    let dp = open(d, Api::Float1)?;
    let dup = dp.dup.clone().unwrap();
    let (a, n, _) = get_image(&dup)?;
    let (v, _) = readback(&dp.dev, &dp.ctx, a.tex.as_ref().unwrap(), 0, 0, w, h)?;
    let info = a.info;
    drop(a);
    unsafe {
        let _ = dup.ReleaseFrame();
    }
    drop(dup);
    dp.close(true);
    Ok((v, info, ms(t), n))
}

/// 2. Capture-excluded windows.
fn exclude(d: &Disp) -> R<()> {
    let (w, h) = dims(d);
    let lut = lut(ratio_of(d));
    let fg0 = foreground();
    let (before, bi, bt, _) = float_frame(d)?;
    let mut prev_during: Option<Vec<u8>> = None;
    println!("before: frame in {bt:.0} ms, masked {}", bi.ProtectedContentMaskedOut.as_bool());
    for (layered, color, name) in [(false, 0x00ff00ffu32, "opaque magenta"), (true, 0x000000, "layered black, alpha 128 (dimming)")] {
        let t = Instant::now();
        let (hwnd, aff) = make_window(d.rect.left, d.rect.top, w as i32, h as i32, layered, true, color)?;
        pump_for(Duration::from_millis(300));
        let r = float_frame(d);
        pump_for(Duration::from_millis(1000).saturating_sub(t.elapsed()));
        let fg = foreground();
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        pump_for(Duration::from_millis(300));
        let (during, di, dt, n) = r?;
        let (mut same, mut black, mut magenta, mut halfdark, mut other) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let mut other_tiles = std::collections::BTreeMap::new();
        let mut hd_tiles = std::collections::BTreeMap::new();
        if let Some(prev) = &prev_during {
            let dd = (0..(w * h) as usize).filter(|&i| during[i * 8..i * 8 + 6] != prev[i * 8..i * 8 + 6]).count();
            println!("  this frame vs the previous variant's frame: {dd} pixels differ");
        }
        for i in 0..(w * h) as usize {
            let b = conv_px(&before, i, &lut);
            let c = conv_px(&during, i, &lut);
            if during[i * 8..i * 8 + 6] == before[i * 8..i * 8 + 6] {
                same += 1;
            } else if c == [0, 0, 0] {
                black += 1;
            } else if c == [255, 0, 255] {
                magenta += 1;
            } else if (0..3).all(|k| (c[k] as i32 - b[k] as i32 / 2).abs() <= 2 && b[k] > 8) {
                halfdark += 1;
                *hd_tiles.entry(((i as u32 % w) / 64 * 64, (i as u32 / w) / 64 * 64)).or_insert(0usize) += 1;
            } else {
                other += 1;
                *other_tiles.entry(((i as u32 % w) / 64 * 64, (i as u32 / w) / 64 * 64)).or_insert(0usize) += 1;
            }
        }
        let tl: Vec<(u32, u32, usize)> = other_tiles.into_iter().map(|((x, y), n)| (x, y, n)).collect();
        println!("{name} full-screen window, {aff}:");
        println!(
            "  frame in {dt:.0} ms ({n} acquire(s)), ProtectedContentMaskedOut {}; of {} pixels: identical to before {same}, black {black}, window colour {magenta}, half-dark (window blended) {halfdark}, other changes {other}",
            di.ProtectedContentMaskedOut.as_bool(),
            w * h
        );
        if !tl.is_empty() {
            println!("  other changes in tiles: {}", tiles_str(&tl));
        }
        let ht: Vec<(u32, u32, usize)> = hd_tiles.into_iter().map(|((x, y), n)| (x, y, n)).collect();
        println!("  half-dark pixels in tiles: {}", tiles_str(&ht));
        prev_during = Some(during.clone());
        println!("  window activated: {}", if fg == hwnd { "YES" } else { "no" });
    }
    println!("foreground before {:?}, after {:?}", fg0.0, foreground().0);
    Ok(())
}

/// 3 + 4. GDI vs converted float, whole display; animated square.
fn equal(d: &Disp) -> R<()> {
    let (w, h) = dims(d);
    let ratio = ratio_of(d);
    let lut = lut(ratio);
    let mut cur = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cur);
    }
    let gdi = gdi_copy(d.rect.left, d.rect.top, w as i32, h as i32)?;
    std::thread::sleep(Duration::from_millis(250));
    let (fl, info, t, n) = float_frame(d)?;
    let df = compare(&fl, &gdi, w, h, &lut);
    println!("whole display {w}x{h}: GDI BitBlt, 250 ms later float frame ({t:.0} ms, {n} acquire(s)), converted by the S2 rule");
    println!(
        "  equal {} / {}, differing {}, largest channel difference {}",
        df.equal,
        w * h,
        df.differ,
        df.max
    );
    if !df.tiles.is_empty() {
        println!("  differing 64-px tiles (x,y):count: {}", tiles_str(&df.tiles));
    }
    println!(
        "  pointer at ({}, {}); frame pointer visible {}, at ({}, {}); masked {}",
        cur.x,
        cur.y,
        info.PointerPosition.Visible.as_bool(),
        info.PointerPosition.Position.x,
        info.PointerPosition.Position.y,
        info.ProtectedContentMaskedOut.as_bool()
    );
    // 4. HDR content?
    let (mut mx, mut above) = (0f32, 0usize);
    for i in 0..(w * h) as usize {
        let mut hi = false;
        for k in [0, 2, 4] {
            let v = h2f(u16::from_le_bytes([fl[i * 8 + k], fl[i * 8 + k + 1]]));
            mx = mx.max(v);
            hi |= v > ratio as f32 * 1.001;
        }
        above += hi as usize;
    }
    println!(
        "  largest scRGB value {mx:.4} ({:.0} nits), pixels above SDR white: {above} ({:.4} %)",
        mx * 80.0,
        above as f64 * 100.0 / (w * h) as f64
    );

    // Animated square, top right; rect A contains it, rect B is beside it.
    let (sx, sy, ss) = (d.rect.right - 72, d.rect.top + 8, 64);
    let t0 = Instant::now();
    let (hwnd, _) = make_window(sx, sy, ss, ss, false, false, 0x0000ff)?;
    unsafe {
        SetTimer(Some(hwnd), 1, 30, None);
    }
    pump_for(Duration::from_millis(300));
    let a = (sx - 16, sy, 96i32, 80i32);
    let b = (sx - 16 - 200, sy, 96i32, 80i32);
    let ga = gdi_copy(a.0, a.1, a.2, a.3)?;
    let gb = gdi_copy(b.0, b.1, b.2, b.3)?;
    pump_for(Duration::from_millis(250));
    let r = float_frame(d);
    pump_for(Duration::from_millis(1000).saturating_sub(t0.elapsed()));
    let fg = foreground();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    let (fl, _, _, _) = r?;
    for (name, rc, g) in [("rect containing the animated square", a, ga), ("rect beside it", b, gb)] {
        let mut sub = Vec::with_capacity((rc.2 * rc.3 * 8) as usize);
        for y in 0..rc.3 {
            let o = (((rc.1 - d.rect.top + y) as u32 * w + (rc.0 - d.rect.left) as u32) * 8) as usize;
            sub.extend_from_slice(&fl[o..o + (rc.2 * 8) as usize]);
        }
        let c = compare(&sub, &g, rc.2 as u32, rc.3 as u32, &lut);
        println!(
            "  {name} at ({}, {}) {}x{}: equal {}, differing {} -> {}",
            rc.0,
            rc.1,
            rc.2,
            rc.3,
            c.equal,
            c.differ,
            if c.differ == 0 { "UNCHANGED" } else { "CHANGED" }
        );
    }
    println!("  animated window activated: {}", if fg == hwnd { "YES" } else { "no" });
    Ok(())
}

/// 4 + 5. Cost of the whole check and memory.
fn cost(d: &Disp) -> R<()> {
    let (w, h) = dims(d);
    let ratio = ratio_of(d);
    let t = Instant::now();
    let lut = lut(ratio);
    println!("LUT (65536 halves -> 8-bit) built in {:.1} ms (once per SDR white level)", ms(t));
    let sels = [("3440x1440 (whole display)", 0u32, 0u32, w, h), ("800x600", (w - 800) / 2, (h - 600) / 2, 800, 600)];
    for (name, x, y, sw, sh) in sels {
        for run in 0..3 {
            let trim = run > 0;
            let p0 = private_mib();
            let gdi = gdi_copy(d.rect.left + x as i32, d.rect.top + y as i32, sw as i32, sh as i32)?;
            let p_gdi = private_mib();
            let t_all = Instant::now();
            let dp = open(d, Api::Float1)?;
            let dup = dp.dup.clone().unwrap();
            let (a, n, t_acq) = get_image(&dup)?;
            let t = Instant::now();
            let (fl, _) = readback(&dp.dev, &dp.ctx, a.tex.as_ref().unwrap(), x, y, sw, sh)?;
            let t_rb = ms(t);
            let t = Instant::now();
            let c = compare(&fl, &gdi, sw, sh, &lut);
            let t_cmp = ms(t);
            let total = ms(t_all);
            let p_during = private_mib();
            drop(a);
            unsafe {
                let _ = dup.ReleaseFrame();
            }
            drop(dup);
            let t = Instant::now();
            let (t_dev, t_open) = (dp.t_dev, dp.t_open);
            dp.close(trim);
            let t_close = ms(t);
            let p_after = private_mib();
            std::thread::sleep(Duration::from_millis(1000));
            let p_later = private_mib();
            drop(fl);
            drop(gdi);
            println!(
                "{name} run {run}: device {t_dev:.1} + duplication {t_open:.1} + acquire {t_acq:.1} ({n}) + readback {t_rb:.1} + convert&compare {t_cmp:.1} = {total:.1} ms; close{} {t_close:.1} ms; equal {} differing {}",
                if trim { " with Trim" } else { " WITHOUT Trim" },
                c.equal,
                c.differ
            );
            println!(
                "    private MiB: before {p0:.1}, after GDI copy {p_gdi:.1}, during {p_during:.1}, after close {p_after:.1}, 1 s later (buffers dropped) {p_later:.1}"
            );
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ kick

thread_local! {
    static KICKER: std::cell::Cell<Option<HWND>> = const { std::cell::Cell::new(None) };
}

/// Repaints the kicker window (if any) with a new colour so the compositor presents a frame.
fn kick() -> bool {
    KICKER.with(|k| match k.get() {
        Some(h) => unsafe {
            let c = COLOR.load(Ordering::Relaxed) ^ 0x000001;
            COLOR.store(c, Ordering::Relaxed);
            let _ = InvalidateRect(Some(h), None, false);
            let _ = UpdateWindow(h);
            true
        },
        None => false,
    })
}

/// Acquire with kick: acquire(0); if no image, kick and acquire(100), up to 3 kicks.
fn acquire_kicked(dup: &IDXGIOutputDuplication) -> R<(Acq, u32, f64)> {
    let t = Instant::now();
    let a = acquire(dup, 0)?;
    if a.got && a.info.LastPresentTime != 0 {
        return Ok((a, 0, ms(t)));
    }
    if a.got {
        unsafe {
            let _ = dup.ReleaseFrame();
        }
    }
    for n in 1..=3 {
        if !kick() {
            break;
        }
        let a = acquire(dup, 100)?;
        if a.got && a.info.LastPresentTime != 0 {
            return Ok((a, n, ms(t)));
        }
        if a.got {
            unsafe {
                let _ = dup.ReleaseFrame();
            }
        }
    }
    Err(format!("no image after kicks, {:.0} ms", ms(t)))
}

/// What the tests use: acquire(0); then kicks if a kicker window exists; then plain re-acquire.
/// n: 0 = first acquire, 1..3 = kicks, 10+k = plain re-acquire attempt k.
fn get_image(dup: &IDXGIOutputDuplication) -> R<(Acq, u32, f64)> {
    let t = Instant::now();
    match acquire_kicked(dup) {
        Ok(r) => Ok(r),
        Err(_) => {
            let (a, n, _) = acquire_image(dup, 100)?;
            Ok((a, 10 + n, ms(t)))
        }
    }
}

/// A 1x1 capture-excluded window in the top right corner used to provoke a present.
fn with_kicker<T>(d: &Disp, f: impl FnOnce() -> R<T>) -> R<T> {
    let (h, _) = make_window_a(d.rect.right - 1, d.rect.top, 1, 1, 255, true, 0x202020)?;
    KICKER.with(|k| k.set(Some(h)));
    pump_for(Duration::from_millis(100));
    let r = f();
    KICKER.with(|k| k.set(None));
    unsafe {
        let _ = DestroyWindow(h);
    }
    r
}

fn kick_test(d: &Disp) -> R<()> {
    let f = qpf() as f64;
    let variants: [(&str, u8, bool); 3] = [
        ("1x1 opaque, WDA_EXCLUDEFROMCAPTURE", 255, true),
        ("1x1 layered alpha 1, not excluded", 1, false),
        ("1x1 layered alpha 1, WDA_EXCLUDEFROMCAPTURE", 1, true),
    ];
    let (x, y) = (d.rect.right - 1, d.rect.top);
    let mut out = Vec::new();
    for (name, alpha, ex) in variants {
        let (hwnd, aff) = make_window_a(x, y, 1, 1, alpha, ex, 0x202020)?;
        KICKER.with(|k| k.set(Some(hwnd)));
        pump_for(Duration::from_millis(300));
        let (mut ok, mut times) = (0, Vec::new());
        let mut notes = Vec::new();
        for _ in 0..5 {
            let dp = open(d, Api::Float1)?;
            let dup = dp.dup.clone().unwrap();
            let t = Instant::now();
            match acquire_kicked(&dup) {
                Ok((a, n, tt)) => {
                    let age = (qpc() - a.info.LastPresentTime) as f64 / f * 1000.0;
                    ok += 1;
                    times.push(tt);
                    notes.push(format!("{n} kick(s) {tt:.1} ms age {age:.1} ms masked {}", a.info.ProtectedContentMaskedOut.as_bool()));
                    drop(a);
                    unsafe {
                        let _ = dup.ReleaseFrame();
                    }
                }
                Err(err) => notes.push(format!("{err} ({:.0} ms)", ms(t))),
            }
            drop(dup);
            dp.close(true);
            pump_for(Duration::from_millis(20));
        }
        KICKER.with(|k| k.set(None));
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        out.push(format!("{name} ({aff}): image {ok}/5; {}", notes.join("; ")));
        pump_for(Duration::from_millis(200));
    }
    for l in out {
        println!("{l}");
    }
    Ok(())
}
