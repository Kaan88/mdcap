use std::{ptr, thread};
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE, RECT};
use windows::Win32::Graphics::{Direct3D::*, Direct3D11::*, Dxgi::Common::*, Dxgi::*};
use windows::core::Interface;

use crate::{Clock, Result, Timings, height, width};

pub struct Capture {
    pub factory: IDXGIFactory2,
    pub adapters: Vec<Adapter>,
}

pub struct Adapter {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub outputs: Vec<Output>,
}

pub struct Output {
    pub rect: RECT,
    pub rotation: DXGI_MODE_ROTATION,
    pub hdr: bool,
    pub name: String,
    source: IDXGIOutput,
    duplication: Option<IDXGIOutputDuplication>,
    snapshot: Option<Snapshot>,
}

pub struct Snapshot {
    pub texture: ID3D11Texture2D,
    pub desc: D3D11_TEXTURE2D_DESC,
    pub last_present: i64,
    pub protected: bool,
}

#[derive(Clone, Copy)]
pub enum FrameKind {
    Desktop,
    PointerOnly,
    Unchanged,
}

pub struct FrameLog {
    pub kind: FrameKind,
    pub zero_wait_timeout: bool,
    pub skipped_old: u32,
    pub last_present: i64,
    pub protected: bool,
}

struct Acquired(IDXGIOutputDuplication);

impl Drop for Acquired {
    fn drop(&mut self) {
        unsafe {
            if let Err(error) = self.0.ReleaseFrame() {
                eprintln!("ReleaseFrame: {error}");
            }
        }
    }
}

impl Capture {
    pub unsafe fn open(clock: Clock, timing: &mut Timings) -> Result<Self> {
        let mut capture = Self::devices(
            clock,
            timing,
            D3D_FEATURE_LEVEL_11_0,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        )?;
        capture.duplicate(clock, timing)?;
        Ok(capture)
    }

    pub unsafe fn devices(
        clock: Clock,
        timing: &mut Timings,
        level: D3D_FEATURE_LEVEL,
        flags: D3D11_CREATE_DEVICE_FLAG,
    ) -> Result<Self> {
        let start = clock.now();
        let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
        let mut adapters = Vec::new();
        for adapter_index in 0.. {
            let adapter = match factory.EnumAdapters1(adapter_index) {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error.into()),
            };
            let mut attached = Vec::new();
            for output_index in 0.. {
                let output = match adapter.EnumOutputs(output_index) {
                    Ok(output) => output,
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(error) => return Err(error.into()),
                };
                let desc = output.cast::<IDXGIOutput6>()?.GetDesc1()?;
                if desc.AttachedToDesktop.as_bool() {
                    attached.push((output, desc));
                }
            }
            if attached.is_empty() {
                continue;
            }
            let mut device = None;
            let mut context = None;
            let begin = clock.now();
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                Some(&[level]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            timing.device += clock.since(begin);
            let device = device.unwrap();
            let mut outputs = Vec::with_capacity(attached.len());
            for (output, desc) in attached {
                let hdr = matches!(
                    desc.ColorSpace,
                    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                        | DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
                );
                let name = String::from_utf16_lossy(&desc.DeviceName)
                    .trim_end_matches('\0')
                    .to_owned();
                outputs.push(Output {
                    rect: desc.DesktopCoordinates,
                    rotation: desc.Rotation,
                    hdr,
                    name,
                    source: output,
                    duplication: None,
                    snapshot: None,
                });
            }
            adapters.push(Adapter {
                device,
                context: context.unwrap(),
                outputs,
            });
        }
        timing.enumeration = clock.since(start) - timing.device - timing.duplication;
        if adapters.is_empty() {
            return Err("DXGI found no attached displays".into());
        }
        Ok(Self { factory, adapters })
    }

