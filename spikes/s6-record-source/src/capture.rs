use crate::{
    fail,
    gpu::Gpu,
    motion, stage,
    telemetry::{self, Clock},
};
use std::{
    collections::VecDeque,
    io::{BufWriter, Write},
    path::Path,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};
use windows::{
    core::*,
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::WinRT::{Direct3D11::*, Graphics::Capture::*},
        UI::WindowsAndMessaging::*,
    },
};

pub struct Wgc {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    rx: Receiver<()>,
}

impl Drop for Wgc {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

pub enum Source {
    Wgc(Wgc),
    Dup(IDXGIOutputDuplication),
}

enum Lease<'a> {
    Wgc(Direct3D11CaptureFrame),
    Dup(&'a IDXGIOutputDuplication),
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        match self {
            Self::Wgc(frame) => {
                let _ = frame.Close();
            }
            Self::Dup(dup) => {
                let _ = unsafe { dup.ReleaseFrame() };
            }
        }
    }
}

pub struct Frame<'a> {
    pub texture: ID3D11Texture2D,
    pub stamp: i64,
    accumulated: u32,
    mouse_stamp: i64,
    _lease: Lease<'a>,
}

impl Source {
    pub unsafe fn new(
        g: &Gpu,
        out: &IDXGIOutput6,
        backend: &str,
        window: Option<HWND>,
    ) -> Result<Self> {
        match backend {
            "wgc" => {
                let factory = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
                let item: GraphicsCaptureItem = match window {
                    Some(wnd) => stage(factory.CreateForWindow(wnd), "WGC CreateForWindow")?,
                    None => stage(
                        factory.CreateForMonitor(g.display.Monitor),
                        "WGC CreateForMonitor",
                    )?,
                };
                let dx: IDXGIDevice = g.device.cast()?;
                let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)?.cast()?;
                let size = item.Size()?;
                println!(
                    "wgc_item={}x{} pixel_format=FP16 pool=2",
                    size.Width, size.Height
                );
                let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &device,
                    DirectXPixelFormat::R16G16B16A16Float,
                    2,
                    size,
                )?;
                let session = pool.CreateCaptureSession(&item)?;
                println!(
                    "wgc_cursor_off={:?} borderless_request={:?} zero_interval={:?}",
                    session.SetIsCursorCaptureEnabled(false),
                    session.SetIsBorderRequired(false),
                    session.SetMinUpdateInterval(TimeSpan { Duration: 0 })
                );
                let (tx, rx) = mpsc::sync_channel(1);
                let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                    let _ = tx.try_send(());
                    Ok(())
                }))?;
                let wgc = Wgc {
                    pool,
                    session,
                    token,
                    rx,
                };
                stage(wgc.session.StartCapture(), "WGC StartCapture")?;
                Ok(Self::Wgc(wgc))
            }
            "dup" => {
                let dup = stage(
                    out.DuplicateOutput1(&g.device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT]),
                    "DXGI DuplicateOutput1(FP16)",
                )?;
                println!("dup_desc={:?}", dup.GetDesc());
                Ok(Self::Dup(dup))
            }
            _ => Err(fail("expected wgc or dup")),
        }
    }

    pub unsafe fn next(&self, clock: &Clock, millis: u32) -> Result<Option<Frame<'_>>> {
        match self {
            Self::Wgc(w) => {
                let next = || match w.pool.TryGetNextFrame() {
                    Ok(frame) => Ok(Some(frame)),
                    Err(e) if e.code() == HRESULT(0) => Ok(None),
                    Err(e) => Err(e),
                };
                let frame = match next()? {
                    Some(f) => Some(f),
                    None => {
                        let _ = w.rx.recv_timeout(Duration::from_millis(u64::from(millis)));
                        next()?
                    }
                };
                frame
                    .map(|f| {
                        let lease = Lease::Wgc(f.clone());
                        let stamp = f.SystemRelativeTime()?.Duration;
                        let access: IDirect3DDxgiInterfaceAccess = f.Surface()?.cast()?;
                        Ok(Frame {
                            texture: access.GetInterface()?,
                            stamp,
                            accumulated: 0,
                            mouse_stamp: 0,
                            _lease: lease,
                        })
                    })
                    .transpose()
            }
            Self::Dup(d) => {
                let mut info = Default::default();
                let mut resource = None;
                match d.AcquireNextFrame(millis, &mut info, &mut resource) {
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                    Err(e) => return Err(e),
                    Ok(()) => {}
                }
                let lease = Lease::Dup(d);
                Ok(Some(Frame {
                    texture: resource
                        .ok_or_else(|| fail("duplication returned no texture"))?
                        .cast()?,
                    stamp: clock.ns100(info.LastPresentTime),
                    accumulated: info.AccumulatedFrames,
                    mouse_stamp: clock.ns100(info.LastMouseUpdateTime),
                    _lease: lease,
                }))
            }
        }
    }
}

