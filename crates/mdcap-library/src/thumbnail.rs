//! Obtain a real video frame from the Windows thumbnail provider on a worker thread.
use mdcap_model::{ids::CaptureId, journal::CaptureKind};
use std::{
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::*,
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY},
    },
    core::PCWSTR,
};

use crate::completion::THUMBNAIL;

/// How long the frame may wait for the journal lock, which other writers hold briefly.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The most a recording's thumbnail holds: the library's highest tile is 156 px, so this is
/// sharp there at 200 %. The provider keeps the clip's shape inside it.
const FRAME: SIZE = SIZE { cx: 640, cy: 360 };

/// Writes `thumb.png` next to the finished clip. Call from a COM worker, not the UI thread.
///
/// The shell is asked for the frame with no lock held. The file is written only under the
/// journal lock, and only while the recording is still finished and not discarded, so a
/// frame that arrives after a discard is dropped rather than written into a deleted capture.
pub fn recording_thumbnail(root: &Path, directory: &Path, id: CaptureId) -> io::Result<()> {
    let wide = shell_path(&directory.join(crate::CLIP_FILE))?;
    // SAFETY: this thread initializes the apartment and closes it after every COM call it
    // makes here has returned, so it owns all the apartment's objects and handles.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let result = frame(&wide).and_then(|png| publish(root, directory, id, &png));
        CoUninitialize();
        result
    }
}

/// A terminated absolute path the shell accepts. The shell's parser rejects the verbatim
/// `\\?\` form (`E_INVALIDARG`) that `canonicalize` gives, so that prefix is taken off again:
/// `\\?\C:\x` becomes `C:\x` and `\\?\UNC\server\share` becomes `\\server\share`.
pub(crate) fn shell_path(path: &Path) -> io::Result<Vec<u16>> {
    let absolute: Vec<u16> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .collect();
    let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    let mut plain = if absolute.starts_with(&unc) {
        r"\\"
            .encode_utf16()
            .chain(absolute[unc.len()..].iter().copied())
            .collect()
    } else if absolute.starts_with(&verbatim) {
        absolute[verbatim.len()..].to_vec()
    } else {
        absolute
    };
    if plain.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
    }
    plain.push(0);
    Ok(plain)
}

/// Asks the shell for one frame of the clip (a terminated wide path), as PNG bytes.
fn frame(clip: &[u16]) -> io::Result<Vec<u8>> {
    // Reading the clip yields to everything else; the guard ends before any lock is taken.
    let _background = crate::recovery::BackgroundScan::enter();
    // SAFETY: the terminated path outlives both calls, which need the apartment the caller
    // initialized; the bitmap they return is owned here and deleted below.
    let (factory, bitmap) = unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(clip.as_ptr()), None).map_err(io::Error::other)?;
        let bitmap = factory
            .GetImage(FRAME, SIIGBF_THUMBNAILONLY)
            .map_err(io::Error::other)?;
        (factory, bitmap)
    };
    let frame = pixels(bitmap).and_then(|(width, height, pixels)| {
        let image = mdshared_text::image::Image::new(width, height, pixels)
            .ok_or_else(|| io::Error::other("Invalid thumbnail"))?;
        crate::png(&image)
    });
    // SAFETY: the bitmap created above is deleted here exactly once, while its factory lives.
    unsafe {
        let _ = DeleteObject(bitmap.into());
    }
    drop(factory);
    frame
}

/// The frame's BGRA bytes, with opaque alpha, and its size.
fn pixels(bitmap: HBITMAP) -> io::Result<(u32, u32, Vec<u8>)> {
    // SAFETY: `bitmap` is a live HBITMAP for the whole call. `info`, `dib` and `pixels` are
    // writable for the sizes passed with them, and the screen DC is released on every path
    // after it was obtained.
    unsafe {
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
        Ok((width as u32, height as u32, pixels))
    }
}

/// Puts the frame beside the clip, or writes nothing once the recording is gone.
pub(crate) fn publish(root: &Path, directory: &Path, id: CaptureId, png: &[u8]) -> io::Result<()> {
    // A discard holds the same lock while it removes a capture's files.
    let _lock = crate::lock_until(root, Instant::now() + LOCK_WAIT)?;
    let gone = crate::recording::discard_pending(root, id)?
        || !crate::capture_by_id(root, id)?.is_some_and(|capture| {
            capture.kind == CaptureKind::Recording && capture.finished.is_some()
        });
    if gone {
        return Err(io::Error::other("Recording is no longer available"));
    }
    match crate::write_through(directory, &directory.join(THUMBNAIL), png, false, false) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error),
    }
    crate::sync_dir(directory)
}