    pub unsafe fn duplicate(&mut self, clock: Clock, timing: &mut Timings) -> Result<()> {
        for adapter in &mut self.adapters {
            for output in &mut adapter.outputs {
                if output.duplication.is_some() {
                    continue;
                }
                let begin = clock.now();
                let duplication = if output.hdr {
                    output.source.cast::<IDXGIOutput5>()?.DuplicateOutput1(
                        &adapter.device,
                        0,
                        &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM],
                    )
                } else {
                    output
                        .source
                        .cast::<IDXGIOutput1>()?
                        .DuplicateOutput(&adapter.device)
                };
                timing.duplication += clock.since(begin);
                output.duplication =
                    Some(duplication.map_err(|error| {
                        dxgi_error(&format!("{} duplication", output.name), error)
                    })?);
            }
        }
        Ok(())
    }

    pub unsafe fn discard(&mut self, duplicates: bool) {
        for adapter in &mut self.adapters {
            for output in &mut adapter.outputs {
                output.snapshot = None;
                if duplicates {
                    output.duplication = None;
                }
            }
            adapter.context.ClearState();
            adapter.context.Flush();
        }
    }

    pub unsafe fn probe_acquire(&self) -> Result<()> {
        for output in self.adapters.iter().flat_map(|adapter| &adapter.outputs) {
            let duplication = output.duplication.as_ref().unwrap();
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            duplication.AcquireNextFrame(40, &mut info, &mut resource)?;
            drop(resource);
            duplication.ReleaseFrame()?;
        }
        Ok(())
    }

    pub unsafe fn freeze(
        &mut self,
        clock: Clock,
        timing: &mut Timings,
        reuse_unchanged: bool,
        not_before: i64,
    ) -> Result<Vec<FrameLog>> {
        self.freeze_for(clock, timing, reuse_unchanged, not_before, 40)
    }

    pub unsafe fn freeze_for(
        &mut self,
        clock: Clock,
        timing: &mut Timings,
        reuse_unchanged: bool,
        not_before: i64,
        wait_ms: i64,
    ) -> Result<Vec<FrameLog>> {
        let deadline = clock.now() + clock.ticks(wait_ms);
        let mut frames = Vec::new();
        let mut held = Vec::new();
        let mut queries = Vec::new();
        for adapter in &mut self.adapters {
            let mut copied = false;
            for output in &mut adapter.outputs {
                let begin = clock.now();
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource = None;
                let duplication = output
                    .duplication
                    .as_ref()
                    .expect("open duplication before capture");
                let mut acquired = duplication.AcquireNextFrame(0, &mut info, &mut resource);
                let timed_out =
                    matches!(&acquired, Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT);
                let can_reuse = reuse_unchanged && output.snapshot.is_some();
                let mut skipped_old = 0;
                loop {
                    let pointer_only = acquired.is_ok() && info.LastPresentTime == 0;
                    let predates_hide = acquired.is_ok()
                        && info.LastPresentTime > 0
                        && info.LastPresentTime < not_before;
                    let timeout =
                        matches!(&acquired, Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT);
                    if clock.now() >= deadline
                        || !(predates_hide || (!can_reuse && (timeout || pointer_only)))
                    {
                        break;
                    }
                    if pointer_only || predates_hide {
                        skipped_old += u32::from(predates_hide);
                        resource = None;
                        duplication.ReleaseFrame()?;
                    }
                    acquired = duplication.AcquireNextFrame(
                        clock.remaining_ms(deadline),
                        &mut info,
                        &mut resource,
                    );
                }
                timing.acquire += clock.since(begin);
                if let Err(error) = acquired {
                    if error.code() != DXGI_ERROR_WAIT_TIMEOUT {
                        return Err(dxgi_error(&format!("{} acquire", output.name), error));
                    }
                    if !can_reuse || skipped_old != 0 {
                        return Err(format!("{} produced no current image within the {wait_ms} ms acquire window; skipped {skipped_old} pre-hide frames", output.name).into());
                    }
                    let snapshot = output.snapshot();
                    frames.push(FrameLog {
                        kind: FrameKind::Unchanged,
                        zero_wait_timeout: timed_out,
                        skipped_old,
                        last_present: snapshot.last_present,
                        protected: snapshot.protected,
                    });
                    continue;
                }
                held.push(Acquired(duplication.clone()));
                let kind = if info.LastPresentTime == 0 {
                    FrameKind::PointerOnly
                } else {
                    FrameKind::Desktop
                };
                if matches!(kind, FrameKind::PointerOnly) && can_reuse && skipped_old == 0 {
                    let snapshot = output.snapshot();
                    frames.push(FrameLog {
                        kind,
                        zero_wait_timeout: timed_out,
                        skipped_old,
                        last_present: snapshot.last_present,
                        protected: snapshot.protected,
                    });
                    continue;
                }
                if info.LastPresentTime == 0 || info.LastPresentTime < not_before {
                    return Err(format!(
                        "{} returned no current desktop image after waiting",
                        output.name
                    )
                    .into());
                }

                let begin = clock.now();
                let source: ID3D11Texture2D =
                    resource.ok_or("DXGI supplied no resource")?.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                source.GetDesc(&mut desc);
                if output.hdr && desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
                    return Err(format!(
                        "{} is HDR but DuplicateOutput1 returned format {:?}",
                        output.name, desc.Format
                    )
                    .into());
                }
                let (wide, high) = if matches!(
                    output.rotation,
                    DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270
                ) {
                    (height(output.rect), width(output.rect))
                } else {
                    (width(output.rect), height(output.rect))
                };
                if (desc.Width, desc.Height) != (wide, high) {
                    return Err(format!(
                        "{} dimensions changed; capture again to rebuild duplication",
                        output.name
                    )
                    .into());
                }
                let previous = output.snapshot.take();
                let texture = match previous {
                    Some(old) if old.desc == desc => old.texture,
                    _ => create_texture(
                        &adapter.device,
                        &D3D11_TEXTURE2D_DESC {
                            Usage: D3D11_USAGE_DEFAULT,
                            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                            CPUAccessFlags: 0,
                            MiscFlags: 0,
                            ..desc
                        },
                    )?,
                };
                adapter.context.CopyResource(&texture, &source);
                copied = true;
                output.snapshot = Some(Snapshot {
                    texture,
                    desc,
                    last_present: info.LastPresentTime,
                    protected: info.ProtectedContentMaskedOut.as_bool(),
                });
                frames.push(FrameLog {
                    kind,
                    zero_wait_timeout: timed_out,
                    skipped_old,
                    last_present: info.LastPresentTime,
                    protected: info.ProtectedContentMaskedOut.as_bool(),
                });
                timing.copy += clock.since(begin);
            }
            if copied {
                let begin = clock.now();
                let mut query = None;
                adapter.device.CreateQuery(
                    &D3D11_QUERY_DESC {
                        Query: D3D11_QUERY_EVENT,
                        MiscFlags: 0,
                    },
                    Some(&mut query),
                )?;
                let query = query.unwrap();
                adapter.context.End(&query);
                adapter.context.Flush();
                queries.push((&adapter.context, query));
                timing.copy += clock.since(begin);
            }
        }
        let begin = clock.now();
        let deadline = begin + clock.ticks(250);
        for (context, query) in queries {
            // GetData's Rust Result erases S_FALSE, which means the GPU is still busy.
            loop {
                let status = (context.vtable().GetData)(
                    context.as_raw(),
                    query.as_raw(),
                    ptr::null_mut(),
                    0,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                );
                status.ok()?;
                if status.0 == 0 {
                    break;
                }
                if clock.now() >= deadline {
                    return Err("GPU copy fence timed out".into());
                }
                thread::yield_now();
            }
        }
        timing.pixels = clock.now();
        drop(held);
        timing.copy += clock.since(begin);
        Ok(frames)
    }

    pub unsafe fn release(mut self) {
        for adapter in &mut self.adapters {
            adapter.outputs.clear();
            adapter.context.ClearState();
            adapter.context.Flush();
        }
    }

    pub unsafe fn trim(&mut self) -> Result<()> {
        self.discard(true);
        for adapter in &self.adapters {
            adapter.device.cast::<IDXGIDevice3>()?.Trim();
        }
        Ok(())
    }
}

