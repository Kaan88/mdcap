use super::*;
use std::mem::ManuallyDrop;
use windows::Win32::{
    Foundation::RECT,
    Graphics::{
        Direct3D11::*,
        Dxgi::Common::{
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
        },
    },
};

/// Video processor output and staging textures reused for one preview geometry.
pub(super) struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video: ID3D11VideoContext1,
    geometry: Geometry,
    hdr10: bool,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    output: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    staging: ID3D11Texture2D,
}

impl Gpu {
    pub(super) fn matches(&self, device: &ID3D11Device, geometry: Geometry, hdr10: bool) -> bool {
        &self.device == device && self.geometry == geometry && self.hdr10 == hdr10
    }

    pub(super) fn new(device: ID3D11Device, geometry: Geometry, hdr10: bool) -> Result<Self> {
        // SAFETY: The device and immediate context own all views, state and textures.
        unsafe {
            let context = device.GetImmediateContext()?;
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video: ID3D11VideoContext1 = context.cast()?;
            let enumerator = video_device.CreateVideoProcessorEnumerator(
                &D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputWidth: geometry.raster.0,
                    InputHeight: geometry.raster.1,
                    OutputWidth: geometry.size.0,
                    OutputHeight: geometry.size.1,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                    ..Default::default()
                },
            )?;
            let input = if hdr10 {
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020
            } else {
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
            };
            // Not every driver converts PQ to an SDR picture, and one that does not may show
            // the wrong colours without an error, so it is asked first.
            if hdr10
                && !enumerator
                    .cast::<ID3D11VideoProcessorEnumerator1>()?
                    .CheckVideoProcessorFormatConversion(
                        DXGI_FORMAT_P010,
                        input,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    )?
                    .as_bool()
            {
                return Err(Error::new(
                    E_FAIL,
                    "This display adapter cannot show an HDR recording in the preview",
                ));
            }
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            let mut desc = D3D11_TEXTURE2D_DESC {
                Width: geometry.size.0,
                Height: geometry.size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut output = None;
            device.CreateTexture2D(&desc, None, Some(&mut output))?;
            let output = output.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let mut view = None;
            video_device.CreateVideoProcessorOutputView(
                &output,
                &enumerator,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut view),
            )?;
            let view = view.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.ok_or_else(|| Error::from_hresult(E_FAIL))?;

            let crop = geometry.crop;
            let src = RECT {
                left: crop.x as i32,
                top: crop.y as i32,
                right: (crop.x + crop.width) as i32,
                bottom: (crop.y + crop.height) as i32,
            };
            let dst = RECT {
                left: 0,
                top: 0,
                right: geometry.size.0 as i32,
                bottom: geometry.size.1 as i32,
            };
            video.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            video.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            video.VideoProcessorSetStreamColorSpace1(&processor, 0, input);
            video.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            video.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src));
            video.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst));
            video.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst));
            Ok(Self {
                device,
                context,
                video_device,
                video,
                geometry,
                hdr10,
                enumerator,
                processor,
                output,
                view,
                staging,
            })
        }
    }

    pub(super) fn convert(
        &self,
        texture: &ID3D11Texture2D,
        subresource: u32,
        mip_levels: u32,
        bgra: &mut Vec<u8>,
    ) -> Result<()> {
        // SAFETY: The decoder sample owns this texture and array slice until the
        // blocking map completes. The staging texture is mapped read-only here.
        unsafe {
            let mut desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            desc.Anonymous.Texture2D.MipSlice = subresource % mip_levels;
            desc.Anonymous.Texture2D.ArraySlice = subresource / mip_levels;
            let mut input = None;
            self.video_device.CreateVideoProcessorInputView(
                texture,
                &self.enumerator,
                &desc,
                Some(&mut input),
            )?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(
                    input.ok_or_else(|| Error::from_hresult(E_FAIL))?,
                )),
                ..Default::default()
            };
            let result = self.video.VideoProcessorBlt(
                &self.processor,
                &self.view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
            self.context.CopyResource(&self.staging, &self.output);
            let (width, height) = self.geometry.size;
            let row_bytes = width as usize * 4;
            bgra.resize(row_bytes * height as usize, 0);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let pitch = map.RowPitch as usize;
            let pixels = map.pData.cast::<u8>();
            let result = if pitch < row_bytes || pixels.is_null() {
                Err(Error::new(E_FAIL, "Invalid decoder staging texture"))
            } else {
                if pitch == row_bytes {
                    std::ptr::copy_nonoverlapping(pixels, bgra.as_mut_ptr(), bgra.len());
                } else {
                    for (y, row) in bgra.chunks_exact_mut(row_bytes).enumerate() {
                        std::ptr::copy_nonoverlapping(
                            pixels.add(y * pitch),
                            row.as_mut_ptr(),
                            row_bytes,
                        );
                    }
                }
                Ok(())
            };
            self.context.Unmap(&self.staging, 0);
            result
        }
    }
}
