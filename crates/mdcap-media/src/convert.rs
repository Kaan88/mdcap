//! GPU conversion to limited-range BT.709 NV12 or BT.2020/PQ P010.
//!
//! One [`Converter`] serves one source size. [`Converter::convert`] draws two full-screen passes
//! on the capture device: luma into the Y plane and chroma (left-sited, filtered 1:2:1 across and
//! averaged over two rows) into the UV plane of a pooled NV12 or P010 texture. For SDR, scRGB is tone mapped
//! first as in the S6 spike: divided by the display's SDR white, pixels still above 1 are scaled
//! down by their largest channel (the hue stays), then sRGB-encoded; so an SDR window on an HDR
//! display keeps exactly the numbers the application drew. For HDR10, scRGB is converted
//! to linear BT.2020 then encoded using absolute PQ luminance.
//!
//! An odd source size (a whole odd-sized display) is padded to even by repeating the edge pixel;
//! [`Yuv420Frame::visible_width`] and `visible_height` keep the true size for container-level
//! handling in R14b. H.264 4:2:0 SPS cropping uses two-pixel units, so a one-pixel pad stays coded.
//! The H.264 stream must signal BT.709 primaries and matrix, limited range, and chroma location 0.
//!
//! The work is flushed before `convert` returns, so a source buffer (a WGC pool buffer that goes
//! back to the system when its [`Frame`] drops) is safe to release at once. The draw sequence runs
//! inside the device's multithread lock and sets every pipeline state it depends on, so it can
//! share the device with the capture and encoder threads.
//!
//! The output textures come from a fixed pool (render target and shader resource bound, so the
//! Media Foundation encoder can take them), reused first-in first-out. An [`Yuv420Frame`] returns its
//! texture to the pool when dropped; when all are out [`ConvertError::PoolExhausted`] is returned
//! (the recorder counts it as a dropped frame).

use crate::source::Frame;
use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, OnceLock},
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
            D3D11_BUFFER_DESC, D3D11_FORMAT_SUPPORT_RENDER_TARGET, D3D11_RENDER_TARGET_VIEW_DESC,
            D3D11_RENDER_TARGET_VIEW_DESC_0, D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_TEX2D_RTV,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11Buffer,
            ID3D11ClassLinkage, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
            ID3D11PixelShader, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
            ID3D11VertexShader,
        },
        Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
            DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_SAMPLE_DESC,
        },
    },
    core::{Interface, PCSTR, s},
};

const SHADER: &str = include_str!("convert.hlsl");

/// Pictures in the pool by default: the encoder's queue plus the one being drawn.
pub const DEFAULT_POOL: usize = 8;

/// A display's SDR white level as the scRGB multiple of 80 nits (1.0 is 80 nits), the way the
/// screenshot path takes it: the system's `SDRWhiteLevel` divided by 1000.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdrWhite(f32);

impl SdrWhite {
    /// The largest multiple accepted (4000 nits), far above any real setting.
    pub const MAX: f32 = 50.;

    /// From the system's `DISPLAYCONFIG_SDR_WHITE_LEVEL::SDRWhiteLevel` (1000 is 80 nits).
    pub fn from_level(level: u32) -> Result<Self, ConvertError> {
        Self::from_scrgb(level as f32 / 1000.)
    }

    /// From the scRGB multiple directly. Zero, negative, non-finite or absurd values are errors.
    pub fn from_scrgb(multiple: f32) -> Result<Self, ConvertError> {
        if multiple.is_finite() && multiple > 0. && multiple <= Self::MAX {
            Ok(Self(multiple))
        } else {
            Err(ConvertError::BadWhite(multiple))
        }
    }

    /// The scRGB multiple (1.0 is 80 nits).
    pub fn scrgb(self) -> f32 {
        self.0
    }
}

/// A conversion failure.
#[derive(Clone, Debug, PartialEq)]
pub enum ConvertError {
    /// The frame is not the size or format this converter was made for.
    Mismatch(String),
    /// Every output texture is still held downstream.
    PoolExhausted,
    /// An internal synchronization primitive was poisoned.
    Internal(&'static str),
    /// The SDR white level is not a usable number.
    BadWhite(f32),
    /// The device cannot render to NV12 textures.
    UnsupportedOutput(String),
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
            ConvertError::Internal(m) => write!(f, "internal converter error: {m}"),
            ConvertError::BadWhite(v) => write!(f, "unusable SDR white level {v}"),
            ConvertError::UnsupportedOutput(m) => write!(
                f,
                "this graphics device cannot render the video planes: {m}"
            ),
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

type Free = Arc<Mutex<VecDeque<Slot>>>;

/// One converted picture. Dropping it returns the texture to the pool.
///
/// Hold the picture until it has been submitted to the encoder's GPU input pool.
pub struct Yuv420Frame {
    slot: Option<Slot>,
    pool: Free,
    /// Texture width in pixels (even; the source width rounded up).
    pub width: u32,
    /// Texture height in pixels (even; the source height rounded up).
    pub height: u32,
    /// Visible width, from the source frame, for container-level handling.
    pub visible_width: u32,
    /// Visible height, from the source frame.
    pub visible_height: u32,
    /// The source frame's QPC timestamp.
    pub qpc: i64,
}

impl Yuv420Frame {
    /// The NV12 or P010 texture.
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.slot.as_ref().expect("slot present until drop").texture
    }
}

impl Drop for Yuv420Frame {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take()
            && let Ok(mut free) = self.pool.lock()
        {
            free.push_back(slot);
        }
    }
}