fn dxgi_error(operation: &str, error: windows::core::Error) -> Box<dyn std::error::Error> {
    let reason = match error.code() {
        E_ACCESSDENIED | DXGI_ERROR_ACCESS_DENIED => {
            "access denied (secure or inaccessible desktop)"
        }
        DXGI_ERROR_ACCESS_LOST => {
            "desktop/session/display changed; duplication will be rebuilt on the next hotkey"
        }
        DXGI_ERROR_SESSION_DISCONNECTED => "interactive session disconnected",
        DXGI_ERROR_UNSUPPORTED => "duplication unsupported in the current display mode",
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => {
            "desktop duplication is currently unavailable (session limit)"
        }
        _ => "DXGI failed",
    };
    format!("{operation}: {reason} ({error})").into()
}

pub unsafe fn create_texture(
    device: &ID3D11Device,
    desc: &D3D11_TEXTURE2D_DESC,
) -> Result<ID3D11Texture2D> {
    let mut texture = None;
    device.CreateTexture2D(desc, None, Some(&mut texture))?;
    Ok(texture.unwrap())
}

impl Output {
    pub fn snapshot(&self) -> &Snapshot {
        self.snapshot.as_ref().expect("display captured before use")
    }

    pub fn source_pixel(&self, x: i32, y: i32) -> (u32, u32) {
        let x = (x - self.rect.left) as u32;
        let y = (y - self.rect.top) as u32;
        let desc = self.snapshot().desc;
        match self.rotation {
            DXGI_MODE_ROTATION_ROTATE90 => (y, desc.Height - 1 - x),
            DXGI_MODE_ROTATION_ROTATE180 => (desc.Width - 1 - x, desc.Height - 1 - y),
            DXGI_MODE_ROTATION_ROTATE270 => (desc.Width - 1 - y, x),
            _ => (x, y),
        }
    }

