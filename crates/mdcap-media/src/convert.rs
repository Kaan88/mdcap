//! GPU conversion of captured frames: BGRA to BT.709 limited-range NV12, and FP16 scRGB to SDR
//! then NV12 (step R7).
//!
//! One [`Converter`] serves one output size. [`Converter::convert`] draws two full-screen passes
//! on the capture device: luma into the Y plane and chroma (the mean of each 2x2 block of the
//! SDR picture) into the UV plane of a pooled NV12 texture. FP16 scRGB is tone mapped first as in
//! the S6 spike: divided by the display's SDR white, pixels still above 1 are scaled down by
//! their largest channel (the hue stays), then sRGB-encoded; so an SDR window on an HDR display
//! keeps exactly the numbers the application drew.
//!
//! The output textures come from a fixed pool (render target and shader resource bound, so the
//! Media Foundation encoder can take them). An [`Nv12Frame`] returns its texture to the pool when
//! dropped; when all are out [`ConvertError::PoolExhausted`] is returned (the recorder counts it as
//! a dropped frame).

use crate::source::Frame;
use std::{
    fmt,
    sync::{Arc, Mutex},
};
use windows::{
    Win32::Graphics::{
        Direct3D::{
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile},
            ID3DBlob, ID3DInclude,
        },
        Direct3D11::{
            D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
            D3D11_BUFFER_DESC, D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0,
            D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_TEX2D_RTV, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11Buffer, ID3D11ClassLinkage, ID3D11Device,
            ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
            ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
        },
        Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM,
            DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
        },
    },
    core::{PCSTR, s},
};

const SHADER: &str = include_str!("convert.hlsl");

/// Pictures in the pool by default: the encoder's queue plus the one being drawn.
pub const DEFAULT_POOL: usize = 6;

/// A conversion failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConvertError {
    /// The frame is not the size or format this converter was made for.
    Mismatch(String),
    /// Every output texture is still held downstream.
    PoolExhausted,
    /// A Direct3D call failed at the named stage.
    Gpu {
        /// The call.
        stage: &'static str,
        /// The error text.
        detail: String,
    },
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConvertError::Mismatch(m) => write!(f, "frame does not fit the converter: {m}"),
            ConvertError::PoolExhausted => write!(f, "no free NV12 texture in the pool"),
            ConvertError::Gpu { stage, detail } => write!(f, "{stage}: {detail}"),
        }
    }
}

impl std::error::Error for ConvertError {}

fn gpu(stage: &'static str) -> impl FnOnce(windows::core::Error) -> ConvertError {
    move |e| ConvertError::Gpu {
        stage,
        detail: e.to_string(),
    }
}

#[derive(Clone)]
struct Slot {
    texture: ID3D11Texture2D,
    luma: ID3D11RenderTargetView,
    chroma: ID3D11RenderTargetView,
}

type Free = Arc<Mutex<Vec<Slot>>>;

/// One converted picture. Dropping it returns the texture to the pool.
pub struct Nv12Frame {
    slot: Option<Slot>,
    pool: Free,
    /// Texture width in pixels (even).
    pub width: u32,
    /// Texture height in pixels (even).
    pub height: u32,
    /// Visible width, copied from the source frame (SPS cropping).
    pub visible_width: u32,
    /// Visible height, copied from the source frame.
    pub visible_height: u32,
    /// The source frame's QPC timestamp.
    pub qpc: i64,
}

impl Nv12Frame {
    /// The NV12 texture (render target and shader resource bound).
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.slot.as_ref().expect("slot present until drop").texture
    }
}

impl Drop for Nv12Frame {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take()
            && let Ok(mut free) = self.pool.lock()
        {
            free.push(slot);
        }
    }
}

/// Converts captured frames of one size to NV12.
pub struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    width: u32,
    height: u32,
    vertex: ID3D11VertexShader,
    luma: ID3D11PixelShader,
    chroma: ID3D11PixelShader,
    params: ID3D11Buffer,
    free: Free,
    pool_size: usize,
}