/// Compiled shader bytecode, shared by every converter in the process.
struct Blobs {
    vertex: Vec<u8>,
    luma: Vec<u8>,
    chroma: Vec<u8>,
}

fn blobs() -> Result<&'static Blobs, ConvertError> {
    static BLOBS: OnceLock<Result<Blobs, ConvertError>> = OnceLock::new();
    BLOBS
        .get_or_init(|| {
            Ok(Blobs {
                vertex: compile(s!("vertex"), s!("vs_4_0"))?,
                luma: compile(s!("luma_pass"), s!("ps_4_0"))?,
                chroma: compile(s!("chroma_pass"), s!("ps_4_0"))?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn compile(entry: PCSTR, profile: PCSTR) -> Result<Vec<u8>, ConvertError> {
    let mut code = None;
    let mut errors: Option<ID3DBlob> = None;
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
    let text = |b: &ID3DBlob| {
        // SAFETY: The blob buffer is valid for its reported size while the blob lives.
        unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()) }
            .to_vec()
    };
    match (result, code) {
        (Ok(()), Some(code)) => Ok(text(&code)),
        (result, _) => Err(ConvertError::Gpu {
            stage: "D3DCompile",
            detail: format!(
                "{} {}",
                result.err().map(|e| e.to_string()).unwrap_or_default(),
                errors
                    .map(|b| String::from_utf8_lossy(&text(&b)).into_owned())
                    .unwrap_or_default()
            ),
        }),
    }
}

/// Holds the device's multithread lock for the life of the guard.
struct Locked<'a>(&'a ID3D11Multithread);

impl<'a> Locked<'a> {
    fn new(lock: &'a ID3D11Multithread) -> Self {
        // SAFETY: Enter and Leave are paired by this guard.
        unsafe { lock.Enter() };
        Self(lock)
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: Pairs the Enter in `new`.
        unsafe { self.0.Leave() };
    }
}

/// Converts captured frames of one size to NV12 or P010.
pub struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    lock: ID3D11Multithread,
    /// The source size.
    source: (u32, u32),
    /// The output size: the source size rounded up to even.
    padded: (u32, u32),
    hdr10: bool,
    inverse_gamma: f32,
    vertex: ID3D11VertexShader,
    luma: ID3D11PixelShader,
    chroma: ID3D11PixelShader,
    params: ID3D11Buffer,
    free: Free,
    pool_size: usize,
    /// A shader-readable copy target for sources that cannot be bound as shader resources.
    scratch: Mutex<Option<ID3D11Texture2D>>,
}

