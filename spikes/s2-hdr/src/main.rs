//! Spike S2: is the HDR capture path exact?
//!
//! s2-hdr list                 displays, HDR state, SDR white, luminance, bit depth, gamma ramp
//! s2-hdr capture [n]          one frame by desktop duplication (float when HDR is on), saved to out\
//! s2-hdr sdr-exact [n]        test card window, capture, convert, compare to the drawn values
//! s2-hdr hdr-roundtrip [n]    JPEG XR write/read of a synthetic half-float picture and of a float capture
//!
//! n is the display index from `list`; default is the first HDR display, else 0.

mod part2;

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::ColorSystem::GetDeviceGammaRamp;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

type R<T> = std::result::Result<T, String>;

fn e<E: std::fmt::Display>(ctx: &str) -> impl FnOnce(E) -> String + '_ {
    move |err| format!("{ctx}: {err}")
}

// ---------------------------------------------------------------- displays

struct Disp {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput6,
    adapter_name: String,
    name: String,
    rect: RECT,
    rotation: i32,
    color_space: DXGI_COLOR_SPACE_TYPE,
    bits: u32,
    min_lum: f32,
    max_lum: f32,
    max_full_lum: f32,
    sdr_white_nits: Option<f32>,
    adv: Option<(bool, bool, bool, bool, u32, i32)>, // supported, enabled, wide enforced, force disabled, bits, encoding
    gamma_max_dev: Option<i32>,
}

impl Disp {
    fn hdr(&self) -> bool {
        self.color_space == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    }
}

fn wstr(a: &[u16]) -> String {
    let n = a.iter().position(|&c| c == 0).unwrap_or(a.len());
    String::from_utf16_lossy(&a[..n])
}

struct DcInfo {
    gdi_name: String,
    sdr_white_nits: Option<f32>,
    adv: Option<(bool, bool, bool, bool, u32, i32)>,
}

fn displayconfig() -> Vec<DcInfo> {
    let mut out = Vec::new();
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return out;
        }
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![std::mem::zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![std::mem::zeroed(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
            != ERROR_SUCCESS
        {
            return out;
        }
        paths.truncate(np as usize);
        for p in &paths {
            let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = p.sourceInfo.adapterId;
            src.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                continue;
            }
            let mut white: DISPLAYCONFIG_SDR_WHITE_LEVEL = std::mem::zeroed();
            white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
            white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
            white.header.adapterId = p.targetInfo.adapterId;
            white.header.id = p.targetInfo.id;
            let sdr_white_nits = if DisplayConfigGetDeviceInfo(&mut white.header) == 0 {
                // Value is in thousandths of 80 nits.
                Some(white.SDRWhiteLevel as f32 / 1000.0 * 80.0)
            } else {
                None
            };
            let mut adv: DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO = std::mem::zeroed();
            adv.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
            adv.header.size = size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
            adv.header.adapterId = p.targetInfo.adapterId;
            adv.header.id = p.targetInfo.id;
            let adv = if DisplayConfigGetDeviceInfo(&mut adv.header) == 0 {
                let v = adv.Anonymous.value;
                Some((v & 1 != 0, v & 2 != 0, v & 4 != 0, v & 8 != 0, adv.bitsPerColorChannel, adv.colorEncoding.0))
            } else {
                None
            };
            out.push(DcInfo { gdi_name: wstr(&src.viewGdiDeviceName), sdr_white_nits, adv });
        }
    }
    out
}

fn gamma_ramp_deviation(gdi_name: &str) -> Option<i32> {
    unsafe {
        let name = HSTRING::from(gdi_name);
        let dc = CreateDCW(w!("DISPLAY"), &name, PCWSTR::null(), None);
        if dc.is_invalid() {
            return None;
        }
        let mut ramp = [0u16; 3 * 256];
        let ok = GetDeviceGammaRamp(dc, ramp.as_mut_ptr() as *mut c_void).as_bool();
        let _ = DeleteDC(dc);
        if !ok {
            return None;
        }
        let mut dev = 0i32;
        for c in 0..3 {
            for i in 0..256 {
                let d = (ramp[c * 256 + i] as i32 - (i as i32) * 257).abs();
                dev = dev.max(d);
            }
        }
        Some(dev)
    }
}