fn compile(entry: PCSTR, profile: PCSTR) -> Result<ID3DBlob, ConvertError> {
    let mut code = None;
    let mut errors = None;
    // SAFETY: The source slice outlives the call; the blobs are owned by the out parameters.
    let result = unsafe {
        D3DCompile(
            SHADER.as_ptr().cast(),
            SHADER.len(),
            PCSTR::null(),
            None,
            None::<&ID3DInclude>,
            entry,
            profile,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = result {
        let text = errors
            .map(|b: ID3DBlob| {
                // SAFETY: The blob buffer is valid for its reported size.
                let bytes = unsafe {
                    std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                };
                String::from_utf8_lossy(bytes).into_owned()
            })
            .unwrap_or_default();
        return Err(ConvertError::Gpu {
            stage: "D3DCompile",
            detail: format!("{e} {text}"),
        });
    }
    code.ok_or(ConvertError::Gpu {
        stage: "D3DCompile",
        detail: "no code".into(),
    })
}

fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: The blob buffer is valid for its reported size while the blob lives.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    }
}

impl Converter {
    /// Makes a converter for pictures of `width` x `height` (both even) on `device`, with
    /// `pool` output textures and the display's SDR white level in nits (80 when unknown; only
    /// FP16 input uses it).
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        pool: usize,
        sdr_white_nits: f32,
    ) -> Result<Self, ConvertError> {
        if width == 0
            || height == 0
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || pool == 0
        {
            return Err(ConvertError::Mismatch(format!(
                "{width}x{height} with {pool} textures"
            )));
        }
        let vs = compile(s!("vertex"), s!("vs_5_0"))?;
        let ps_luma = compile(s!("luma_pass"), s!("ps_5_0"))?;
        let ps_chroma = compile(s!("chroma_pass"), s!("ps_5_0"))?;
        // SAFETY: Plain resource creation on a live device.
        unsafe {
            let (mut vertex, mut luma, mut chroma, mut params) = (None, None, None, None);
            device
                .CreateVertexShader(bytes(&vs), None::<&ID3D11ClassLinkage>, Some(&mut vertex))
                .map_err(gpu("CreateVertexShader"))?;
            device
                .CreatePixelShader(
                    bytes(&ps_luma),
                    None::<&ID3D11ClassLinkage>,
                    Some(&mut luma),
                )
                .map_err(gpu("CreatePixelShader"))?;
            device
                .CreatePixelShader(
                    bytes(&ps_chroma),
                    None::<&ID3D11ClassLinkage>,
                    Some(&mut chroma),
                )
                .map_err(gpu("CreatePixelShader"))?;
            device
                .CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: 16,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut params),
                )
                .map_err(gpu("CreateBuffer"))?;
            let missing = || ConvertError::Gpu {
                stage: "create",
                detail: "no object returned".into(),
            };
            let mut free = Vec::with_capacity(pool);
            for _ in 0..pool {
                free.push(make_slot(device, width, height)?);
            }
            let this = Self {
                device: device.clone(),
                context: context.clone(),
                width,
                height,
                vertex: vertex.ok_or_else(missing)?,
                luma: luma.ok_or_else(missing)?,
                chroma: chroma.ok_or_else(missing)?,
                params: params.ok_or_else(missing)?,
                free: Arc::new(Mutex::new(free)),
                pool_size: pool,
            };
            this.set_sdr_white(sdr_white_nits, false);
            Ok(this)
        }
    }

    /// Output textures in the pool, in use or not.
    pub fn pool_size(&self) -> usize {
        self.pool_size
    }

    /// Output textures free right now.
    pub fn free_count(&self) -> usize {
        self.free.lock().map_or(0, |f| f.len())
    }

    /// The device the output textures live on.
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    fn set_sdr_white(&self, nits: f32, hdr: bool) {
        let white = (if nits > 0. { nits } else { 80. }) / 80.;
        let data = [
            1. / white,
            if hdr { 1. } else { 0. },
            self.width as f32,
            self.height as f32,
        ];
        // SAFETY: `data` is 16 bytes, the buffer's size.
        unsafe {
            self.context
                .UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
        }
    }

    /// Converts `frame` to NV12. Queues GPU work on the context and returns without waiting;
    /// the encoder's reads are ordered after it on the same device. `sdr_white_nits` is the
    /// display's SDR white level for this frame (used for FP16 input only).
    pub fn convert(
        &self,
        frame: &Frame<'_>,
        sdr_white_nits: f32,
    ) -> Result<Nv12Frame, ConvertError> {
        let mut out = self.convert_texture(
            &frame.texture,
            frame.format,
            (frame.width, frame.height),
            sdr_white_nits,
        )?;
        out.visible_width = frame.visible_width;
        out.visible_height = frame.visible_height;
        out.qpc = frame.qpc;
        Ok(out)
    }

    /// [`Converter::convert`] for a bare texture of the given format and size.
    pub fn convert_texture(
        &self,
        texture: &ID3D11Texture2D,
        format: DXGI_FORMAT,
        size: (u32, u32),
        sdr_white_nits: f32,
    ) -> Result<Nv12Frame, ConvertError> {
        let hdr = match format {
            DXGI_FORMAT_B8G8R8A8_UNORM => false,
            DXGI_FORMAT_R16G16B16A16_FLOAT => true,
            other => {
                return Err(ConvertError::Mismatch(format!("pixel format {}", other.0)));
            }
        };
        if size != (self.width, self.height) {
            return Err(ConvertError::Mismatch(format!(
                "frame {}x{}, converter {}x{}",
                size.0, size.1, self.width, self.height
            )));
        }
        let slot = self
            .free
            .lock()
            .map_err(|_| ConvertError::PoolExhausted)?
            .pop()
            .ok_or(ConvertError::PoolExhausted)?;
        let out = Nv12Frame {
            slot: Some(slot.clone()),
            pool: self.free.clone(),
            width: self.width,
            height: self.height,
            visible_width: self.width,
            visible_height: self.height,
            qpc: 0,
        };
        let mut view: Option<ID3D11ShaderResourceView> = None;
        // SAFETY: The frame texture and the converter's objects belong to the same device.
        unsafe {
            self.device
                .CreateShaderResourceView(texture, None, Some(&mut view))
                .map_err(gpu("CreateShaderResourceView"))?;
            self.set_sdr_white(sdr_white_nits, hdr);
            let ctx = &self.context;
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vertex, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            ctx.PSSetShaderResources(0, Some(&[view]));
            for (shader, target, w, h) in [
                (&self.luma, &slot.luma, self.width, self.height),
                (&self.chroma, &slot.chroma, self.width / 2, self.height / 2),
            ] {
                ctx.PSSetShader(shader, None);
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    Width: w as f32,
                    Height: h as f32,
                    MaxDepth: 1.,
                    ..Default::default()
                }]));
                ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
                ctx.Draw(3, 0);
            }
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(out)
    }
}