impl Converter {
    /// Makes a converter for sources of `width` x `height` pixels (any size) on `device`, with
    /// `pool` output textures ([`DEFAULT_POOL`] is a good number).
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        pool: usize,
    ) -> Result<Self, ConvertError> {
        Self::with_hdr10(device, context, width, height, pool, false)
    }

    /// Allocates limited-range NV12 or P010 render targets.
    pub fn with_hdr10(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        pool: usize,
        hdr10: bool,
    ) -> Result<Self, ConvertError> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 || pool == 0 {
            return Err(ConvertError::Mismatch(format!(
                "{width}x{height} with {pool} textures"
            )));
        }
        // SAFETY: Format support query on a live device.
        let format = if hdr10 {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        };
        let support = unsafe { device.CheckFormatSupport(format) }
            .map_err(|e| ConvertError::UnsupportedOutput(e.to_string()))?;
        if support & D3D11_FORMAT_SUPPORT_RENDER_TARGET.0 as u32 == 0 {
            return Err(ConvertError::UnsupportedOutput(
                if hdr10 {
                    "P010 render targets unavailable"
                } else {
                    "NV12 render targets unavailable"
                }
                .into(),
            ));
        }
        let lock: ID3D11Multithread = device.cast().map_err(gpu("Multithread interface"))?;
        // SAFETY: This enables synchronization for all users of the device's immediate context.
        unsafe {
            if !lock.GetMultithreadProtected().as_bool() {
                let _ = lock.SetMultithreadProtected(true);
            }
        }
        let code = blobs()?;
        let padded = (width.next_multiple_of(2), height.next_multiple_of(2));
        let missing = || ConvertError::Gpu {
            stage: "create",
            detail: "no object returned".into(),
        };
        // SAFETY: Plain resource creation on a live device.
        unsafe {
            let (mut vertex, mut luma, mut chroma, mut params) = (None, None, None, None);
            device
                .CreateVertexShader(&code.vertex, None::<&ID3D11ClassLinkage>, Some(&mut vertex))
                .map_err(gpu("CreateVertexShader"))?;
            device
                .CreatePixelShader(&code.luma, None::<&ID3D11ClassLinkage>, Some(&mut luma))
                .map_err(gpu("CreatePixelShader"))?;
            device
                .CreatePixelShader(&code.chroma, None::<&ID3D11ClassLinkage>, Some(&mut chroma))
                .map_err(gpu("CreatePixelShader"))?;
            device
                .CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: 32,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut params),
                )
                .map_err(gpu("CreateBuffer"))?;
            let mut free = VecDeque::with_capacity(pool);
            for _ in 0..pool {
                free.push_back(make_slot(device, padded.0, padded.1, hdr10)?);
            }
            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                lock,
                source: (width, height),
                padded,
                hdr10,
                inverse_gamma: 0.0,
                vertex: vertex.ok_or_else(missing)?,
                luma: luma.ok_or_else(missing)?,
                chroma: chroma.ok_or_else(missing)?,
                params: params.ok_or_else(missing)?,
                free: Arc::new(Mutex::new(free)),
                pool_size: pool,
                scratch: Mutex::new(None),
            })
        }
    }

    /// Supplies a black input for a startup encode before capture admission opens.
    pub fn startup_texture(&self) -> Result<ID3D11Texture2D, ConvertError> {
        let slot = self
            .free
            .lock()
            .map_err(|_| ConvertError::Internal("output pool mutex poisoned"))?
            .front()
            .cloned()
            .ok_or(ConvertError::PoolExhausted)?;
        let (y, uv) = if self.hdr10 {
            (4096. / 65535., 32768. / 65535.)
        } else {
            (16. / 255., 128. / 255.)
        };
        let _guard = Locked::new(&self.lock);
        // SAFETY: Both plane views belong to this context's device.
        unsafe {
            self.context
                .ClearRenderTargetView(&slot.luma, &[y, 0., 0., 1.]);
            self.context
                .ClearRenderTargetView(&slot.chroma, &[uv, uv, 0., 1.]);
            self.context.Flush();
        }
        Ok(slot.texture)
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

    /// Sets the transfer for FP16 desktop captures converted to SDR. BGRA and HDR10 ignore it.
    pub fn set_capture_gamma(&mut self, gamma: Option<f32>) {
        self.inverse_gamma = gamma
            .filter(|g| g.is_finite() && *g > 0.0)
            .map(f32::recip)
            .filter(|g| g.is_finite())
            .unwrap_or(0.0);
    }

    /// Converts `frame` to NV12. The GPU work is submitted (flushed) before this returns, so the
    /// frame's buffer may be released at once; the encoder's reads are ordered after it on the
    /// same device. `white` is the display's SDR white level for this frame (FP16 input only).
    pub fn convert(&self, frame: &Frame<'_>, white: SdrWhite) -> Result<Yuv420Frame, ConvertError> {
        let mut out = self.convert_texture(
            &frame.texture,
            frame.format,
            (frame.width, frame.height),
            white,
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
        white: SdrWhite,
    ) -> Result<Yuv420Frame, ConvertError> {
        // SAFETY: The texture is live and GetDevice returns its owning device.
        let owner = unsafe { texture.GetDevice() }.map_err(gpu("texture GetDevice"))?;
        if owner != self.device {
            return Err(ConvertError::Mismatch(
                "texture belongs to another device".into(),
            ));
        }
        let input = match (format, self.hdr10) {
            (DXGI_FORMAT_B8G8R8A8_UNORM, false) => 0.,
            (DXGI_FORMAT_R16G16B16A16_FLOAT, false) => 1.,
            (DXGI_FORMAT_R16G16B16A16_FLOAT, true) => 2.,
            // A packed 10-bit HDR source is already PQ-encoded BT.2020 RGB.
            (DXGI_FORMAT_R10G10B10A2_UNORM, true) => 3.,
            other => {
                return Err(ConvertError::Mismatch(format!(
                    "pixel format {} for HDR10={}",
                    other.0.0, other.1
                )));
            }
        };
        if size != self.source {
            return Err(ConvertError::Mismatch(format!(
                "frame {}x{}, converter {}x{}",
                size.0, size.1, self.source.0, self.source.1
            )));
        }
        let slot = self
            .free
            .lock()
            .map_err(|_| ConvertError::Internal("output pool mutex poisoned"))?
            .pop_front()
            .ok_or(ConvertError::PoolExhausted)?;
        let out = Yuv420Frame {
            slot: Some(slot.clone()),
            pool: self.free.clone(),
            width: self.padded.0,
            height: self.padded.1,
            visible_width: self.source.0,
            visible_height: self.source.1,
            qpc: 0,
        };
        let data = [
            1. / white.scrgb(),
            input,
            self.source.0 as f32,
            self.source.1 as f32,
            self.inverse_gamma,
            0.0,
            0.0,
            0.0,
        ];
        let _guard = Locked::new(&self.lock);
        let readable = self.readable(texture)?;
        let mut view: Option<ID3D11ShaderResourceView> = None;
        // SAFETY: The texture and the converter's objects belong to the same device, and the
        // device's lock is held.
        unsafe {
            self.device
                .CreateShaderResourceView(&readable, None, Some(&mut view))
                .map_err(gpu("CreateShaderResourceView"))?;
            let ctx = &self.context;
            ctx.UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vertex, None);
            ctx.GSSetShader(None, None);
            ctx.HSSetShader(None, None);
            ctx.DSSetShader(None, None);
            ctx.SOSetTargets(0, None, None);
            ctx.SetPredication(None, false);
            ctx.RSSetState(None);
            ctx.OMSetBlendState(None, None, 0xffff_ffff);
            ctx.OMSetDepthStencilState(None, 0);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            ctx.PSSetShaderResources(0, Some(&[view]));
            for (shader, target, w, h) in [
                (&self.luma, &slot.luma, self.padded.0, self.padded.1),
                (
                    &self.chroma,
                    &slot.chroma,
                    self.padded.0 / 2,
                    self.padded.1 / 2,
                ),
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
            // The capture buffer goes back to the system when its frame drops.
            ctx.Flush();
        }
        Ok(out)
    }

    /// The texture itself when it can be read by a shader, else a copy of it.
    fn readable(&self, texture: &ID3D11Texture2D) -> Result<ID3D11Texture2D, ConvertError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Reads the description of a live texture.
        unsafe { texture.GetDesc(&mut desc) };
        if desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 {
            return Ok(texture.clone());
        }
        let mut scratch = self
            .scratch
            .lock()
            .map_err(|_| ConvertError::Internal("scratch mutex poisoned"))?;
        let fits = scratch.as_ref().is_some_and(|t| {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: Reads the description of a live texture.
            unsafe { t.GetDesc(&mut d) };
            (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format)
        });
        if !fits {
            let mut t = None;
            // SAFETY: Plain texture creation.
            unsafe {
                self.device.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: desc.Width,
                        Height: desc.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: desc.Format,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut t),
                )
            }
            .map_err(gpu("CreateTexture2D(scratch)"))?;
            *scratch = t;
        }
        let copy = scratch.clone().ok_or(ConvertError::Gpu {
            stage: "scratch",
            detail: "no texture".into(),
        })?;
        // SAFETY: Both textures are on this device; the device lock is held by the caller.
        unsafe { self.context.CopyResource(&copy, texture) };
        Ok(copy)
    }
}