pub unsafe fn texture(
    g: &Gpu,
    width: u32,
    height: u32,
    staging: bool,
    bind: u32,
) -> Result<ID3D11Texture2D> {
    let mut texture = None;
    g.device.CreateTexture2D(
        &D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            BindFlags: bind,
            ..Default::default()
        },
        None,
        Some(&mut texture),
    )?;
    Ok(texture.unwrap())
}

fn src_box(x: u32, y: u32, w: u32, h: u32) -> D3D11_BOX {
    D3D11_BOX {
        left: x,
        top: y,
        front: 0,
        right: x + w,
        bottom: y + h,
        back: 1,
    }
}

#[derive(Clone, Copy)]
struct Row {
    stamp: i64,
    acquired: i64,
    accumulated: u32,
    mouse: i64,
}

struct Markers {
    free: Vec<ID3D11Texture2D>,
    busy: VecDeque<(ID3D11Texture2D, Row)>,
    rows: Vec<(Row, Option<u32>)>,
    missed: u32,
    high_water: usize,
}

impl Markers {
    unsafe fn reap(&mut self, g: &Gpu) -> Result<()> {
        while let Some((marker, row)) = self.busy.front() {
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            match g.ctx.Map(
                marker,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut map),
            ) {
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => break,
                Err(e) => return Err(e),
                Ok(()) => {}
            }
            let pixels = std::slice::from_raw_parts(
                map.pData.cast::<u16>(),
                motion::MARK_WIDTH as usize * 4,
            );
            let mut word = 0;
            for i in 0..32 {
                // The two sampled levels are zero and the desktop SDR white, at least 1.0 scRGB.
                word |= u32::from((0x3800..0x7c00).contains(&pixels[(2 * i + 1) * 4])) << i;
            }
            g.ctx.Unmap(marker, 0);
            self.rows.push((
                *row,
                (word & 0xffff_0000 == motion::TAG).then_some(word & 0xffff),
            ));
            self.free.push(self.busy.pop_front().unwrap().0);
        }
        Ok(())
    }
}

