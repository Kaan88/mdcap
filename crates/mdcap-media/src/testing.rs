//! Synthetic capture inputs for tests of code that consumes a [`crate::CaptureSource`].
//! Nothing here opens a capture session or touches the desktop.

use std::marker::PhantomData;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

use crate::source::Frame;

/// A Direct3D 11 device: the hardware adapter, or the software rasterizer without one.
pub fn device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut failure = None;
    for (driver, flags) in [
        (
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        ),
        (D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
    ] {
        let (mut device, mut context) = (None, None);
        // SAFETY: Plain device creation into locals.
        let created = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match (created, device.zip(context)) {
            (Ok(()), Some(pair)) => return Ok(pair),
            (Err(error), _) => failure = Some(error),
            (Ok(()), None) => {}
        }
    }
    Err(failure.unwrap_or_else(windows::core::Error::empty))
}

/// A mid-grey BGRA8 picture of the given size, as a desktop capture would deliver.
pub fn picture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> windows::core::Result<ID3D11Texture2D> {
    let pixels = vec![0x80u8; width as usize * height as usize * 4];
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: width * 4,
        SysMemSlicePitch: 0,
    };
    let mut texture = None;
    // SAFETY: `init` points at the packed pixels, which outlive the call.
    unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut texture))? };
    texture.ok_or_else(windows::core::Error::empty)
}

/// A captured frame holding `picture`, stamped `qpc` in performance-counter ticks.
pub fn frame(picture: &ID3D11Texture2D, width: u32, height: u32, qpc: i64) -> Frame<'static> {
    Frame {
        texture: picture.clone(),
        width,
        height,
        visible_width: width,
        visible_height: height,
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        qpc,
        discarded_qpc: None,
        _lease: None,
        _source: PhantomData,
    }
}