fn make_slot(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    hdr10: bool,
) -> Result<Slot, ConvertError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: if hdr10 {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        },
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
        .map_err(gpu("CreateTexture2D(video render target)"))?;
    let texture: ID3D11Texture2D = texture.ok_or(ConvertError::Gpu {
        stage: "CreateTexture2D",
        detail: "no texture returned".into(),
    })?;
    let (y_format, uv_format) = if hdr10 {
        (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM)
    } else {
        (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM)
    };
    let luma = view(&texture, y_format, "CreateRenderTargetView(Y)")?;
    let chroma = view(&texture, uv_format, "CreateRenderTargetView(UV)")?;
    Ok(Slot {
        texture,
        luma,
        chroma,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{CaptureSource, Pixel, SourceOptions, Target, WgcSource};
    use mdcap_model::geom::Rect;
    use std::time::{Duration, Instant};
    use windows::Win32::{
        Devices::Display::*,
        Foundation::{ERROR_SUCCESS, HMODULE, POINT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_USAGE_STAGING, D3D11CreateDevice,
            },
            Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MONITORINFOEXW,
                MonitorFromPoint,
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

    /// The device, or a printed skip line.
    fn gpu_or_skip(test: &str) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        let d = device();
        if d.is_none() {
            eprintln!("SKIPPED {test}: no hardware Direct3D 11 device");
        }
        d
    }

    fn white(nits: f32) -> SdrWhite {
        SdrWhite::from_scrgb(nits / 80.).unwrap()
    }

    struct Src(ID3D11Texture2D, DXGI_FORMAT, (u32, u32));

    /// A source texture; `px(x, y)` gives linear/encoded RGB, written as BGRA8 (0..1 values) or
    /// FP16 scRGB as given.
    fn source(
        dev: &ID3D11Device,
        format: DXGI_FORMAT,
        w: u32,
        h: u32,
        px: impl Fn(u32, u32) -> [f32; 3],
    ) -> Src {
        let fp16 = format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let c = px(x, y);
                if fp16 {
                    for v in [c[0], c[1], c[2], 1.] {
                        data.extend_from_slice(&half(v));
                    }
                } else if format == DXGI_FORMAT_R10G10B10A2_UNORM {
                    let [r, g, b] = c.map(|v| (v * 1023.).round() as u32);
                    data.extend_from_slice(&(r | (g << 10) | (b << 20) | (3 << 30)).to_le_bytes());
                } else {
                    for v in [c[2], c[1], c[0], 1.] {
                        data.push((v * 255. + 0.5) as u8);
                    }
                }
            }
        }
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
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr().cast(),
            SysMemPitch: w * if fp16 { 8 } else { 4 },
            SysMemSlicePitch: 0,
        };
        let mut t = None;
        // SAFETY: `init` points at the packed pixels, which outlive the call.
        unsafe {
            dev.CreateTexture2D(&desc, Some(&init), Some(&mut t))
                .unwrap()
        };
        Src(t.unwrap(), format, (w, h))
    }

    struct Planes {
        w: usize,
        y: Vec<u8>,
        uv: Vec<u8>,
    }

    impl Planes {
        fn y(&self, x: usize, y: usize) -> u8 {
            self.y[y * self.w + x]
        }
        fn cb(&self, x: usize, y: usize) -> u8 {
            self.uv[y * self.w + 2 * x]
        }
        fn cr(&self, x: usize, y: usize) -> u8 {
            self.uv[y * self.w + 2 * x + 1]
        }
    }

    /// Reads the NV12 texture back through a staging copy.
    fn read_back(dev: &ID3D11Device, ctx: &ID3D11DeviceContext, out: &Yuv420Frame) -> Planes {
        read_planes(dev, ctx, out, DXGI_FORMAT_NV12)
    }

    fn read_planes(
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        out: &Yuv420Frame,
        format: DXGI_FORMAT,
    ) -> Planes {
        let (w, h) = (out.width, out.height);
        let bytes_per_pixel = if format == DXGI_FORMAT_P010 { 2 } else { 1 };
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
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut stage = None;
        // SAFETY: Staging copy and map of a texture on the same device.
        unsafe {
            dev.CreateTexture2D(&desc, None, Some(&mut stage)).unwrap();
            let stage = stage.unwrap();
            ctx.CopyResource(&stage, out.texture());
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&stage, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let base = m.pData.cast::<u8>();
            let pitch = m.RowPitch as usize;
            let (w, h) = (w as usize * bytes_per_pixel, h as usize);
            let mut y = Vec::new();
            for r in 0..h {
                y.extend_from_slice(std::slice::from_raw_parts(base.add(r * pitch), w));
            }
            let mut uv = Vec::new();
            for r in 0..h / 2 {
                uv.extend_from_slice(std::slice::from_raw_parts(base.add((h + r) * pitch), w));
            }
            ctx.Unmap(&stage, 0);
            Planes { w, y, uv }
        }
    }

    /// CPU reference: sRGB-encoded 0..1 RGB to limited-range BT.709 (Y, Cb, Cr).
    fn reference(c: [f32; 3]) -> [f32; 3] {
        let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        [
            16. + 219. * y,
            128. + 224. * (c[2] - y) / 1.8556,
            128. + 224. * (c[0] - y) / 1.5748,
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
        (sign | ((exp as u16) << 10) | mant).to_le_bytes()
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

    fn check(p: &Planes, x: usize, y: usize, rgb: [f32; 3], tol: f32, what: &str) {
        let want = reference(rgb);
        near(p.y(x, y), want[0], tol, &format!("Y {what}"));
        near(p.cb(x / 2, y / 2), want[1], tol, &format!("Cb {what}"));
        near(p.cr(x / 2, y / 2), want[2], tol, &format!("Cr {what}"));
    }

    #[test]
    fn white_levels_are_checked() {
        assert_eq!(SdrWhite::from_level(1000).unwrap().scrgb(), 1.);
        assert_eq!(SdrWhite::from_level(3000).unwrap().scrgb(), 3.);
        for bad in [0., -1., f32::NAN, f32::INFINITY, 51.] {
            assert!(SdrWhite::from_scrgb(bad).is_err(), "{bad}");
        }
        assert!(SdrWhite::from_level(0).is_err());
    }

    #[test]
    fn sdr_colours_match_reference() {
        let Some((dev, ctx)) = gpu_or_skip("sdr_colours_match_reference") else {
            return;
        };
        let conv = Converter::new(&dev, &ctx, 64, 64, 2).expect("converter");
        for c in COLOURS {
            let s = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 64, 64, |_, _| c);
            let out = conv.convert_texture(&s.0, s.1, s.2, white(80.)).unwrap();
            let p = read_back(&dev, &ctx, &out);
            check(
                &p,
                10,
                10,
                c.map(|v| (v * 255. + 0.5).floor() / 255.),
                1.5,
                &format!("{c:?}"),
            );
        }
    }

    #[test]
    fn p010_keeps_absolute_pq_levels_and_padding_bits() {
        let Some((dev, ctx)) = gpu_or_skip("p010_keeps_absolute_pq_levels_and_padding_bits") else {
            return;
        };
        let conv = match Converter::with_hdr10(&dev, &ctx, 64, 64, 2, true) {
            Ok(conv) => conv,
            Err(ConvertError::UnsupportedOutput(detail)) => {
                eprintln!("SKIPPED P010 conversion: {detail}");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        // References use BT.709/BT.2020 chromaticities with D65, ST 2084, and
        // H.273 limited-range Y'CbCr (64–940 luma, 64–960 chroma).
        let sc_rgb = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let pq = DXGI_FORMAT_R10G10B10A2_UNORM;
        for (format, rgb, codes) in [
            (sc_rgb, [0.; 3], [64, 512, 512]),
            (sc_rgb, [1.; 3], [490, 512, 512]),
            (sc_rgb, [12.5; 3], [723, 512, 512]),
            (sc_rgb, [1., 0., 0.], [325, 448, 598]),
            (sc_rgb, [0., 1., 0.], [450, 432, 476]),
            (sc_rgb, [0., 0., 1.], [226, 650, 535]),
            (pq, [1., 0., 0.], [294, 387, 960]),
            (pq, [0., 1., 0.], [658, 189, 100]),
            (pq, [0., 0., 1.], [116, 960, 476]),
        ] {
            let s = source(&dev, format, 64, 64, |_, _| rgb);
            for nits in [80., 240.] {
                let frame = conv.convert_texture(&s.0, s.1, s.2, white(nits)).unwrap();
                let p = read_planes(&dev, &ctx, &frame, DXGI_FORMAT_P010);
                let check = |word, code| {
                    let word = u16::from_le_bytes(word);
                    assert_eq!(word & 63, 0);
                    assert!(
                        (word >> 6).abs_diff(code) <= 1,
                        "{rgb:?}: code {} vs {code}",
                        word >> 6
                    );
                };
                for &word in p.y.as_chunks::<2>().0 {
                    check(word, codes[0]);
                }
                for words in p.uv.as_chunks::<4>().0 {
                    check([words[0], words[1]], codes[1]);
                    check([words[2], words[3]], codes[2]);
                }
            }
        }
    }

    #[test]
    fn hdr_colours_tone_map_at_two_white_levels() {
        let Some((dev, ctx)) = gpu_or_skip("hdr_colours_tone_map_at_two_white_levels") else {
            return;
        };
        let conv = Converter::new(&dev, &ctx, 64, 64, 2).expect("converter");
        for nits in [80f32, 240.] {
            let w = nits / 80.;
            // Linear scRGB: SDR colours at the white level, plus one highlight above it.
            let mut cases: Vec<[f32; 3]> = COLOURS.iter().map(|c| c.map(|v| v * w)).collect();
            cases.push([w * 2., w * 0.5, 0.]);
            for lin in cases {
                let s = source(&dev, DXGI_FORMAT_R16G16B16A16_FLOAT, 64, 64, |_, _| lin);
                let out = conv.convert_texture(&s.0, s.1, s.2, white(nits)).unwrap();
                let p = read_back(&dev, &ctx, &out);
                let mut n = lin.map(|v| v / w);
                let peak = n.iter().copied().fold(0., f32::max);
                if peak > 1.000977 {
                    n = n.map(|v| v / peak);
                }
                check(
                    &p,
                    10,
                    10,
                    n.map(srgb_encode),
                    2.,
                    &format!("{lin:?} white {nits}"),
                );
            }
        }
    }

    #[test]
    fn fp16_gamma_capture_recovers_sdr_shadow_codes() {
        let Some((dev, ctx)) = gpu_or_skip("fp16_gamma_capture_recovers_sdr_shadow_codes") else {
            return;
        };
        let mut conv = Converter::new(&dev, &ctx, 64, 64, 2).unwrap();
        conv.set_capture_gamma(Some(2.2));
        let code = 16.0f32 / 255.0;
        let s = source(&dev, DXGI_FORMAT_R16G16B16A16_FLOAT, 64, 64, |_, _| {
            [3.0 * code.powf(2.2); 3]
        });
        let out = conv.convert_texture(&s.0, s.1, s.2, white(240.0)).unwrap();
        check(
            &read_back(&dev, &ctx, &out),
            10,
            10,
            [code; 3],
            1.0,
            "gamma 2.2 shadow",
        );
    }

    #[test]
    fn quadrants_land_in_the_right_places_in_both_planes() {
        let Some((dev, ctx)) = gpu_or_skip("quadrants") else {
            return;
        };
        let quad = [
            [1., 0., 0.], // top left
            [0., 1., 0.], // top right
            [0., 0., 1.], // bottom left
            [1., 1., 1.], // bottom right
        ];
        let conv = Converter::new(&dev, &ctx, 32, 16, 1).expect("converter");
        let s = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 32, 16, |x, y| {
            quad[usize::from(x >= 16) + 2 * usize::from(y >= 8)]
        });
        let out = conv.convert_texture(&s.0, s.1, s.2, white(80.)).unwrap();
        let p = read_back(&dev, &ctx, &out);
        for (i, (x, y)) in [(4, 4), (24, 4), (4, 12), (24, 12)].into_iter().enumerate() {
            check(&p, x, y, quad[i], 1.5, &format!("quadrant {i}"));
        }
    }

    #[test]
    fn chroma_is_left_sited_with_edge_clamp() {
        let Some((dev, ctx)) = gpu_or_skip("chroma_is_left_sited") else {
            return;
        };
        let conv = Converter::new(&dev, &ctx, 64, 8, 3).expect("converter");
        // Black left of column 8, blue from column 8: the chroma sample at luma column 8 sees
        // columns 7, 8, 9 weighted 1:2:1, so three quarters blue; a centre-sited filter would
        // see only blue there and none at all one sample to the left.
        let s = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 64, 8, |x, _| {
            if x >= 8 { [0., 0., 1.] } else { [0., 0., 0.] }
        });
        let out = conv.convert_texture(&s.0, s.1, s.2, white(80.)).unwrap();
        let p = read_back(&dev, &ctx, &out);
        let cb = |b: f32| reference([0., 0., b])[1];
        near(p.cb(4, 0), cb(0.75), 1.5, "Cb at the edge sample");
        near(p.cb(3, 0), cb(0.), 1.5, "Cb one sample left of the edge");
        near(p.cb(5, 0), cb(1.), 1.5, "Cb right of the edge");
        // Only column 0 blue: the sample at column 0 reads column -1 as column 0 (clamp).
        let s = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 64, 8, |x, _| {
            if x == 0 { [0., 0., 1.] } else { [0., 0., 0.] }
        });
        let out = conv.convert_texture(&s.0, s.1, s.2, white(80.)).unwrap();
        let p = read_back(&dev, &ctx, &out);
        near(p.cb(0, 0), cb(0.75), 1.5, "Cb at the clamped left edge");
        // Only the last column blue: the last sample reads columns 61, 62, 63.
        let s = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 64, 8, |x, _| {
            if x == 63 { [0., 0., 1.] } else { [0., 0., 0.] }
        });
        let out = conv.convert_texture(&s.0, s.1, s.2, white(80.)).unwrap();
        let p = read_back(&dev, &ctx, &out);
        near(p.cb(31, 0), cb(0.25), 1.5, "Cb at the right edge");
    }

    #[test]
    fn odd_size_is_padded_by_repeating_the_edge() {
        let Some((dev, ctx)) = gpu_or_skip("odd_size") else {
            return;
        };
        let conv = Converter::new(&dev, &ctx, 63, 33, 1).expect("converter");
        let s = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 63, 33, |x, y| {
            if x == 62 || y == 32 {
                [1., 1., 1.]
            } else {
                [0., 0., 0.]
            }
        });
        let out = conv.convert_texture(&s.0, s.1, s.2, white(80.)).unwrap();
        assert_eq!((out.width, out.height), (64, 34));
        assert_eq!((out.visible_width, out.visible_height), (63, 33));
        let p = read_back(&dev, &ctx, &out);
        near(p.y(63, 10), 235., 1.5, "padded column repeats the edge");
        near(p.y(10, 33), 235., 1.5, "padded row repeats the edge");
        near(p.y(10, 10), 16., 1.5, "interior");
    }

    #[test]
    fn pool_is_first_in_first_out_and_exhausts() {
        let Some((dev, ctx)) = gpu_or_skip("pool") else {
            return;
        };
        let conv = Converter::new(&dev, &ctx, 16, 16, 2).expect("converter");
        let s = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 16, 16, |_, _| [0.; 3]);
        let go = || conv.convert_texture(&s.0, s.1, s.2, white(80.));
        let a = go().unwrap();
        let b = go().unwrap();
        assert_eq!(go().err(), Some(ConvertError::PoolExhausted));
        let (ta, tb) = (a.texture().clone(), b.texture().clone());
        drop(a);
        drop(b);
        assert_eq!(conv.free_count(), 2);
        // Reuse is first in, first out: a was returned first, so it comes out first.
        let x = go().unwrap();
        let y = go().unwrap();
        assert_eq!(x.texture().as_raw(), ta.as_raw());
        assert_eq!(y.texture().as_raw(), tb.as_raw());
        let wrong = source(&dev, DXGI_FORMAT_B8G8R8A8_UNORM, 32, 16, |_, _| [0.; 3]);
        assert!(
            conv.convert_texture(&wrong.0, wrong.1, wrong.2, white(80.))
                .is_err()
        );
    }

    #[test]
    fn converter_enables_protection_and_rejects_foreign_textures() {
        let Some((dev, ctx)) = gpu_or_skip("foreign texture") else {
            return;
        };
        let Some((other, _)) = gpu_or_skip("second device") else {
            return;
        };
        let conv = Converter::new(&dev, &ctx, 16, 16, 1).expect("converter");
        let lock: ID3D11Multithread = dev.cast().unwrap();
        // SAFETY: Queries the live device's multithread interface.
        assert!(unsafe { lock.GetMultithreadProtected().as_bool() });
        let s = source(&other, DXGI_FORMAT_B8G8R8A8_UNORM, 16, 16, |_, _| [0.; 3]);
        assert!(matches!(
            conv.convert_texture(&s.0, s.1, s.2, white(80.)),
            Err(ConvertError::Mismatch(_))
        ));
        assert_eq!(conv.free_count(), 1);
    }

    fn primary_display() -> Rect {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: Queries the primary monitor into a correctly sized struct.
        unsafe {
            let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let _ = GetMonitorInfoW(m, &mut info);
        }
        let r = info.rcMonitor;
        Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
    }

    // Match the primary monitor's GDI name to an active display path, as capture does.
    fn primary_hdr_white() -> Option<SdrWhite> {
        // SAFETY: Each Windows call receives correctly sized, live output buffers.
        unsafe {
            let mut monitor = MONITORINFOEXW::default();
            monitor.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let handle = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if !GetMonitorInfoW(handle, &mut monitor.monitorInfo).as_bool() {
                return None;
            }
            let (mut count, mut modes) = (0, 0);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut count, &mut modes)
                != ERROR_SUCCESS
            {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); count as usize];
            let mut mode_info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
            if QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut count,
                paths.as_mut_ptr(),
                &mut modes,
                mode_info.as_mut_ptr(),
                None,
            ) != ERROR_SUCCESS
            {
                return None;
            }
            for path in paths.iter().take(count as usize) {
                let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
                src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
                src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
                src.header.adapterId = path.sourceInfo.adapterId;
                src.header.id = path.sourceInfo.id;
                if DisplayConfigGetDeviceInfo(&mut src.header) != 0
                    || src.viewGdiDeviceName != monitor.szDevice
                {
                    continue;
                }
                let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
                color.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
                color.header.size = size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
                color.header.adapterId = path.targetInfo.adapterId;
                color.header.id = path.targetInfo.id;
                // Bit 1 is advancedColorEnabled.
                if DisplayConfigGetDeviceInfo(&mut color.header) != 0
                    || color.Anonymous.value & 2 == 0
                {
                    return None;
                }
                let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
                white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
                white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
                white.header.adapterId = path.targetInfo.adapterId;
                white.header.id = path.targetInfo.id;
                if DisplayConfigGetDeviceInfo(&mut white.header) != 0 {
                    return None;
                }
                return SdrWhite::from_level(white.SDRWhiteLevel).ok();
            }
            None
        }
    }

    #[test]
    #[ignore = "captures the real desktop twice; changing content can invalidate the HDR comparison"]
    fn a_real_wgc_display_frame_converts() {
        let Some(display_white) = primary_hdr_white() else {
            eprintln!(
                "SKIPPED real WGC frame comparison: primary display is SDR or its HDR white level is unavailable"
            );
            return;
        };
        let display = primary_display();
        for attempt in 1..=4 {
            let [Some(bgra), Some(fp16)] = [Pixel::Bgra8, Pixel::Fp16]
                .map(|pixel| real_wgc_luma(display, display_white, pixel))
            else {
                return;
            };
            if bgra.abs_diff(fp16) <= 12 {
                return;
            }
            // The two formats are captured separately. Retry the pair if desktop content moved
            // between captures, keeping the same tolerance to catch a wrong SDR reference white.
            assert!(
                attempt < 4,
                "FP16 mean {fp16}, BGRA8 mean {bgra} after {attempt} pairs"
            );
        }
    }

    fn real_wgc_luma(display: Rect, display_white: SdrWhite, pixel: Pixel) -> Option<u64> {
        let opened = WgcSource::open(SourceOptions {
            target: Target::Display(display),
            pointer: false,
            pixel,
            hide_border: false,
        });
        let mut source = match opened {
            Ok(s) => s,
            Err(e) => {
                eprintln!("SKIPPED real WGC frame ({pixel:?}): {e}");
                return None;
            }
        };
        let (dev, ctx) = (source.device().clone(), source.context().clone());
        let Some(frame) = source.next_frame(Duration::from_secs(3)).ok().flatten() else {
            eprintln!("SKIPPED real WGC frame ({pixel:?}): no frame arrived");
            return None;
        };
        let conv = Converter::new(&dev, &ctx, frame.width, frame.height, 2).expect("converter");
        let out = conv.convert(&frame, display_white).expect("convert");
        let size = (frame.width, frame.height);
        drop(frame);
        assert_eq!((out.visible_width, out.visible_height), size);
        let p = read_back(&dev, &ctx, &out);
        let mean = p.y.iter().map(|&v| u64::from(v)).sum::<u64>() / p.y.len() as u64;
        assert!((16..=235).contains(&mean), "{pixel:?} mean luma {mean}");
        assert!(
            p.y.iter().all(|&v| (16..=235).contains(&v)),
            "{pixel:?} out of range"
        );
        eprintln!(
            "real WGC frame {pixel:?} {}x{}: mean luma {mean}, SDR white {:.1} nits",
            size.0,
            size.1,
            display_white.scrgb() * 80.,
        );
        Some(mean)
    }

    #[test]
    #[ignore = "timing, run with --ignored --nocapture"]
    fn time_per_frame_at_3440x1440() {
        let Some((dev, ctx)) = gpu_or_skip("timing") else {
            return;
        };
        let (w, h) = (3440u32, 1440u32);
        let conv = Converter::new(&dev, &ctx, w, h, 2).expect("converter");
        for (format, name) in [
            (DXGI_FORMAT_B8G8R8A8_UNORM, "bgra8"),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, "fp16"),
        ] {
            let s = source(&dev, format, w, h, |x, y| {
                [(x % 7) as f32 / 7., (y % 5) as f32 / 5., 0.3]
            });
            let run = |n: u32| {
                for _ in 0..n {
                    drop(conv.convert_texture(&s.0, s.1, s.2, white(240.)).unwrap());
                }
                let last = conv.convert_texture(&s.0, s.1, s.2, white(240.)).unwrap();
                let _ = read_back(&dev, &ctx, &last);
            };
            run(5);
            let n = 100;
            let start = Instant::now();
            run(n);
            let ms = start.elapsed().as_secs_f64() * 1000. / f64::from(n + 1);
            println!("convert {name} {w}x{h}: {ms:.3} ms per frame (includes one readback)");
            assert!(ms < 12., "{name} too slow: {ms} ms");
        }
    }
}
