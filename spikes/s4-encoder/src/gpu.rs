use crate::{fail, Config};
use std::mem::ManuallyDrop;
use windows::core::*;
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct3D::*,
        Direct3D11::*,
        Dxgi::{Common::*, *},
    },
    Media::MediaFoundation::*,
};

pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext1,
    pub display: DXGI_OUTPUT_DESC,
    pub manager: IMFDXGIDeviceManager,
}
impl Gpu {
    pub unsafe fn new() -> Result<Self> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let adapter: IDXGIAdapter = factory.EnumAdapters1(0)?.cast()?;
        let display = adapter.EnumOutputs(0)?.GetDesc()?;
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let device = dev.unwrap();
        let ctx: ID3D11DeviceContext1 = ctx.unwrap().cast()?;
        let _ = ctx
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        let (mut manager, mut token) = (None, 0);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.unwrap();
        manager.ResetDevice(&device, token)?;
        Ok(Self {
            device,
            ctx,
            display,
            manager,
        })
    }
}

pub struct Converter {
    pub bgra: ID3D11Texture2D,
    render: ID3D11RenderTargetView,
    input: ID3D11VideoProcessorInputView,
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    allocator: IMFVideoSampleAllocatorEx,
    width: u32,
    height: u32,
}

impl Converter {
    pub unsafe fn new(g: &Gpu, c: &Config, ty: &IMFMediaType) -> Result<Self> {
        let (width, height) = c.size;
        let texdesc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut bgra = None;
        g.device.CreateTexture2D(&texdesc, None, Some(&mut bgra))?;
        let bgra = bgra.unwrap();
        let mut render = None;
        g.device
            .CreateRenderTargetView(&bgra, None, Some(&mut render))?;
        let video: ID3D11VideoDevice = g.device.cast()?;
        let context: ID3D11VideoContext = g.ctx.cast()?;
        let rate = DXGI_RATIONAL {
            Numerator: c.fps,
            Denominator: 1,
        };
        let enumerator =
            video.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                OutputFrameRate: rate,
                InputWidth: width,
                InputHeight: height,
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            })?;
        let processor = video.CreateVideoProcessor(&enumerator, 0)?;
        context.VideoProcessorSetStreamFrameFormat(
            &processor,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        let vc1: ID3D11VideoContext1 = context.cast()?;
        vc1.VideoProcessorSetStreamColorSpace1(
            &processor,
            0,
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        );
        vc1.VideoProcessorSetOutputColorSpace1(
            &processor,
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        );
        let mut input = None;
        video.CreateVideoProcessorInputView(
            &bgra,
            &enumerator,
            &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut input),
        )?;
        let mut ptr = std::ptr::null_mut();
        MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut ptr)?;
        let allocator = IMFVideoSampleAllocatorEx::from_raw(ptr);
        allocator.SetDirectXManager(&g.manager)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        allocator.InitializeSampleAllocatorEx(6, 24, &attrs, ty)?;
        Ok(Self {
            bgra,
            render: render.unwrap(),
            input: input.unwrap(),
            processor,
            enumerator,
            video,
            context,
            allocator,
            width,
            height,
        })
    }
    pub unsafe fn draw(&self, g: &Gpu, n: u64) {
        g.ctx
            .ClearRenderTargetView(&self.render, &[0.08, 0.13, 0.21, 1.0]);
        let w = self.width as i32;
        let h = self.height as i32;
        let x = ((n * 13) % self.width as u64) as i32;
        let y = ((n * 7) % self.height as u64) as i32;
        let rects = [
            RECT {
                left: x,
                top: 0,
                right: (x + w / 7 + 1).min(w),
                bottom: h,
            },
            RECT {
                left: 0,
                top: y,
                right: w,
                bottom: (y + h / 9 + 1).min(h),
            },
        ];
        g.ctx
            .ClearView(&self.render, &[0.9, 0.65, 0.12, 1.0], Some(&rects));
    }
    pub unsafe fn copy(&self, g: &Gpu, tex: &ID3D11Texture2D) {
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.width,
            bottom: self.height,
            back: 1,
        };
        g.ctx
            .CopySubresourceRegion(&self.bgra, 0, 0, 0, 0, tex, 0, Some(&region));
    }
    pub unsafe fn convert(&self) -> Result<IMFSample> {
        let sample = self.allocator.AllocateSample()?;
        let buf: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
        let mut ptr = std::ptr::null_mut();
        buf.GetResource(&ID3D11Texture2D::IID, &mut ptr)?;
        let tex = ID3D11Texture2D::from_raw(ptr);
        if buf.GetSubresourceIndex()? != 0 {
            return Err(fail("unexpected NV12 array slice"));
        }
        let mut output = None;
        self.video.CreateVideoProcessorOutputView(
            &tex,
            &self.enumerator,
            &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut output),
        )?;
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        };
        let result = self.context.VideoProcessorBlt(
            &self.processor,
            &output.unwrap(),
            0,
            std::slice::from_ref(&stream),
        );
        ManuallyDrop::drop(&mut stream.pInputSurface);
        result?;
        Ok(sample)
    }
}
