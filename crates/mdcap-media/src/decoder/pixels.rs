use super::*;

/// Visible pixels inside the decoded raster, from the container's clean aperture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    /// Letterbox in device pixels, preserving the visible aspect ratio.
    pub fn fit(self, (w, h): (u32, u32)) -> (u32, u32) {
        let (cw, ch) = (u64::from(self.width), u64::from(self.height));
        if u64::from(w) * ch <= u64::from(h) * cw {
            (w, (u64::from(w) * ch).div_ceil(cw) as u32)
        } else {
            ((u64::from(h) * cw).div_ceil(ch) as u32, h)
        }
    }
}

#[derive(Default)]
pub struct Converter {
    scratch: Vec<u8>,
    plan: Resize,
}

#[derive(Debug)]
pub enum PictureError {
    MediaFoundation(Error),
    InvalidRaster,
    Cancelled,
}

impl From<Error> for PictureError {
    fn from(error: Error) -> Self {
        Self::MediaFoundation(error)
    }
}

impl Converter {
    /// Converts directly to opaque BGRA at the preview size. Recorder H.264 uses
    /// BT.709 limited range and H.264 chroma location 0 (left, vertically centered),
    /// including older recordings without container colour metadata.
    pub fn picture(
        &mut self,
        frame: &Decoded,
        crop: Crop,
        size: (u32, u32),
        bgra: &mut Vec<u8>,
        current: impl Fn() -> bool,
    ) -> std::result::Result<(), PictureError> {
        if !current() {
            return Err(PictureError::Cancelled);
        }
        // SAFETY: The sample owns the memory for the duration of each lock. The 2-D
        // path checks the scanline pointer and extent against the returned allocation.
        unsafe {
            let buffer = if frame.sample.GetBufferCount()? == 1 {
                frame.sample.GetBufferByIndex(0)?
            } else {
                frame.sample.ConvertToContiguousBuffer()?
            };
            let raster = if let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() {
                let mut texture: Option<ID3D11Texture2D> = None;
                dxgi.GetResource(
                    &ID3D11Texture2D::IID,
                    std::ptr::from_mut(&mut texture).cast(),
                )?;
                let texture = texture.ok_or_else(|| Error::from_hresult(E_FAIL))?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                (desc.Width, desc.Height)
            } else {
                frame.raster
            };
            self.plan.prepare(crop, raster, size)?;
            if let Ok(surface) = buffer.cast::<IMF2DBuffer2>() {
                let (mut top, mut base, mut pitch, mut len) = (null_mut(), null_mut(), 0, 0);
                if surface
                    .Lock2DSize(
                        MF2DBuffer_LockFlags_Read,
                        &mut top,
                        &mut pitch,
                        &mut base,
                        &mut len,
                    )
                    .is_ok()
                {
                    let offset = (top as usize).checked_sub(base as usize);
                    let result = match offset {
                        Some(offset) if !base.is_null() && pitch > 0 && offset < len as usize => {
                            let bytes = std::slice::from_raw_parts(base, len as usize);
                            self.plan
                                .convert(&bytes[offset..], pitch as usize, bgra, &current)
                        }
                        _ => Err(PictureError::InvalidRaster),
                    };
                    surface.Unlock2D()?;
                    return result;
                }
            }
            if let Ok(surface) = buffer.cast::<IMF2DBuffer>() {
                self.scratch
                    .resize(surface.GetContiguousLength()? as usize, 0);
                surface.ContiguousCopyTo(&mut self.scratch)?;
                return self.plan.convert(
                    &self.scratch,
                    raster.0.next_multiple_of(2) as usize,
                    bgra,
                    &current,
                );
            }
            let mut data = null_mut();
            let mut len = 0;
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let result = if data.is_null() || len == 0 {
                Err(PictureError::InvalidRaster)
            } else {
                self.plan.convert(
                    std::slice::from_raw_parts(data, len as usize),
                    frame.stride,
                    bgra,
                    &current,
                )
            };
            buffer.Unlock()?;
            result
        }
    }
}

#[derive(Clone, Copy)]
struct Tap {
    a: usize,
    b: usize,
    weight: i32,
}

impl Tap {
    fn new(position: i64, extent: u32) -> Self {
        let position = position.clamp(0, i64::from(extent - 1) * 256);
        let a = (position >> 8) as usize;
        Self {
            a,
            b: (a + 1).min(extent as usize - 1),
            weight: (position & 255) as i32,
        }
    }

    fn sum(self, a: u8, b: u8) -> i32 {
        let a = i32::from(a);
        (a << 8) + (i32::from(b) - a) * self.weight
    }
}

fn axis(
    out: &mut Vec<(Tap, Tap)>,
    origin: u32,
    visible: u32,
    extent: u32,
    size: u32,
    vertical: bool,
) {
    out.clear();
    for i in 0..size {
        // Pixel centers, with the luma coordinate clamped to the clean aperture.
        let p = ((f64::from(i) + 0.5) * f64::from(visible) / f64::from(size) - 0.5)
            .clamp(0., f64::from(visible - 1));
        let at = ((f64::from(origin) + p) * 256.).round() as i64;
        let chroma = at / 2 - if vertical { 64 } else { 0 };
        out.push((Tap::new(at, extent), Tap::new(chroma, extent.div_ceil(2))));
    }
}

#[derive(Default)]
struct Resize {
    key: Option<Geometry>,
    columns: Vec<(Tap, Tap)>,
    rows: Vec<(Tap, Tap)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    crop: Crop,
    raster: (u32, u32),
    size: (u32, u32),
}