fn displays() -> R<Vec<Disp>> {
    let dc = displayconfig();
    let mut v = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(e("CreateDXGIFactory1"))?;
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            ai += 1;
            let ad = adapter.GetDesc1().map_err(e("adapter desc"))?;
            let mut oi = 0;
            while let Ok(o) = adapter.EnumOutputs(oi) {
                oi += 1;
                let output: IDXGIOutput6 = o.cast().map_err(e("IDXGIOutput6"))?;
                let d = output.GetDesc1().map_err(e("GetDesc1"))?;
                let name = wstr(&d.DeviceName);
                let info = dc.iter().find(|i| i.gdi_name == name);
                v.push(Disp {
                    adapter: adapter.clone(),
                    output,
                    adapter_name: wstr(&ad.Description),
                    gamma_max_dev: gamma_ramp_deviation(&name),
                    name,
                    rect: d.DesktopCoordinates,
                    rotation: d.Rotation.0,
                    color_space: d.ColorSpace,
                    bits: d.BitsPerColor,
                    min_lum: d.MinLuminance,
                    max_lum: d.MaxLuminance,
                    max_full_lum: d.MaxFullFrameLuminance,
                    sdr_white_nits: info.and_then(|i| i.sdr_white_nits),
                    adv: info.and_then(|i| i.adv),
                });
            }
        }
    }
    Ok(v)
}

fn print_displays(ds: &[Disp]) {
    for (i, d) in ds.iter().enumerate() {
        println!("display {i}: {} on {}", d.name, d.adapter_name);
        println!(
            "  desktop rect ({}, {})-({}, {}) = {}x{}, rotation {}",
            d.rect.left,
            d.rect.top,
            d.rect.right,
            d.rect.bottom,
            d.rect.right - d.rect.left,
            d.rect.bottom - d.rect.top,
            d.rotation
        );
        println!(
            "  HDR: {} (DXGI colour space {}), bits per colour {}",
            if d.hdr() { "ON" } else { "off" },
            d.color_space.0,
            d.bits
        );
        println!(
            "  luminance: min {:.4} nits, max {:.1} nits, max full frame {:.1} nits",
            d.min_lum, d.max_lum, d.max_full_lum
        );
        match d.sdr_white_nits {
            Some(n) => println!("  SDR white level: {n:.1} nits (ratio to 80 nits: {:.4})", n / 80.0),
            None => println!("  SDR white level: query failed"),
        }
        match d.adv {
            Some((s, en, w, f, b, enc)) => println!(
                "  advanced colour: supported {s}, enabled {en}, wide colour enforced (ACM) {w}, force disabled {f}, bits {b}, encoding {enc}"
            ),
            None => println!("  advanced colour: query failed"),
        }
        match d.gamma_max_dev {
            Some(0) => println!("  gamma ramp: identity"),
            Some(x) => println!("  gamma ramp: NOT identity, largest deviation {x} of 65535 (Night light or a gamma tool?)"),
            None => println!("  gamma ramp: could not be read"),
        }
    }
}

// ---------------------------------------------------------------- capture

struct Frame {
    w: u32,
    h: u32,
    float: bool,
    data: Vec<u8>, // tightly packed rows: 8 bytes (RGBA half) or 4 bytes (BGRA) a pixel
}

impl Frame {
    /// Linear scRGB RGB of a float frame.
    fn px_f(&self, x: u32, y: u32) -> [f32; 3] {
        let o = (y as usize * self.w as usize + x as usize) * 8;
        let g = |k: usize| h2f(u16::from_le_bytes([self.data[o + k], self.data[o + k + 1]]));
        [g(0), g(2), g(4)]
    }
    /// RGB of an 8-bit frame.
    fn px_8(&self, x: u32, y: u32) -> [u8; 3] {
        let o = (y as usize * self.w as usize + x as usize) * 4;
        [self.data[o + 2], self.data[o + 1], self.data[o]]
    }
}

