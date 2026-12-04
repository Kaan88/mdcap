use crate::{
    Clock, Result,
    gdi::{self, Dib, PaintWindow},
    height, width,
};
use std::{thread, time::Duration};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::{Dwm::DwmFlush, Gdi::*};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, w};

const DIM_CLASS: windows::core::PCWSTR = w!("mdcap S1 Constant Alpha Dim");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dim {
    Cpu,
    Plane,
    Worker,
    None,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub name: &'static str,
    dim: Dim,
    capture_layered: bool,
    pub compatible: bool,
    hidden_first: bool,
}

impl Options {
    pub fn parse(name: &str) -> Result<Self> {
        let mut cfg = Self {
            name: "plane",
            dim: Dim::Plane,
            capture_layered: true,
            compatible: false,
            hidden_first: false,
        };
        match name {
            "cpu" => {
                cfg.name = "cpu";
                cfg.dim = Dim::Cpu;
            }
            "plane" => {}
            "worker" => {
                cfg.name = "worker";
                cfg.dim = Dim::Worker;
            }
            "no-dim" => {
                cfg.name = "no-dim";
                cfg.dim = Dim::None;
            }
            "no-captureblt" => {
                cfg.name = "no-captureblt";
                cfg.capture_layered = false;
            }
            "ddb" => {
                cfg.name = "ddb";
                cfg.compatible = true;
            }
            "hidden-first" => {
                cfg.name = "hidden-first";
                cfg.hidden_first = true;
            }
            "ddb-hidden-first" => {
                cfg.name = "ddb-hidden-first";
                cfg.hidden_first = true;
                cfg.compatible = true;
            }
            _ => return Err("unknown GDI variant".into()),
        }
        Ok(cfg)
    }
}

pub struct Classes;
impl Classes {
    pub unsafe fn register() -> Result<Self> {
        gdi::register()?;
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(dim_proc),
            hInstance: instance,
            lpszClassName: DIM_CLASS,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            gdi::unregister();
            return Err(Error::from_thread().into());
        }
        Ok(Self)
    }
}

impl Drop for Classes {
    fn drop(&mut self) {
        unsafe {
            if let Ok(module) = GetModuleHandleW(None) {
                let _ = UnregisterClassW(DIM_CLASS, Some(module.into()));
            }
            gdi::unregister();
        }
    }
}

unsafe extern "system" fn dim_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

struct Shade(HWND);
impl Shade {
    unsafe fn new(rect: RECT) -> Result<Self> {
        let shade = Self(CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            DIM_CLASS,
            DIM_CLASS,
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
        SetLayeredWindowAttributes(shade.0, COLORREF(0), 82, LWA_ALPHA)?;
        SetWindowDisplayAffinity(shade.0, WDA_EXCLUDEFROMCAPTURE)?;
        Ok(shade)
    }

    unsafe fn hole(&self, rect: RECT, selection: RECT) -> Result<()> {
        let full = CreateRectRgn(0, 0, width(rect) as i32, height(rect) as i32);
        if full.is_invalid() {
            return Err(Error::from_thread().into());
        }
        let hole = CreateRectRgn(
            selection.left - rect.left,
            selection.top - rect.top,
            selection.right - rect.left,
            selection.bottom - rect.top,
        );
        if hole.is_invalid() {
            let _ = DeleteObject(full.into());
            return Err(Error::from_thread().into());
        }
        let kind = CombineRgn(Some(full), Some(full), Some(hole), RGN_DIFF);
        let _ = DeleteObject(hole.into());
        if kind == RGN_ERROR || SetWindowRgn(self.0, Some(full), true) == 0 {
            let _ = DeleteObject(full.into());
            return Err("could not set selection hole".into());
        }
        Ok(())
    }
}

impl Drop for Shade {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub struct Session {
    paint: PaintWindow,
    shade: Option<Shade>,
    pub original: Dib,
    rendered: Option<Dib>,
    _classes: Option<Classes>,
    pub shown: i64,
    pub visible: i64,
}

impl Session {
    pub fn hwnd(&self) -> HWND {
        self.paint.0
    }

    pub unsafe fn hole(&mut self, selection: RECT) -> Result<()> {
        if let Some(shade) = &self.shade {
            shade.hole(self.original.rect, selection)?;
        }
        Ok(())
    }

