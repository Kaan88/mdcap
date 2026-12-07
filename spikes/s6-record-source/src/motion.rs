use crate::{
    fail,
    gpu::Gpu,
    telemetry::{self, Clock},
};
use std::{
    io::{BufWriter, Write},
    path::Path,
    time::{Duration, Instant},
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::*,
        },
        System::{LibraryLoader::*, Threading::*},
        UI::WindowsAndMessaging::*,
    },
};

pub const TITLE: PCWSTR = w!("mdcap S6 numbered motion probe");
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
pub const MARK_X: u32 = 32;
pub const MARK_Y: u32 = 32;
pub const MARK_WIDTH: u32 = 64;
pub const TAG: u32 = 0xA5D2_0000;
const CLASS: PCWSTR = w!("mdcap-s6-measurement");
const COVER: PCWSTR = w!("mdcap S6 temporary occluder");

unsafe extern "system" fn window_proc(wnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(wnd, msg, wp, lp)
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

pub unsafe fn run(g: &Gpu, duration: Duration, trace: &Path, move_cover: bool) -> Result<()> {
    let module: HINSTANCE = GetModuleHandleW(None)?.into();
    if RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: module,
        lpszClassName: CLASS,
        hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
        ..Default::default()
    }) == 0
    {
        return Err(Error::from_thread());
    }
    let r = g.display.DesktopCoordinates;
    let x = r.left + 192;
    let y = r.top + 144;
    let window = |title, x, y| -> Result<Window> {
        Ok(Window(CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            CLASS,
            title,
            WS_POPUP,
            x,
            y,
            WIDTH as i32,
            HEIGHT as i32,
            None,
            None,
            Some(module),
            None,
        )?))
    };
    let wnd = window(TITLE, x, y)?;
    let cover = move_cover
        .then(|| window(COVER, x + 140, y + 96))
        .transpose()?;
    let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
    let swap = factory.CreateSwapChainForHwnd(
        &g.device,
        wnd.0,
        &DXGI_SWAP_CHAIN_DESC1 {
            Width: WIDTH,
            Height: HEIGHT,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Scaling: DXGI_SCALING_STRETCH,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
            ..Default::default()
        },
        None,
        None,
    )?;
    factory.MakeWindowAssociation(wnd.0, DXGI_MWA_NO_ALT_ENTER)?;
    let swap2: IDXGISwapChain2 = swap.cast()?;
    swap2.SetMaximumFrameLatency(1)?;
    let ready = swap2.GetFrameLatencyWaitableObject();
    let back: ID3D11Texture2D = swap.GetBuffer(0)?;
    let mut view = None;
    g.device
        .CreateRenderTargetView(&back, None, Some(&mut view))?;
    let view = view.unwrap();
    let _ = ShowWindow(wnd.0, SW_SHOWNOACTIVATE);

    let clock = Clock::new()?;
    let mut rows = BufWriter::new(std::fs::File::create(trace)?);
    writeln!(rows, "id,phase,submit_hns,return_hns,present_count,stats_count,present_refresh,sync_refresh,sync_hns")?;
    rows.flush()?;
    let cpu = telemetry::cpu()?;
    let start = Instant::now();
    let mut id = 1;
    let mut phase = 0;
    println!(
        "motion_ready pid={} qpc_hns={}",
        std::process::id(),
        clock.now()?
    );
    while start.elapsed() < duration {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return Ok(());
            }
            DispatchMessageW(&msg);
        }
        if let Some(cover) = &cover {
            let elapsed = start.elapsed();
            if phase == 0 && elapsed >= duration / 3 {
                SetWindowPos(
                    wnd.0,
                    None,
                    x + 140,
                    y + 96,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                )?;
                phase = 1;
            }
            if phase == 1 && elapsed >= duration * 2 / 3 {
                SetWindowPos(
                    cover.0,
                    Some(HWND_TOPMOST),
                    x + 140,
                    y + 96,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW,
                )?;
                phase = 2;
            }
        }
        let wait = WaitForSingleObject(ready, 250);
        if wait == WAIT_TIMEOUT {
            continue;
        }
        if wait != WAIT_OBJECT_0 {
            return Err(fail("wait for flip swap chain failed"));
        }
        let x = id * 13 % WIDTH as i32;
        let y = id * 7 % HEIGHT as i32;
        let bars = [
            RECT {
                left: x,
                top: 0,
                right: (x + 170).min(WIDTH as i32),
                bottom: HEIGHT as i32,
            },
            RECT {
                left: 0,
                top: y,
                right: WIDTH as i32,
                bottom: (y + 90).min(HEIGHT as i32),
            },
        ];
        g.ctx.ClearRenderTargetView(&view, &[0.04, 0.08, 0.17, 1.]);
        g.ctx.ClearView(&view, &[0.9, 0.32, 0.08, 1.], Some(&bars));
        let tag = TAG | (id as u32 & 0xffff);
        let mut white = Vec::with_capacity(32);
        let mut black = Vec::with_capacity(32);
        for bit in 0..32 {
            let left = (MARK_X + 2 * bit) as i32;
            let top = MARK_Y as i32;
            let rect = RECT {
                left,
                top,
                right: left + 2,
                bottom: top + 2,
            };
            if (tag >> bit) & 1 != 0 {
                white.push(rect)
            } else {
                black.push(rect)
            }
        }
        g.ctx.ClearView(&view, &[0., 0., 0., 1.], Some(&black));
        g.ctx.ClearView(&view, &[1., 1., 1., 1.], Some(&white));
        let submit = clock.now()?;
        let status = swap.Present(1, DXGI_PRESENT(0));
        let returned = clock.now()?;
        status.ok()?;
        if status == DXGI_STATUS_OCCLUDED {
            std::thread::sleep(Duration::from_millis(7));
            continue;
        }
        let count = swap.GetLastPresentCount()?;
        let mut s = DXGI_FRAME_STATISTICS::default();
        let _ = swap.GetFrameStatistics(&mut s);
        writeln!(
            rows,
            "{id},{phase},{submit},{returned},{count},{},{},{},{}",
            s.PresentCount,
            s.PresentRefreshCount,
            s.SyncRefreshCount,
            clock.ns100(s.SyncQPCTime)
        )?;
        id += 1;
    }
    rows.flush()?;
    CloseHandle(ready)?;
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "motion_end presents={} wall_s={elapsed:.4} process_cpu_pct_core={:.2}",
        id - 1,
        100. * (telemetry::cpu()? - cpu) / elapsed
    );
    Ok(())
}