fn capture(d: &Disp, float: bool) -> R<Frame> {
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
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
        let dev = dev.unwrap();
        let ctx = ctx.unwrap();
        let formats = if float { [DXGI_FORMAT_R16G16B16A16_FLOAT] } else { [DXGI_FORMAT_B8G8R8A8_UNORM] };
        let dup = d.output.DuplicateOutput1(&dev, 0, &formats).map_err(e("DuplicateOutput1"))?;
        let dd = dup.GetDesc();
        let got_float = dd.ModeDesc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        if got_float != float {
            return Err(format!("duplication gave format {} not the one asked", dd.ModeDesc.Format.0));
        }
        let mut tex: Option<ID3D11Texture2D> = None;
        for _ in 0..20 {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match dup.AcquireNextFrame(500, &mut info, &mut res) {
                Ok(()) => {
                    if info.LastPresentTime != 0 {
                        tex = Some(res.unwrap().cast().map_err(e("texture"))?);
                        break;
                    }
                    let _ = dup.ReleaseFrame();
                }
                Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                Err(err) => return Err(format!("AcquireNextFrame: {err}")),
            }
        }
        let tex = tex.ok_or("no frame with an image after 20 tries")?;
        let mut td = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut td);
        let sd = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            BindFlags: 0,
            MiscFlags: 0,
            MipLevels: 1,
            ArraySize: 1,
            ..td
        };
        let mut st: Option<ID3D11Texture2D> = None;
        dev.CreateTexture2D(&sd, None, Some(&mut st)).map_err(e("staging"))?;
        let st = st.unwrap();
        ctx.CopyResource(&st, &tex);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).map_err(e("Map"))?;
        let bpp = if float { 8 } else { 4 };
        let row = td.Width as usize * bpp;
        let mut data = vec![0u8; row * td.Height as usize];
        for y in 0..td.Height as usize {
            let src = (m.pData as *const u8).add(y * m.RowPitch as usize);
            std::ptr::copy_nonoverlapping(src, data.as_mut_ptr().add(y * row), row);
        }
        ctx.Unmap(&st, 0);
        let _ = dup.ReleaseFrame();
        Ok(Frame { w: td.Width, h: td.Height, float, data })
    }
}

// ---------------------------------------------------------------- colour

fn h2f(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let ex = ((h >> 10) & 0x1f) as i32;
    let m = (h & 0x3ff) as f32;
    s * match ex {
        0 => m * 2f32.powi(-24),
        31 => {
            if m == 0.0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + m / 1024.0) * 2f32.powi(ex - 15),
    }
}

fn srgb_to_lin(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}
fn lin_to_srgb(l: f64) -> f64 {
    if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}
fn q8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[derive(Clone, Copy)]
enum Rule {
    /// The rule in DESIGN.md: divide by SDR white / 80, inverse sRGB curve, round.
    Srgb,
    /// Same with a pure 2.2 power instead of the piecewise sRGB curve.
    Gamma22,
}

fn convert(rule: Rule, lin: f32, ratio: f64) -> u8 {
    let l = lin as f64 / ratio;
    match rule {
        Rule::Srgb => q8(lin_to_srgb(l)),
        Rule::Gamma22 => q8(l.max(0.0).powf(1.0 / 2.2)),
    }
}

// ---------------------------------------------------------------- WIC

fn wic() -> R<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(e("WIC factory")) }
}

fn wic_write(path: &PathBuf, container: &GUID, fmt: &GUID, w: u32, h: u32, stride: u32, px: &[u8], lossless_jxr: bool) -> R<()> {
    unsafe {
        let f = wic()?;
        let stream = f.CreateStream().map_err(e("CreateStream"))?;
        stream
            .InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)
            .map_err(e("open for write"))?;
        let enc = f.CreateEncoder(container, std::ptr::null()).map_err(e("CreateEncoder"))?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache).map_err(e("encoder init"))?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut bag: Option<IPropertyBag2> = None;
        enc.CreateNewFrame(&mut frame, &mut bag).map_err(e("CreateNewFrame"))?;
        let frame = frame.unwrap();
        let bag = bag.unwrap();
        if lossless_jxr {
            let mut name: Vec<u16> = "Lossless\0".encode_utf16().collect();
            let pb = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
            let val = VARIANT::from(true);
            bag.Write(1, &pb, &val).map_err(e("set Lossless"))?;
        }
        frame.Initialize(&bag).map_err(e("frame init"))?;
        frame.SetSize(w, h).map_err(e("SetSize"))?;
        let mut pf = *fmt;
        frame.SetPixelFormat(&mut pf).map_err(e("SetPixelFormat"))?;
        if pf != *fmt {
            return Err(format!("encoder changed the pixel format to {pf:?}"));
        }
        frame.WritePixels(h, stride, px).map_err(e("WritePixels"))?;
        frame.Commit().map_err(e("frame commit"))?;
        enc.Commit().map_err(e("encoder commit"))?;
        Ok(())
    }
}