    pub unsafe fn hide(&self) {
        if let Some(shade) = &self.shade {
            let _ = ShowWindow(shade.0, SW_HIDE);
        }
        let _ = ShowWindow(self.paint.0, SW_HIDE);
    }
}

fn dim(pixel: u32) -> u32 {
    let rb = (pixel & 0x00ff00ff) * 174 >> 8;
    let green = (pixel & 0x0000ff00) * 174 >> 8;
    (rb & 0x00ff00ff) | (green & 0x0000ff00)
}

pub unsafe fn open(
    clock: Clock,
    start: i64,
    cfg: Options,
    route: &str,
    classes_exist: bool,
) -> Result<Session> {
    let rect = gdi::virtual_desktop();
    let mut classes = None;
    let mut windows = 0;
    let make = |classes: &mut Option<Classes>| -> Result<_> {
        if !classes_exist {
            *classes = Some(Classes::register()?);
        }
        let paint = PaintWindow::new(rect)?;
        let shade = if cfg.dim == Dim::Plane {
            Some(Shade::new(rect)?)
        } else {
            None
        };
        Ok((paint, shade))
    };
    let before = clock.now();
    let prepared = if cfg.hidden_first {
        let prepared = make(&mut classes)?;
        windows += clock.since(before);
        Some(prepared)
    } else {
        None
    };
    let (original, blit) = Dib::grab(rect, cfg.compatible, cfg.capture_layered, clock)?;
    let pixels = clock.now();
    let (paint, shade) = if let Some(prepared) = prepared {
        prepared
    } else {
        let begin = clock.now();
        let prepared = make(&mut classes)?;
        windows += clock.since(begin);
        prepared
    };
    let mut session = Session {
        paint,
        shade,
        original,
        rendered: None,
        _classes: classes,
        shown: 0,
        visible: 0,
    };
    let mut dim_ticks = 0;
    let mut swap_ms = 0.0;
    if cfg.dim == Dim::Cpu {
        let begin = clock.now();
        let mut frame = Dib::new(rect)?;
        for (out, &pixel) in frame.pixels_mut().iter_mut().zip(session.original.pixels()) {
            *out = dim(pixel);
        }
        session.rendered = Some(frame);
        dim_ticks = clock.since(begin);
    }
    let (paint_ms, flush_ms) = thread::scope(|scope| -> Result<_> {
        let worker = if cfg.dim == Dim::Worker {
            let input = session.original.pixels();
            Some(scope.spawn(move || {
                let begin = clock.now();
                let output: Vec<u32> = input.iter().copied().map(dim).collect();
                (output, clock.since(begin))
            }))
        } else {
            None
        };
        let begin = clock.now();
        session
            .paint
            .source(session.rendered.as_ref().unwrap_or(&session.original));
        session.shown = clock.now();
        if let Some(shade) = &session.shade {
            let batch = BeginDeferWindowPos(2)?;
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
            let batch = DeferWindowPos(
                batch,
                session.paint.0,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                flags,
            )?;
            let batch = DeferWindowPos(batch, shade.0, Some(HWND_TOPMOST), 0, 0, 0, 0, flags)?;
            EndDeferWindowPos(batch)?;
        } else {
            let _ = ShowWindow(session.paint.0, SW_SHOWNOACTIVATE);
        }
        session.paint.paint()?;
        let painted = clock.now();
        DwmFlush()?;
        session.visible = clock.now();
        if let Some(worker) = worker {
            let (buffer, compute) = worker.join().map_err(|_| "dim worker panicked")?;
            dim_ticks = compute;
            let mut frame = Dib::new(rect)?;
            frame.pixels_mut().copy_from_slice(&buffer);
            session.paint.source(&frame);
            session.paint.paint()?;
            DwmFlush()?;
            swap_ms = clock.ms(clock.since(session.visible));
            session.rendered = Some(frame);
        }
        Ok((
            clock.ms(painted - begin),
            clock.ms(session.visible - painted),
        ))
    })?;
    println!(
        "FAST route={route} config={} pixels_ms={:.2} visible_ms={:.2} bitblt_ms={:.2} cpu_dim_ms={:.2} windows_ms={:.2} first_paint_ms={paint_ms:.2} dwm_ms={flush_ms:.2} worker_swap_ms={swap_ms:.2}",
        cfg.name,
        clock.ms(pixels - start),
        clock.ms(session.visible - start),
        clock.ms(blit),
        clock.ms(dim_ticks),
        clock.ms(windows)
    );
    Ok(session)
}

pub unsafe fn automatic(clock: Clock, start: i64, cfg: Options, route: &str) -> Result<()> {
    let fg = GetForegroundWindow();
    let activation = gdi::activations();
    let session = open(clock, start, cfg, route, false)?;
    let due = session.shown + clock.ticks(100);
    thread::sleep(Duration::from_secs_f64(
        clock.ms((due - clock.now()).max(0)) / 1000.0,
    ));
    session.hide();
    println!(
        "FAST_CLOSE route={route} dwell_ms={:.2} same_foreground={} activation_events={}",
        clock.ms(clock.since(session.shown)),
        fg == GetForegroundWindow(),
        gdi::activations() - activation
    );
    Ok(())
}