impl Resize {
    fn prepare(
        &mut self,
        crop: Crop,
        raster: (u32, u32),
        size: (u32, u32),
    ) -> std::result::Result<(), PictureError> {
        let key = Geometry { crop, raster, size };
        if self.key == Some(key) {
            return Ok(());
        }
        if crop.width == 0
            || crop.height == 0
            || size.0 == 0
            || size.1 == 0
            || crop.x.saturating_add(crop.width) > raster.0
            || crop.y.saturating_add(crop.height) > raster.1
        {
            return Err(PictureError::InvalidRaster);
        }
        axis(
            &mut self.columns,
            crop.x,
            crop.width,
            raster.0,
            size.0,
            false,
        );
        axis(&mut self.rows, crop.y, crop.height, raster.1, size.1, true);
        self.key = Some(key);
        Ok(())
    }

    fn convert(
        &self,
        bytes: &[u8],
        stride: usize,
        bgra: &mut Vec<u8>,
        current: &impl Fn() -> bool,
    ) -> std::result::Result<(), PictureError> {
        let Some(Geometry {
            raster: (w, h),
            size: (width, height),
            ..
        }) = self.key
        else {
            return Err(PictureError::InvalidRaster);
        };
        if stride < w.div_ceil(2) as usize * 2 {
            return Err(PictureError::InvalidRaster);
        }
        let y_len = stride
            .checked_mul(h as usize)
            .ok_or(PictureError::InvalidRaster)?;
        let uv_len = stride
            .checked_mul(h.div_ceil(2) as usize)
            .ok_or(PictureError::InvalidRaster)?;
        let (luma, chroma) = bytes
            .split_at_checked(y_len)
            .ok_or(PictureError::InvalidRaster)?;
        let chroma = chroma.get(..uv_len).ok_or(PictureError::InvalidRaster)?;
        bgra.resize(width as usize * height as usize * 4, 0);
        let row = |index| index * stride..(index + 1) * stride;
        for (&(y, cy), out) in self
            .rows
            .iter()
            .zip(bgra.chunks_exact_mut(width as usize * 4))
        {
            if !current() {
                return Err(PictureError::Cancelled);
            }
            let (y0, y1) = (&luma[row(y.a)], &luma[row(y.b)]);
            let uv0 = chroma[row(cy.a)].as_chunks::<2>().0;
            let uv1 = chroma[row(cy.b)].as_chunks::<2>().0;
            let interpolate =
                |top: i32, bottom: i32, weight: i32| (top << 8) + (bottom - top) * weight;
            for (&(x, cx), px) in self.columns.iter().zip(out.as_chunks_mut::<4>().0) {
                // SAFETY: prepare clamps every luma tap to the raster width and
                // every chroma tap to half that width, rounded up. Stride was
                // validated above for both planes.
                let (top, bottom, ul, ur, vl, vr) = unsafe {
                    (
                        x.sum(*y0.get_unchecked(x.a), *y0.get_unchecked(x.b)),
                        x.sum(*y1.get_unchecked(x.a), *y1.get_unchecked(x.b)),
                        uv0.get_unchecked(cx.a),
                        uv0.get_unchecked(cx.b),
                        uv1.get_unchecked(cx.a),
                        uv1.get_unchecked(cx.b),
                    )
                };
                let luma = (interpolate(top, bottom, y.weight) + 32768) >> 16;
                let cb = ((interpolate(cx.sum(ul[0], ur[0]), cx.sum(vl[0], vr[0]), cy.weight)
                    + 4096)
                    >> 13)
                    - 1024;
                let cr = ((interpolate(cx.sum(ul[1], ur[1]), cx.sum(vl[1], vr[1]), cy.weight)
                    + 4096)
                    >> 13)
                    - 1024;
                let luma = 76309 * (luma - 16);
                let channel = |v: i32| ((v + 32768) >> 16).clamp(0, 255) as u8;
                *px = [
                    channel(luma + 17305 * cb),
                    channel(luma - 1747 * cb - 4366 * cr),
                    channel(luma + 14686 * cr),
                    255,
                ];
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limited_range_and_bt709_siting_survive_odd_aperture() {
        let crop = Crop {
            x: 0,
            y: 0,
            width: 3,
            height: 3,
        };
        let bytes = [
            16, 235, 63, 0, 0, 0, 63, 63, 63, 0, 0, 0, 63, 63, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128,
            128, 102, 240, 0, 0, 128, 128, 128, 128, 0, 0,
        ];
        let mut resize = Resize::default();
        let mut picture = Vec::new();
        resize.prepare(crop, (4, 4), (3, 3)).unwrap();
        resize.convert(&bytes, 6, &mut picture, &|| true).unwrap();
        let pixels = picture.as_chunks::<4>().0;
        assert_eq!(pixels[0], [0, 0, 0, 255]);
        assert_eq!(pixels[2], [0, 1, 255, 255]);
        assert_eq!(pixels[3], [55, 55, 55, 255]);
        assert_eq!(pixels[4], [34, 34, 130, 255]);
        assert_eq!(pixels[5], [14, 14, 205, 255]);
        assert_eq!(pixels[8], [41, 41, 105, 255]);
        let capacity = picture.capacity();
        resize.prepare(crop, (4, 4), (1, 1)).unwrap();
        resize.convert(&bytes, 6, &mut picture, &|| true).unwrap();
        assert_eq!(picture, [34, 34, 130, 255]);
        assert_eq!(picture.capacity(), capacity);
    }
}