/// Reads an image back in the given pixel format. Returns (w, h, native format, pixels).
fn wic_read(path: &PathBuf, fmt: &GUID, bpp: u32) -> R<(u32, u32, GUID, Vec<u8>)> {
    unsafe {
        let f = wic()?;
        let dec = f
            .CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .map_err(e("decoder"))?;
        let fr = dec.GetFrame(0).map_err(e("GetFrame"))?;
        let native = fr.GetPixelFormat().map_err(e("GetPixelFormat"))?;
        let (mut w, mut h) = (0, 0);
        fr.GetSize(&mut w, &mut h).map_err(e("GetSize"))?;
        let src: IWICBitmapSource = if native == *fmt {
            fr.cast().map_err(e("cast"))?
        } else {
            let c = f.CreateFormatConverter().map_err(e("converter"))?;
            c.Initialize(&fr, fmt, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                .map_err(e("converter init"))?;
            c.cast().map_err(e("cast"))?
        };
        let mut buf = vec![0u8; (w * h * bpp) as usize];
        src.CopyPixels(std::ptr::null(), w * bpp, &mut buf).map_err(e("CopyPixels"))?;
        Ok((w, h, native, buf))
    }
}

fn out_dir() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("out");
    let _ = std::fs::create_dir_all(&p);
    p
}