    pub unsafe fn read_crop(
        &self,
        adapter: &Adapter,
        crop: RECT,
        canvas: RECT,
        rgb: &mut [u8],
    ) -> Result<()> {
        self.read_pixels(adapter, crop, |x, y, pixel| {
            let index = ((y - canvas.top) as usize * width(canvas) as usize
                + (x - canvas.left) as usize)
                * 3;
            if self.hdr {
                let pixel = pixel.cast::<u16>();
                for channel in 0..3 {
                    rgb[index + channel] = srgb(half_to_float(pixel.add(channel).read_unaligned()));
                }
            } else {
                rgb[index..index + 3].copy_from_slice(&[*pixel.add(2), *pixel.add(1), *pixel]);
            }
        })
    }

    pub unsafe fn read_fp16(&self, adapter: &Adapter, crop: RECT) -> Result<Vec<u16>> {
        if !self.hdr {
            return Err("FP16 comparison requires an HDR output".into());
        }
        let mut rgb = Vec::with_capacity(width(crop) as usize * height(crop) as usize * 3);
        self.read_pixels(adapter, crop, |_, _, pixel| {
            let pixel = pixel.cast::<u16>();
            for channel in 0..3 {
                rgb.push(pixel.add(channel).read_unaligned());
            }
        })?;
        Ok(rgb)
    }

    unsafe fn read_pixels(
        &self,
        adapter: &Adapter,
        crop: RECT,
        mut read: impl FnMut(i32, i32, *const u8),
    ) -> Result<()> {
        let snapshot = self.snapshot();
        let (x1, y1) = self.source_pixel(crop.left, crop.top);
        let (x2, y2) = self.source_pixel(crop.right - 1, crop.bottom - 1);
        let rect = D3D11_BOX {
            left: x1.min(x2),
            top: y1.min(y2),
            front: 0,
            right: x1.max(x2) + 1,
            bottom: y1.max(y2) + 1,
            back: 1,
        };
        let staging = create_texture(
            &adapter.device,
            &D3D11_TEXTURE2D_DESC {
                Width: rect.right - rect.left,
                Height: rect.bottom - rect.top,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..snapshot.desc
            },
        )?;
        adapter.context.CopySubresourceRegion(
            &staging,
            0,
            0,
            0,
            0,
            &snapshot.texture,
            0,
            Some(&rect),
        );
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        adapter
            .context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let stride = mapped.RowPitch as usize;
        let data = mapped.pData.cast::<u8>();
        let bytes_per_pixel = if self.hdr { 8 } else { 4 };
        for y in crop.top..crop.bottom {
            for x in crop.left..crop.right {
                let (sx, sy) = self.source_pixel(x, y);
                let row = data.add((sy - rect.top) as usize * stride);
                read(x, y, row.add((sx - rect.left) as usize * bytes_per_pixel));
            }
        }
        adapter.context.Unmap(&staging, 0);
        Ok(())
    }
}

pub fn srgb(linear: f32) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    let encoded = if linear <= 0.0031308 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

pub fn half_to_float(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exponent = u32::from((bits >> 10) & 31);
    let fraction = u32::from(bits & 1023);
    if exponent == 0 {
        let magnitude = fraction as f32 / 16777216.0;
        return if sign == 0 { magnitude } else { -magnitude };
    }
    let exponent = if exponent == 31 { 255 } else { exponent + 112 };
    f32::from_bits(sign | (exponent << 23) | (fraction << 13))
}
