use super::*;

/// Visible pixels in the decoded raster, as specified by the container's clean aperture.
#[derive(Clone, Copy)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Straight, opaque RGBA pixels for the toolkit.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Decoded {
    pub fn picture(&self, crop: Crop, current: impl Fn() -> bool) -> Result<Picture> {
        // SAFETY: Keep the underlying sample alive through the read. The contiguous
        // copy normalizes pitch and works on 2-D buffers, including decoder surfaces.
        unsafe {
            let buffer = if self.sample.GetBufferCount()? == 1 {
                self.sample.GetBufferByIndex(0)?
            } else {
                self.sample.ConvertToContiguousBuffer()?
            };
            if let Ok(surface) = buffer.cast::<IMF2DBuffer>() {
                let (w, h) = if let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() {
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
                    self.raster
                };
                let mut bytes = vec![0; surface.GetContiguousLength()? as usize];
                surface.ContiguousCopyTo(&mut bytes)?;
                return nv12(
                    &bytes,
                    (w, h),
                    w.next_multiple_of(2) as usize,
                    crop,
                    current,
                );
            }
            let mut data = null_mut();
            let mut len = 0;
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let result = if data.is_null() || len == 0 {
                Err(Error::new(E_FAIL, "Empty decoded picture"))
            } else {
                nv12(
                    std::slice::from_raw_parts(data, len as usize),
                    self.raster,
                    self.stride,
                    crop,
                    current,
                )
            };
            buffer.Unlock()?;
            result
        }
    }
}

fn nv12(
    bytes: &[u8],
    (w, h): (u32, u32),
    stride: usize,
    crop: Crop,
    current: impl Fn() -> bool,
) -> Result<Picture> {
    let bad = || Error::new(E_FAIL, "Invalid decoded NV12 raster or clean aperture");
    let Crop {
        x,
        y,
        width,
        height,
    } = crop;
    if width == 0
        || height == 0
        || x.saturating_add(width) > w
        || y.saturating_add(height) > h
        || stride < w.div_ceil(2) as usize * 2
    {
        return Err(bad());
    }
    let y_len = stride.checked_mul(h as usize).ok_or_else(bad)?;
    let uv_rows = h.div_ceil(2) as usize;
    let uv_len = stride.checked_mul(uv_rows).ok_or_else(bad)?;
    let (luma, chroma) = bytes.split_at_checked(y_len).ok_or_else(bad)?;
    let chroma = chroma.get(..uv_len).ok_or_else(bad)?;
    let mut rgba = vec![0; width as usize * height as usize * 4];
    let last_chroma = w.div_ceil(2) as usize - 1;
    for (row, out) in (y as usize..).zip(rgba.chunks_exact_mut(width as usize * 4)) {
        if !current() {
            return Err(Error::from_hresult(E_ABORT));
        }
        let uv = row / 2;
        // With left siting, chroma is centered vertically between the two luma rows.
        let adjacent = if row % 2 == 0 {
            uv.saturating_sub(1)
        } else {
            (uv + 1).min(uv_rows - 1)
        };
        let uv = &chroma[uv * stride..][..stride];
        let adjacent = &chroma[adjacent * stride..][..stride];
        let row = &luma[row * stride..][..stride];
        for (col, px) in (x as usize..).zip(out.as_chunks_mut::<4>().0) {
            // Chroma is horizontally co-sited with even luma columns. Keep three
            // fractional bits through interpolation and combine with the 709 matrix.
            let left = (col / 2) * 2;
            let right = if col % 2 == 0 {
                left
            } else {
                (left / 2 + 1).min(last_chroma) * 2
            };
            let cb = 3 * (i32::from(uv[left]) + i32::from(uv[right]))
                + i32::from(adjacent[left])
                + i32::from(adjacent[right])
                - 1024;
            let cr = 3 * (i32::from(uv[left + 1]) + i32::from(uv[right + 1]))
                + i32::from(adjacent[left + 1])
                + i32::from(adjacent[right + 1])
                - 1024;
            // 255/219 for luma and 255/224 for chroma, scaled by 2^16.
            let y = 76309 * (i32::from(row[col]) - 16);
            let channel = |v: i32| ((v + 32768) >> 16).clamp(0, 255) as u8;
            *px = [
                channel(y + 14686 * cr),
                channel(y - 1747 * cb - 4366 * cr),
                channel(y + 17305 * cb),
                255,
            ];
        }
    }
    Ok(Picture {
        width,
        height,
        rgba,
    })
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
        let picture = nv12(&bytes, (4, 4), 6, crop, || true).unwrap();
        assert_eq!((picture.width, picture.height), (3, 3));
        let pixels = picture.rgba.as_chunks::<4>().0;
        assert_eq!(pixels[0], [0, 0, 0, 255]);
        assert_eq!(pixels[2], [255, 1, 0, 255]);
        assert_eq!(pixels[3], [55, 55, 55, 255]);
        assert_eq!(pixels[4], [130, 34, 34, 255]);
        assert_eq!(pixels[5], [205, 14, 14, 255]);
        assert_eq!(pixels[8], [105, 41, 41, 255]);
    }
}