fn save_png_rgb(path: &PathBuf, w: u32, h: u32, rgb: &[[u8; 3]]) -> R<()> {
    let mut bgra = Vec::with_capacity(rgb.len() * 4);
    for p in rgb {
        bgra.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    wic_write(path, &GUID_ContainerFormatPng, &GUID_WICPixelFormat32bppBGRA, w, h, w * 4, &bgra, false)
}

/// The frame as 8-bit sRGB by the DESIGN.md rule.
fn frame_to_srgb8(f: &Frame, ratio: f64) -> Vec<[u8; 3]> {
    let mut v = Vec::with_capacity((f.w * f.h) as usize);
    for y in 0..f.h {
        for x in 0..f.w {
            v.push(if f.float {
                let p = f.px_f(x, y);
                [convert(Rule::Srgb, p[0], ratio), convert(Rule::Srgb, p[1], ratio), convert(Rule::Srgb, p[2], ratio)]
            } else {
                f.px_8(x, y)
            });
        }
    }
    v
}

fn ratio_of(d: &Disp) -> f64 {
    d.sdr_white_nits.unwrap_or(80.0) as f64 / 80.0
}

// ---------------------------------------------------------------- commands

fn cmd_capture(d: &Disp, idx: usize) -> R<()> {
    let t = Instant::now();
    let f = capture(d, d.hdr())?;
    println!(
        "captured display {idx}: {}x{} {} in {} ms",
        f.w,
        f.h,
        if f.float { "R16G16B16A16_FLOAT (scRGB)" } else { "B8G8R8A8_UNORM" },
        t.elapsed().as_millis()
    );
    let dir = out_dir();
    if f.float {
        let p = dir.join(format!("capture-{idx}.jxr"));
        wic_write(&p, &GUID_ContainerFormatWmp, &GUID_WICPixelFormat64bppRGBAHalf, f.w, f.h, f.w * 8, &f.data, true)?;
        println!("wrote {}", p.display());
        let (mut mx, mut over) = (0f32, 0usize);
        let r = ratio_of(d) as f32;
        for y in 0..f.h {
            for x in 0..f.w {
                for c in f.px_f(x, y) {
                    mx = mx.max(c);
                    if c > r * 1.0001 {
                        over += 1;
                    }
                }
            }
        }
        println!("largest scRGB value {mx:.4} ({:.0} nits); channel values above SDR white: {over}", mx * 80.0);
    }
    let p = dir.join(format!("capture-{idx}.png"));
    save_png_rgb(&p, f.w, f.h, &frame_to_srgb8(&f, ratio_of(d)))?;
    println!("wrote {} (8-bit sRGB{})", p.display(), if f.float { ", converted by the DESIGN.md rule" } else { ", bit for bit" });
    Ok(())
}

const CW: i32 = 256;
const CH: i32 = 128;

/// The card: rows 0-15 grey ramp 0..255, 16-31 red ramp, 32-47 green ramp, 48-63 blue ramp,
/// 64-127 pseudo-random colours (every pixel different). 0x00RRGGBB.
fn test_card() -> Vec<u32> {
    let mut v = vec![0u32; (CW * CH) as usize];
    let mut s: u32 = 0x1234_5678;
    for y in 0..CH {
        for x in 0..CW {
            let g = x as u32;
            v[(y * CW + x) as usize] = match y / 16 {
                0 => g << 16 | g << 8 | g,
                1 => g << 16,
                2 => g << 8,
                3 => g,
                _ => {
                    s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    s >> 8
                }
            };
        }
    }
    v
}

static CARD: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: CW,
                        biHeight: -CH,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let card = CARD.get().unwrap();
                SetDIBitsToDevice(dc, 0, 0, CW as u32, CH as u32, 0, 0, 0, CH as u32, card.as_ptr() as *const c_void, &bmi, DIB_RGB_COLORS);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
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
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Stats {
    exact: usize,
    wrong: usize,
    max_diff: i32,
}

fn cmd_sdr_exact(d: &Disp, idx: usize) -> R<()> {
    let card = CARD.get_or_init(test_card);
    // Top right corner of the display, 8 px in.
    let x = d.rect.right - CW - 8;
    let y = d.rect.top + 8;
    let float = d.hdr();
    let shown = Instant::now();
    let (frame, fg_before, fg_after, hwnd_val);
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(e("module"))?;
        let cls = w!("mdcap_s2_card");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: cls, ..Default::default() };
        RegisterClassW(&wc);
        fg_before = GetForegroundWindow();
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("mdcap S2 test card"),
            WS_POPUP,
            x,
            y,
            CW,
            CH,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(e("CreateWindowExW"))?;
        hwnd_val = hwnd;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
        pump_for(Duration::from_millis(400));
        frame = capture(d, float);
        let rest = Duration::from_millis(1000).saturating_sub(shown.elapsed());
        pump_for(rest);
        fg_after = GetForegroundWindow();
        let _ = DestroyWindow(hwnd);
    }
    let frame = frame?;
    println!(
        "test card {CW}x{CH} at ({x}, {y}) on display {idx}, up {} ms, captured as {}",
        shown.elapsed().as_millis(),
        if float { "float scRGB" } else { "8-bit BGRA" }
    );
    println!(
        "foreground window before {:?}, after {:?}, card window {:?}: card {} activated",
        fg_before.0,
        fg_after.0,
        hwnd_val.0,
        if fg_after == hwnd_val { "WAS" } else { "was not" }
    );
    let ox = (x - d.rect.left) as u32;
    let oy = (y - d.rect.top) as u32;
    if d.rotation > 1 {
        println!("warning: display is rotated ({}); coordinates assume no rotation", d.rotation);
    }
    let ratio = ratio_of(d);
    let rules: &[(Rule, &str)] = if float {
        &[(Rule::Srgb, "DESIGN.md rule (SDR white ratio, piecewise sRGB, round)"), (Rule::Gamma22, "pure gamma 2.2 instead of sRGB")]
    } else {
        &[(Rule::Srgb, "bit-for-bit copy")]
    };
    let mut got_png = Vec::new();
    for (ri, (rule, label)) in rules.iter().enumerate() {
        let mut st = [Stats::default(); 3];
        let mut worst = Vec::new();
        for cy in 0..CH as u32 {
            for cx in 0..CW as u32 {
                let want = card[(cy * CW as u32 + cx) as usize];
                let want = [(want >> 16) as u8, (want >> 8) as u8, want as u8];
                let got = if float {
                    let p = frame.px_f(ox + cx, oy + cy);
                    [convert(*rule, p[0], ratio), convert(*rule, p[1], ratio), convert(*rule, p[2], ratio)]
                } else {
                    frame.px_8(ox + cx, oy + cy)
                };
                if ri == 0 {
                    got_png.push(got);
                }
                for c in 0..3 {
                    let df = (got[c] as i32 - want[c] as i32).abs();
                    if df == 0 {
                        st[c].exact += 1;
                    } else {
                        st[c].wrong += 1;
                        if worst.len() < 8 {
                            worst.push((cx, cy, c, want[c], got[c]));
                        }
                    }
                    st[c].max_diff = st[c].max_diff.max(df);
                }
            }
        }
        println!("rule: {label}");
        for (c, n) in ["R", "G", "B"].iter().enumerate() {
            println!(
                "  {n}: exact {} / {}, wrong {}, largest difference {}",
                st[c].exact,
                CW * CH,
                st[c].wrong,
                st[c].max_diff
            );
        }
        for (cx, cy, c, w, g) in &worst {
            println!("    e.g. card ({cx}, {cy}) channel {c}: drawn {w}, got {g}");
        }
    }
    let dir = out_dir();
    save_png_rgb(&dir.join("sdr-exact-card-expected.png"), CW as u32, CH as u32, &card.iter().map(|v| [(v >> 16) as u8, (v >> 8) as u8, *v as u8]).collect::<Vec<_>>())?;
    save_png_rgb(&dir.join("sdr-exact-card-captured.png"), CW as u32, CH as u32, &got_png)?;
    if float {
        // Grey ramp diagnostics: captured linear value against sRGB(v) * ratio.
        let mut lines = String::from("level,captured_R,captured_G,captured_B,expected_srgb_lin_times_ratio,rel_err,implied_ratio\n");
        let mut max_rel = 0f64;
        for v in 0..256u32 {
            let p = frame.px_f(ox + v, oy + 8);
            let exp = srgb_to_lin(v as f64 / 255.0) * ratio;
            let rel = if exp > 0.0 { (p[1] as f64 - exp) / exp } else { p[1] as f64 };
            if v > 0 {
                max_rel = max_rel.max(rel.abs());
            }
            let implied = if v > 0 { p[1] as f64 / srgb_to_lin(v as f64 / 255.0) } else { 0.0 };
            lines += &format!("{v},{},{},{},{exp:.6},{rel:.6},{implied:.5}\n", p[0], p[1], p[2]);
        }
        std::fs::write(dir.join("sdr-exact-grey-ramp.csv"), lines).map_err(e("csv"))?;
        let w = frame.px_f(ox + 255, oy + 8);
        println!(
            "grey ramp: captured white (255) = {:.5} {:.5} {:.5}, queried ratio {ratio:.5}; largest relative error vs sRGB*ratio {max_rel:.5}",
            w[0], w[1], w[2]
        );
        println!("wrote out\\sdr-exact-grey-ramp.csv");
    }
    println!("wrote out\\sdr-exact-card-expected.png, out\\sdr-exact-card-captured.png");
    Ok(())
}

