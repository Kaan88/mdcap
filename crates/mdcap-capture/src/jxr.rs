//! Lossless half-float JPEG XR through Windows Imaging Component.

use windows::{
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HGLOBAL},
        Graphics::Imaging::*,
        System::{
            Com::{
                StructuredStorage::{CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2},
                *,
            },
            Variant::VARIANT,
        },
    },
    core::{Error, PWSTR, Result, w},
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: The same thread successfully initialized COM once for this guard.
        unsafe {
            CoUninitialize();
        }
    }
}

/// Encodes linear scRGB half words as a lossless JPEG XR without writing a file.
pub fn encode_jxr(width: u32, height: u32, pixels: &[u16]) -> Result<Vec<u8>> {
    let stride = width
        .checked_mul(8)
        .ok_or_else(|| Error::new(E_INVALIDARG, "Wide HDR image"))?;
    if width == 0
        || height == 0
        || (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            != Some(pixels.len())
    {
        return Err(Error::new(E_INVALIDARG, "Invalid HDR dimensions"));
    }
    // SAFETY: All interfaces live in this worker's COM apartment. WIC borrows validated buffers.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let buffer = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromIStream(&buffer)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatWmp, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut bag): (Option<IWICBitmapFrameEncode>, Option<IPropertyBag2>) =
            (None, None);
        encoder.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame.ok_or_else(|| Error::new(E_FAIL, "JPEG XR encoder returned no frame"))?;
        let bag = bag.ok_or_else(|| Error::new(E_FAIL, "JPEG XR encoder returned no options"))?;
        let property = PROPBAG2 {
            pstrName: PWSTR(w!("Lossless").as_ptr().cast_mut()),
            ..Default::default()
        };
        bag.Write(1, &property, &VARIANT::from(true))?;
        frame.Initialize(&bag)?;
        frame.SetSize(width, height)?;
        let mut format = GUID_WICPixelFormat64bppRGBAHalf;
        frame.SetPixelFormat(&mut format)?;
        if format != GUID_WICPixelFormat64bppRGBAHalf {
            return Err(Error::new(E_FAIL, "JPEG XR encoder refused RGBA half"));
        }
        let (prefix, bytes, suffix) = pixels.align_to::<u8>();
        debug_assert!(prefix.is_empty() && suffix.is_empty());
        frame.WritePixels(height, stride, bytes)?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut length = 0;
        buffer.Seek(0, STREAM_SEEK_END, Some(&mut length))?;
        buffer.Seek(0, STREAM_SEEK_SET, None)?;
        let length =
            u32::try_from(length).map_err(|_| Error::new(E_FAIL, "Oversized JPEG XR stream"))?;
        let mut result = vec![0; length as usize];
        let mut read = 0;
        buffer
            .Read(result.as_mut_ptr().cast(), length, Some(&mut read))
            .ok()?;
        if read != length {
            return Err(Error::new(E_FAIL, "Incomplete JPEG XR stream"));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn jpeg_xr_preserves_half_words_above_sdr_white() {
        let pixels = [
            0x4400_u16, 0x3142, 0xbc00, 0x3c00, 0x5000, 0x4200, 0x3800, 0x3c00,
        ];
        let encoded = encode_jxr(2, 1, &pixels).unwrap();
        assert!(encode_jxr(3, 1, &pixels).is_err());
        // SAFETY: The in-memory decoder only borrows live buffers inside this apartment.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let _apartment = Apartment;
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let stream = factory.CreateStream().unwrap();
            stream.InitializeFromMemory(&encoded).unwrap();
            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
                .unwrap();
            let frame = decoder.GetFrame(0).unwrap();
            let converter = factory.CreateFormatConverter().unwrap();
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat64bppRGBAHalf,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .unwrap();
            let source: IWICBitmapSource = converter.cast().unwrap();
            let mut output = [0; 16];
            source
                .CopyPixels(std::ptr::null(), 16, &mut output)
                .unwrap();
            assert_eq!(
                output
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|value| u16::from_le_bytes(*value))
                    .collect::<Vec<_>>(),
                pixels
            );
        }
    }
}
