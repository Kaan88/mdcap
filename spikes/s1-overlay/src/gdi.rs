use std::{
    ffi::c_void,
    slice,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::{Dwm::DwmFlush, Gdi::*};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, w};

use crate::{Clock, Result, height, width};

const CLASS: windows::core::PCWSTR = w!("mdcap S1 GDI Overlay");
static ACTIVATIONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub enum Method {
    Paint,
    Layered,
}

impl Method {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "paint" => Ok(Self::Paint),
            "layered" => Ok(Self::Layered),
            _ => Err("expected paint or layered".into()),
        }
    }
}

pub fn activations() -> usize {
    ACTIVATIONS.load(Ordering::Relaxed)
}

pub unsafe fn register() -> Result<()> {
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: GetModuleHandleW(None)?.into(),
        hCursor: LoadCursorW(None, IDC_CROSS)?,
        lpszClassName: CLASS,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        return Err(Error::from_thread().into());
    }
    Ok(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ACTIVATE if w.0 & 0xffff != WA_INACTIVE as usize => {
            ACTIVATIONS.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_SETFOCUS => {
            ACTIVATIONS.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            let source = HDC(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut c_void);
            let r = paint.rcPaint;
            if !source.is_invalid() && r.left < r.right && r.top < r.bottom {
                let _ = BitBlt(
                    hdc,
                    r.left,
                    r.top,
                    width(r) as i32,
                    height(r) as i32,
                    Some(source),
                    r.left,
                    r.top,
                    SRCCOPY,
                );
            }
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

pub fn virtual_desktop() -> RECT {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

pub struct Dib {
    dc: HDC,
    old: HGDIOBJ,
    bitmap: HBITMAP,
    pixels: *mut u32,
    pub rect: RECT,
}

impl Dib {
    pub unsafe fn new(rect: RECT) -> Result<Self> {
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return Err("empty DIB rectangle".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width(rect) as i32,
                biHeight: -(height(rect) as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(Error::from_thread().into());
        }
        let mut bits = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) => bitmap,
            Err(error) => {
                let _ = DeleteDC(dc);
                return Err(error.into());
            }
        };
        let old = SelectObject(dc, bitmap.into());
        if old.is_invalid() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            return Err("SelectObject failed for DIB".into());
        }
        Ok(Self {
            dc,
            old,
            bitmap,
            pixels: bits.cast(),
            rect,
        })
    }

    pub unsafe fn capture(rect: RECT) -> Result<Self> {
        Ok(Self::grab(rect, false, true, Clock::new()?)?.0)
    }

    pub unsafe fn grab(
        rect: RECT,
        compatible: bool,
        layered: bool,
        clock: Clock,
    ) -> Result<(Self, i64)> {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(Error::from_thread().into());
        }
        let result = (|| {
            let dib = if compatible {
                Self::compatible(rect, screen)?
            } else {
                Self::new(rect)?
            };
            let start = clock.now();
            BitBlt(
                dib.dc,
                0,
                0,
                width(rect) as i32,
                height(rect) as i32,
                Some(screen),
                rect.left,
                rect.top,
                if layered {
                    SRCCOPY | CAPTUREBLT
                } else {
                    SRCCOPY
                },
            )?;
            GdiFlush().ok()?;
            Ok((dib, clock.since(start)))
        })();
        ReleaseDC(None, screen);
        result
    }

    unsafe fn compatible(rect: RECT, screen: HDC) -> Result<Self> {
        let dc = CreateCompatibleDC(Some(screen));
        if dc.is_invalid() {
            return Err(Error::from_thread().into());
        }
        let bitmap = CreateCompatibleBitmap(screen, width(rect) as i32, height(rect) as i32);
        if bitmap.is_invalid() {
            let _ = DeleteDC(dc);
            return Err(Error::from_thread().into());
        }
        let old = SelectObject(dc, bitmap.into());
        if old.is_invalid() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            return Err("could not select compatible bitmap".into());
        }
        Ok(Self {
            dc,
            old,
            bitmap,
            pixels: std::ptr::null_mut(),
            rect,
        })
    }

    pub unsafe fn read_dib(&self) -> Result<Self> {
        let dib = Self::new(self.rect)?;
        BitBlt(
            dib.dc,
            0,
            0,
            width(self.rect) as i32,
            height(self.rect) as i32,
            Some(self.dc),
            0,
            0,
            SRCCOPY,
        )?;
        GdiFlush().ok()?;
        Ok(dib)
    }

    pub fn pixels(&self) -> &[u32] {
        assert!(
            !self.pixels.is_null(),
            "compatible bitmap requires read_dib"
        );
        unsafe {
            slice::from_raw_parts(
                self.pixels,
                width(self.rect) as usize * height(self.rect) as usize,
            )
        }
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        assert!(
            !self.pixels.is_null(),
            "compatible bitmap requires read_dib"
        );
        unsafe {
            slice::from_raw_parts_mut(
                self.pixels,
                width(self.rect) as usize * height(self.rect) as usize,
            )
        }
    }

    pub fn rgb(&self, rect: RECT) -> Vec<u8> {
        let stride = width(self.rect) as usize;
        let mut rgb = Vec::with_capacity(width(rect) as usize * height(rect) as usize * 3);
        for y in rect.top..rect.bottom {
            let row = (y - self.rect.top) as usize * stride;
            for x in rect.left..rect.right {
                let pixel = self.pixels()[row + (x - self.rect.left) as usize];
                rgb.extend([(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8]);
            }
        }
        rgb
    }
}

pub struct PaintWindow(pub HWND);

impl PaintWindow {
    pub unsafe fn new(rect: RECT) -> Result<Self> {
        Self::with_affinity(rect, true)
    }

    pub unsafe fn with_affinity(rect: RECT, exclude: bool) -> Result<Self> {
        let window = Self(CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            CLASS,
            WS_POPUP,
            rect.left,
            rect.top,
            width(rect) as i32,
            height(rect) as i32,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?);
        if exclude {
            SetWindowDisplayAffinity(window.0, WDA_EXCLUDEFROMCAPTURE)?;
        }
        Ok(window)
    }

    pub unsafe fn source(&self, dib: &Dib) {
        SetWindowLongPtrW(self.0, GWLP_USERDATA, dib.dc.0 as isize);
    }

    pub unsafe fn paint(&self) -> Result<()> {
        RedrawWindow(Some(self.0), None, None, RDW_INVALIDATE | RDW_UPDATENOW).ok()?;
        GdiFlush().ok()?;
        Ok(())
    }
}

impl Drop for PaintWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub unsafe fn unregister() {
    if let Ok(module) = GetModuleHandleW(None) {
        let _ = UnregisterClassW(CLASS, Some(module.into()));
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct View {
    pub hwnd: HWND,
    pub frame: Dib,
    method: Method,
    pub shown: i64,
}

impl View {
    pub unsafe fn new(rect: RECT, method: Method) -> Result<Self> {
        let frame = Dib::new(rect)?;
        let mut ex = WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        if matches!(method, Method::Layered) {
            ex |= WS_EX_LAYERED;
        }
        let hwnd = CreateWindowExW(
            ex,
            CLASS,
            CLASS,
            WS_POPUP,
            rect.left,
            rect.top,
            width(rect) as i32,
            height(rect) as i32,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, frame.dc.0 as isize);
        Ok(Self {
            hwnd,
            frame,
            method,
            shown: 0,
        })
    }

    pub fn render(&mut self, original: &Dib, selection: RECT) {
        let rect = self.frame.rect;
        let w = width(rect) as usize;
        for (row, (source, target)) in original
            .pixels()
            .chunks_exact(w)
            .zip(self.frame.pixels_mut().chunks_exact_mut(w))
            .enumerate()
        {
            for (&pixel, out) in source.iter().zip(target.iter_mut()) {
                let rb = (pixel & 0x00ff00ff) * 174 >> 8;
                let green = (pixel & 0x0000ff00) * 174 >> 8;
                *out = 0xff000000 | (rb & 0x00ff00ff) | (green & 0x0000ff00);
            }
            let y = rect.top + row as i32;
            if y < selection.top || y >= selection.bottom {
                continue;
            }
            let left = (selection.left - rect.left).clamp(0, w as i32) as usize;
            let right = (selection.right - rect.left).clamp(left as i32, w as i32) as usize;
            for (&pixel, out) in source[left..right].iter().zip(&mut target[left..right]) {
                *out = pixel | 0xff000000;
            }
        }
    }

    pub unsafe fn present(&mut self, clock: Clock, exclude: bool) -> Result<i64> {
        if matches!(self.method, Method::Layered) {
            self.layered()?;
        }
        if exclude {
            SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE)?;
        }
        self.shown = clock.now();
        let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        if matches!(self.method, Method::Paint) {
            self.redraw()?;
        }
        DwmFlush()?;
        Ok(clock.now())
    }

    pub unsafe fn redraw(&self) -> Result<()> {
        match self.method {
            Method::Paint => {
                RedrawWindow(Some(self.hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW).ok()?
            }
            Method::Layered => self.layered()?,
        }
        Ok(())
    }

    pub unsafe fn raise(&self) -> Result<()> {
        SetWindowPos(
            self.hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )?;
        Ok(())
    }

    unsafe fn layered(&self) -> Result<()> {
        let rect = self.frame.rect;
        let pos = POINT {
            x: rect.left,
            y: rect.top,
        };
        let size = SIZE {
            cx: width(rect) as i32,
            cy: height(rect) as i32,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            self.hwnd,
            None,
            Some(&pos),
            Some(&size),
            Some(self.frame.dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )?;
        Ok(())
    }

    pub unsafe fn hide(&self) {
        let _ = ShowWindow(self.hwnd, SW_HIDE);
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