fn roundtrip_half(path: &PathBuf, w: u32, h: u32, px: &[u8]) -> R<()> {
    wic_write(path, &GUID_ContainerFormatWmp, &GUID_WICPixelFormat64bppRGBAHalf, w, h, w * 8, px, true)?;
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let (rw, rh, native, back) = wic_read(path, &GUID_WICPixelFormat64bppRGBAHalf, 8)?;
    if (rw, rh) != (w, h) {
        return Err(format!("size changed: {rw}x{rh}"));
    }
    let native_name = if native == GUID_WICPixelFormat64bppRGBAHalf {
        "64bppRGBAHalf".to_string()
    } else if native == GUID_WICPixelFormat64bppRGBHalf {
        "64bppRGBHalf".to_string()
    } else if native == GUID_WICPixelFormat128bppRGBAFloat {
        "128bppRGBAFloat".to_string()
    } else {
        format!("{native:?}")
    };
    let (mut diff_bits, mut diff_rgb, mut max_abs, mut max_rel) = (0usize, 0usize, 0f32, 0f32);
    for i in 0..(w * h * 4) as usize {
        let a = u16::from_le_bytes([px[i * 2], px[i * 2 + 1]]);
        let b = u16::from_le_bytes([back[i * 2], back[i * 2 + 1]]);
        if a != b {
            diff_bits += 1;
            if i % 4 != 3 {
                diff_rgb += 1;
            }
            let (fa, fb) = (h2f(a), h2f(b));
            let d = (fa - fb).abs();
            if d.is_finite() {
                max_abs = max_abs.max(d);
                if fa != 0.0 {
                    max_rel = max_rel.max(d / fa.abs());
                }
            }
        }
    }
    println!(
        "  {}: {w}x{h}, {size} bytes, decoded native format {native_name}; half values differing: {diff_bits} of {} ({diff_rgb} in RGB); largest abs diff {max_abs}, largest rel diff {max_rel}",
        path.file_name().unwrap().to_string_lossy(),
        w * h * 4
    );
    Ok(())
}

