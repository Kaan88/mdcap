//! Obtain a real video frame from the Windows thumbnail provider on a worker thread.
use std::{io, os::windows::ffi::OsStrExt, path::Path};
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::*,
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY},
    },
    core::PCWSTR,
};

/// Writes `thumb.png` next to the finished clip. Call from a COM worker, not the UI thread.
pub fn recording_thumbnail(directory: &Path) -> io::Result<()> {
    let path = directory.join(crate::CLIP_FILE);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: This thread owns the COM apartment and all bitmap and DC handles below.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let result = (|| {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
                    .map_err(io::Error::other)?;
            let bitmap = factory
                .GetImage(SIZE { cx: 320, cy: 180 }, SIIGBF_THUMBNAILONLY)
                .map_err(io::Error::other)?;
            let result = (|| {
                let mut info = BITMAP::default();
                if GetObjectW(
                    bitmap.into(),
                    size_of::<BITMAP>() as i32,
                    Some((&mut info as *mut BITMAP).cast()),
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let (width, height) = (info.bmWidth, info.bmHeight.abs());
                if width <= 0 || height <= 0 || width > 4096 || height > 4096 {
                    return Err(io::Error::other("Invalid thumbnail size"));
                }
                let mut pixels = vec![0u8; width as usize * height as usize * 4];
                let mut dib = BITMAPINFO::default();
                dib.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                dib.bmiHeader.biWidth = width;
                dib.bmiHeader.biHeight = -height;
                dib.bmiHeader.biPlanes = 1;
                dib.bmiHeader.biBitCount = 32;
                dib.bmiHeader.biCompression = BI_RGB.0;
                let dc = GetDC(None);
                if dc.is_invalid() {
                    return Err(io::Error::last_os_error());
                }
                let rows = GetDIBits(
                    dc,
                    bitmap,
                    0,
                    height as u32,
                    Some(pixels.as_mut_ptr().cast()),
                    &mut dib,
                    DIB_RGB_COLORS,
                );
                ReleaseDC(None, dc);
                if rows != height {
                    return Err(io::Error::other("Cannot read thumbnail"));
                }
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                    pixel[3] = 255;
                }
                let image = mdshared_text::image::Image::new(width as u32, height as u32, pixels)
                    .ok_or_else(|| io::Error::other("Invalid thumbnail"))?;
                let bytes = crate::png(&image)?;
                crate::write_through(directory, &directory.join("thumb.png"), &bytes, true, false)?;
                crate::sync_dir(directory)
            })();
            let _ = DeleteObject(bitmap.into());
            result
        })();
        CoUninitialize();
        result
    }
}