pub unsafe fn run(
    g: &Gpu,
    out: &IDXGIOutput6,
    backend: &str,
    target: &str,
    duration: Duration,
    trace: &Path,
) -> Result<()> {
    if !matches!(target, "display" | "region" | "window") {
        return Err(fail("expected display, region or window"));
    }
    let hwnd = stage(
        FindWindowW(None, motion::TITLE),
        "find the S6 motion window",
    )?;
    let item_window = (backend == "wgc" && target == "window").then_some(hwnd);
    let crop = target == "region" || target == "window" && backend == "dup";
    let cropped = crop
        .then(|| texture(g, motion::WIDTH, motion::HEIGHT, false, 0))
        .transpose()?;
    let source = Source::new(g, out, backend, item_window)?;
    let clock = Clock::new()?;
    let mut markers = Markers {
        free: (0..8)
            .map(|_| texture(g, motion::MARK_WIDTH, 1, true, 0))
            .collect::<Result<_>>()?,
        busy: VecDeque::new(),
        rows: Vec::new(),
        missed: 0,
        high_water: 0,
    };
    let warm = Instant::now();
    while warm.elapsed() < Duration::from_secs(2) {
        drop(source.next(&clock, 20)?);
    }
    let cpu = telemetry::cpu()?;
    let begin = clock.now()?;
    let start = Instant::now();
    println!(
        "capture_begin_hns={begin} pid={} backend={backend} target={target} extent={}",
        std::process::id(),
        if target == "display" {
            "native"
        } else {
            "1280x720"
        }
    );
    let mut format = None;
    while start.elapsed() < duration {
        let next = source.next(&clock, 12)?;
        let acquired = clock.now()?;
        markers.reap(g)?;
        let Some(frame) = next else { continue };
        let row = Row {
            stamp: frame.stamp,
            acquired,
            accumulated: frame.accumulated,
            mouse: frame.mouse_stamp,
        };
        if frame.stamp == 0 {
            markers.rows.push((row, None));
            continue;
        }
        if format.is_none() {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            frame.texture.GetDesc(&mut desc);
            println!(
                "acquired_texture={}x{} format={:?}",
                desc.Width, desc.Height, desc.Format
            );
            if desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
                return Err(fail("source returned a format other than FP16"));
            }
            format = Some(desc);
        }
        let Some(marker) = markers.free.pop() else {
            markers.rows.push((row, None));
            markers.missed += 1;
            continue;
        };
        let (mut x, mut y) = (0, 0);
        if item_window.is_none() {
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect)?;
            x = (rect.left - g.display.DesktopCoordinates.left).max(0) as u32;
            y = (rect.top - g.display.DesktopCoordinates.top).max(0) as u32;
        }
        let tex = if let Some(cropped) = &cropped {
            if x + motion::WIDTH > format.unwrap().Width
                || y + motion::HEIGHT > format.unwrap().Height
            {
                markers.free.push(marker);
                markers.rows.push((row, None));
                continue;
            }
            g.ctx.CopySubresourceRegion(
                cropped,
                0,
                0,
                0,
                0,
                &frame.texture,
                0,
                Some(&src_box(x, y, motion::WIDTH, motion::HEIGHT)),
            );
            x = 0;
            y = 0;
            cropped
        } else {
            &frame.texture
        };
        g.ctx.CopySubresourceRegion(
            &marker,
            0,
            0,
            0,
            0,
            tex,
            0,
            Some(&src_box(
                x + motion::MARK_X,
                y + motion::MARK_Y,
                motion::MARK_WIDTH,
                1,
            )),
        );
        g.ctx.Flush();
        markers.busy.push_back((marker, row));
        markers.high_water = markers.high_water.max(markers.busy.len());
    }
    let wall = start.elapsed().as_secs_f64();
    let end = clock.now()?;
    let process_cpu = 100. * (telemetry::cpu()? - cpu) / wall;
    drop(source);
    let drain = Instant::now();
    while !markers.busy.is_empty() && drain.elapsed() < Duration::from_secs(1) {
        markers.reap(g)?;
        std::thread::sleep(Duration::from_millis(1));
    }
    markers
        .rows
        .extend(markers.busy.drain(..).map(|(_, row)| (row, None)));
    markers.rows.sort_by_key(|(row, _)| row.acquired);
    let mut rows = BufWriter::new(std::fs::File::create(trace)?);
    writeln!(rows, "source_hns,acquired_hns,accumulated,mouse_hns,id")?;
    for (row, id) in &markers.rows {
        writeln!(
            rows,
            "{},{},{},{},{}",
            row.stamp,
            row.acquired,
            row.accumulated,
            row.mouse,
            id.map_or_else(String::new, |id| id.to_string())
        )?;
    }
    rows.flush()?;
    let frames: Vec<_> = markers
        .rows
        .iter()
        .map(|(r, _)| *r)
        .filter(|r| r.stamp != 0)
        .collect();
    let accumulated: u32 = frames.iter().map(|r| r.accumulated.saturating_sub(1)).sum();
    let pointer_only = markers
        .rows
        .iter()
        .filter(|(r, _)| r.stamp == 0 && r.mouse != 0)
        .count();
    println!("capture_end_hns={end} wall_s={wall:.4} delivered={} fps={:.3} process_cpu_pct_core={process_cpu:.2} accumulated_updates={accumulated} pointer_only={pointer_only} marker_queue_high_water={} marker_no_slot={}",
        frames.len(), frames.len() as f64 / wall, markers.high_water, markers.missed);
    telemetry::distribution(
        "source_interval",
        frames
            .windows(2)
            .map(|w| (w[1].stamp - w[0].stamp) as f64 / 10_000.)
            .collect(),
    );
    telemetry::distribution(
        "acquire_interval",
        frames
            .windows(2)
            .map(|w| (w[1].acquired - w[0].acquired) as f64 / 10_000.)
            .collect(),
    );
    telemetry::distribution(
        "source_age",
        frames
            .iter()
            .map(|r| (r.acquired - r.stamp) as f64 / 10_000.)
            .collect(),
    );
    Ok(())
}