fn make_slot(device: &ID3D11Device, width: u32, height: u32) -> Result<Slot, ConvertError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let view = |texture: &ID3D11Texture2D, format: DXGI_FORMAT, stage: &'static str| {
        let desc = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: format,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 },
            },
        };
        let mut view = None;
        // SAFETY: The texture belongs to `device`.
        unsafe { device.CreateRenderTargetView(texture, Some(&desc), Some(&mut view)) }
            .map_err(gpu(stage))?;
        view.ok_or(ConvertError::Gpu {
            stage,
            detail: "no view returned".into(),
        })
    };
    let mut texture = None;
    // SAFETY: Plain texture creation.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(gpu("CreateTexture2D(NV12 render target)"))?;
    let texture: ID3D11Texture2D = texture.ok_or(ConvertError::Gpu {
        stage: "CreateTexture2D",
        detail: "no texture returned".into(),
    })?;
    let luma = view(&texture, DXGI_FORMAT_R8_UNORM, "CreateRenderTargetView(Y)")?;
    let chroma = view(
        &texture,
        DXGI_FORMAT_R8G8_UNORM,
        "CreateRenderTargetView(UV)",
    )?;
    Ok(Slot {
        texture,
        luma,
        chroma,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_SDK_VERSION, D3D11_USAGE_STAGING, D3D11CreateDevice,
            },
        },
    };

    fn device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut dev, mut ctx) = (None, None);
        // SAFETY: Plain device creation.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .ok()?;
        }
        dev.zip(ctx)
    }

    struct Src(ID3D11Texture2D, DXGI_FORMAT, (u32, u32));

    fn source_frame(
        dev: &ID3D11Device,
        format: DXGI_FORMAT,
        w: u32,
        h: u32,
        data: Option<&[u8]>,
    ) -> Src {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let texel = if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            8
        } else {
            4
        };
        let init = data.map(
            |d| windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
                pSysMem: d.as_ptr().cast(),
                SysMemPitch: w * texel,
                SysMemSlicePitch: 0,
            },
        );
        let mut t = None;
        // SAFETY: `init` points at `w*h*texel` bytes that outlive the call.
        unsafe {
            dev.CreateTexture2D(&desc, init.as_ref().map(|i| i as *const _), Some(&mut t))
                .unwrap();
        }
        Src(t.unwrap(), format, (w, h))
    }

    /// Reads the NV12 texture back: (Y plane rows, UV plane rows) tightly packed.
    fn read_back(
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        tex: &ID3D11Texture2D,
        w: u32,
        h: u32,
    ) -> (Vec<u8>, Vec<u8>) {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut stage = None;
        // SAFETY: Staging copy and map of a texture on the same device.
        unsafe {
            dev.CreateTexture2D(&desc, None, Some(&mut stage)).unwrap();
            let stage = stage.unwrap();
            ctx.CopyResource(&stage, tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&stage, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let base = m.pData.cast::<u8>();
            let pitch = m.RowPitch as usize;
            let (w, h) = (w as usize, h as usize);
            let mut y = Vec::new();
            for r in 0..h {
                y.extend_from_slice(std::slice::from_raw_parts(base.add(r * pitch), w));
            }
            let mut uv = Vec::new();
            for r in 0..h / 2 {
                uv.extend_from_slice(std::slice::from_raw_parts(base.add((h + r) * pitch), w));
            }
            ctx.Unmap(&stage, 0);
            (y, uv)
        }
    }

    /// CPU reference: sRGB-encoded 0..1 RGB to limited-range BT.709 (Y, Cb, Cr).
    fn reference(r: f32, g: f32, b: f32) -> [f32; 3] {
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        [
            16. + 219. * y,
            128. + 224. * (b - y) / 1.8556,
            128. + 224. * (r - y) / 1.5748,
        ]
    }

    fn half(v: f32) -> [u8; 2] {
        // Minimal f32 to f16 for the normal range used by the tests.
        if v == 0. {
            return [0, 0];
        }
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        let mant = ((bits >> 13) & 0x3ff) as u16;
        let h = sign | ((exp as u16) << 10) | mant;
        h.to_le_bytes()
    }

    fn srgb_encode(v: f32) -> f32 {
        let v = v.clamp(0., 1.);
        if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    }

    const COLOURS: [[f32; 3]; 7] = [
        [0., 0., 0.],
        [1., 1., 1.],
        [0.5, 0.5, 0.5],
        [1., 0., 0.],
        [0., 1., 0.],
        [0., 0., 1.],
        [0.9, 0.4, 0.1],
    ];

    fn near(got: u8, want: f32, tol: f32, what: &str) {
        assert!(
            (f32::from(got) - want).abs() <= tol,
            "{what}: got {got}, want {want:.1}"
        );
    }

    #[test]
    fn sdr_colours_match_reference() {
        let Some((dev, ctx)) = device() else {
            eprintln!("no GPU, skipped");
            return;
        };
        let (w, h) = (64u32, 64u32);
        let conv = Converter::new(&dev, &ctx, w, h, 2, 80.).expect("converter");
        for c in COLOURS {
            let px = [
                (c[2] * 255. + 0.5) as u8,
                (c[1] * 255. + 0.5) as u8,
                (c[0] * 255. + 0.5) as u8,
                255,
            ];
            let data: Vec<u8> = px
                .iter()
                .copied()
                .cycle()
                .take((w * h * 4) as usize)
                .collect();
            let frame = source_frame(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, w, h, Some(&data));
            let out = conv
                .convert_texture(&frame.0, frame.1, frame.2, 80.)
                .expect("convert");
            let (y, uv) = read_back(&dev, &ctx, out.texture(), w, h);
            let want = reference(
                f32::from(px[2]) / 255.,
                f32::from(px[1]) / 255.,
                f32::from(px[0]) / 255.,
            );
            let i = (w * 10 + 10) as usize;
            near(y[i], want[0], 1.5, &format!("Y {c:?}"));
            near(
                uv[2 * 5 + 5 * w as usize],
                want[1],
                1.5,
                &format!("Cb {c:?}"),
            );
            near(
                uv[2 * 5 + 5 * w as usize + 1],
                want[2],
                1.5,
                &format!("Cr {c:?}"),
            );
        }
    }

    #[test]
    fn hdr_colours_tone_map_at_two_white_levels() {
        let Some((dev, ctx)) = device() else {
            eprintln!("no GPU, skipped");
            return;
        };
        let (w, h) = (64u32, 64u32);
        let conv = Converter::new(&dev, &ctx, w, h, 2, 80.).expect("converter");
        for white_nits in [80f32, 240.] {
            let white = white_nits / 80.;
            // Linear scRGB: SDR colours at the white level, plus one highlight above it.
            let mut cases: Vec<[f32; 3]> = COLOURS.iter().map(|c| c.map(|v| v * white)).collect();
            cases.push([white * 2., white * 0.5, 0.]);
            for lin in cases {
                let mut data = Vec::new();
                for _ in 0..w * h {
                    for v in [lin[0], lin[1], lin[2], 1.] {
                        data.extend_from_slice(&half(v));
                    }
                }
                let frame = source_frame(&dev, DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, Some(&data));
                let out = conv
                    .convert_texture(&frame.0, frame.1, frame.2, white_nits)
                    .expect("convert");
                let (y, uv) = read_back(&dev, &ctx, out.texture(), w, h);
                let mut n = lin.map(|v| v / white);
                let peak = n.iter().copied().fold(0., f32::max);
                if peak > 1.000977 {
                    n = n.map(|v| v / peak);
                }
                let e = n.map(srgb_encode);
                let want = reference(e[0], e[1], e[2]);
                let tag = format!("{lin:?} white {white_nits}");
                near(y[(w * 10 + 10) as usize], want[0], 2., &format!("Y {tag}"));
                near(
                    uv[2 * 5 + 5 * w as usize],
                    want[1],
                    2.,
                    &format!("Cb {tag}"),
                );
                near(
                    uv[2 * 5 + 5 * w as usize + 1],
                    want[2],
                    2.,
                    &format!("Cr {tag}"),
                );
            }
        }
    }

    #[test]
    fn pool_recycles_and_exhausts() {
        let Some((dev, ctx)) = device() else {
            return;
        };
        let conv = Converter::new(&dev, &ctx, 16, 16, 2, 80.).expect("converter");
        let frame = source_frame(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 16, 16, None);
        let a = conv
            .convert_texture(&frame.0, frame.1, frame.2, 80.)
            .unwrap();
        let b = conv
            .convert_texture(&frame.0, frame.1, frame.2, 80.)
            .unwrap();
        assert_eq!(
            conv.convert_texture(&frame.0, frame.1, frame.2, 80.).err(),
            Some(ConvertError::PoolExhausted)
        );
        drop(a);
        assert_eq!(conv.free_count(), 1);
        let _c = conv
            .convert_texture(&frame.0, frame.1, frame.2, 80.)
            .unwrap();
        drop(b);
        let wrong = source_frame(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 32, 16, None);
        assert!(
            conv.convert_texture(&wrong.0, wrong.1, wrong.2, 80.)
                .is_err()
        );
    }

    #[test]
    fn time_per_frame_at_3440x1440() {
        let Some((dev, ctx)) = device() else {
            return;
        };
        let (w, h) = (3440u32, 1440u32);
        let conv = Converter::new(&dev, &ctx, w, h, 2, 240.).expect("converter");
        for (format, name) in [
            (DXGI_FORMAT_B8G8R8A8_UNORM, "bgra8"),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, "fp16"),
        ] {
            let frame = source_frame(&dev, format, w, h, None);
            let run = |n: u32| {
                for _ in 0..n {
                    drop(
                        conv.convert_texture(&frame.0, frame.1, frame.2, 240.)
                            .unwrap(),
                    );
                }
                // Reading one frame back waits for the queued work.
                let last = conv
                    .convert_texture(&frame.0, frame.1, frame.2, 240.)
                    .unwrap();
                let _ = read_back(&dev, &ctx, last.texture(), w, h);
            };
            run(5);
            let n = 100;
            let start = Instant::now();
            run(n);
            let ms = start.elapsed().as_secs_f64() * 1000. / f64::from(n + 1);
            println!("convert {name} {w}x{h}: {ms:.3} ms per frame (includes one readback share)");
            assert!(ms < 12., "{name} too slow: {ms} ms");
        }
    }
}