fn cmd_hdr_roundtrip(d: &Disp, idx: usize) -> R<()> {
    let dir = out_dir();
    // Synthetic HDR picture: every finite half value (both signs, subnormals, up to 65504) in RGB,
    // alpha 1.0, then a smooth 0..12.5 scRGB (0..1000 nits) ramp area.
    let (w, h) = (512u32, 256u32);
    let mut px = Vec::with_capacity((w * h * 8) as usize);
    let mut k: u32 = 0;
    for y in 0..h {
        for x in 0..w {
            let rgb: [u16; 3] = if y < 128 {
                let mut c = [0u16; 3];
                for v in c.iter_mut() {
                    // walk through all 63488 finite halves
                    let mut hv = (k % 65536) as u16;
                    if (hv >> 10) & 0x1f == 31 {
                        hv ^= 0x4000; // move inf/nan exponent to a finite one
                    }
                    *v = hv;
                    k = k.wrapping_add(1);
                }
                c
            } else {
                let f = x as f32 / (w - 1) as f32 * 12.5 * ((y - 128) as f32 / 127.0);
                let hv = f2h(f);
                [hv, hv, hv]
            };
            for c in rgb {
                px.extend_from_slice(&c.to_le_bytes());
            }
            px.extend_from_slice(&0x3c00u16.to_le_bytes());
        }
    }
    println!("JPEG XR round trip (Lossless = true, 64bppRGBAHalf):");
    roundtrip_half(&dir.join("hdr-synthetic.jxr"), w, h, &px)?;
    // A real float capture of the display (works on an SDR display too if DuplicateOutput1 allows it).
    match capture(d, true) {
        Ok(f) => {
            println!("  float capture of display {idx} ({}, HDR {}):", d.name, if d.hdr() { "on" } else { "off" });
            roundtrip_half(&dir.join(format!("hdr-capture-{idx}.jxr")), f.w, f.h, &f.data)?;
        }
        Err(err) => println!("  float capture of display {idx} not possible: {err}"),
    }
    Ok(())
}

fn f2h(f: f32) -> u16 {
    // Round to nearest even, for normal range values used by the ramp (0..12.5).
    if f == 0.0 {
        return 0;
    }
    let b = f.to_bits();
    let s = ((b >> 16) & 0x8000) as u16;
    let ex = ((b >> 23) & 0xff) as i32 - 127 + 15;
    if ex <= 0 {
        return s; // flush tiny values, unused here
    }
    let m = b & 0x7f_ffff;
    let mut hm = m >> 13;
    let rest = m & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && hm & 1 == 1) {
        hm += 1;
    }
    (s as u32 | ((ex as u32) << 10) + hm) as u16
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("list");
    let ds = match displays() {
        Ok(d) => d,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    };
    let idx = args
        .get(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| ds.iter().position(|d| d.hdr()).unwrap_or(0));
    let r = match cmd {
        "list" => {
            print_displays(&ds);
            Ok(())
        }
        "capture" | "sdr-exact" | "hdr-roundtrip" => match ds.get(idx) {
            None => Err(format!("no display {idx}")),
            Some(d) => match cmd {
                "capture" => cmd_capture(d, idx),
                "sdr-exact" => cmd_sdr_exact(d, idx),
                _ => cmd_hdr_roundtrip(d, idx),
            },
        },
        c if c.starts_with("p2-") => part2::run(c, &ds, idx),
        _ => Err("usage: s2-hdr p2-first|p2-exclude|p2-equal|p2-cost [n] | list | capture [n] | sdr-exact [n] | hdr-roundtrip [n]".into()),
    };
    if let Err(err) = r {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
