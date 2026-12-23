use super::*;
#[path = "gpu.rs"]
mod gpu;

/// Visible pixels inside the decoded raster, from the container's clean aperture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    /// Letterbox in device pixels, preserving the visible aspect ratio. The result is
    /// never larger than the picture: a preview is not upscaled past 1:1.
    pub fn fit(self, (w, h): (u32, u32)) -> (u32, u32) {
        let (w, h) = (w.min(self.width), h.min(self.height));
        let (cw, ch) = (u64::from(self.width), u64::from(self.height));
        if u64::from(w) * ch <= u64::from(h) * cw {
            (w, (u64::from(w) * ch).div_ceil(cw) as u32)
        } else {
            ((u64::from(h) * cw).div_ceil(ch) as u32, h)
        }
    }
}

/// Which way a picture was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PicturePath {
    /// The video processor: the decoder's surface to BGRA on the GPU, read back once.
    /// Only decoders that decode on the GPU give surfaces.
    VideoProcessor,
    /// The processor: NV12 from memory, which is what the software decoder gives.
    Processor,
}

#[derive(Default)]
pub struct Converter {
    gpu: Option<gpu::Gpu>,
    scratch: Vec<u8>,
    plan: Resize,
}

#[derive(Debug)]
pub enum PictureError {
    MediaFoundation(Error),
    InvalidRaster,
    /// A ten-bit picture the decoder did not leave on the GPU.
    HdrInMemory,
    /// The display adapter's video processor does not convert HDR10 to an SDR picture. No
    /// other decoder changes that: they all hand their pictures to the same adapter.
    HdrAdapter,
    Cancelled,
}

impl From<Error> for PictureError {
    fn from(error: Error) -> Self {
        Self::MediaFoundation(error)
    }
}

impl Converter {
    /// Converts one decoded picture to opaque BGRA of `size` pixels, the preview size
    /// fitted into the clean aperture. A decoder surface goes through the video
    /// processor (see [`gpu`]); NV12 in memory is converted here. The recorder's SDR is
    /// BT.709 limited range with chroma location 0 (left, vertically centred), including
    /// older recordings without container colour metadata. HDR10 is converted by the video
    /// processor alone.
    pub fn picture(
        &mut self,
        frame: &Decoded,
        crop: Crop,
        size: (u32, u32),
        bgra: &mut Vec<u8>,
        current: impl Fn() -> bool,
    ) -> std::result::Result<PicturePath, PictureError> {
        if !current() {
            return Err(PictureError::Cancelled);
        }
        // SAFETY: The sample owns the memory for the duration of each lock. The 2-D
        // path checks the scanline pointer and extent against the returned allocation.
        unsafe {
            let sample = &frame.sample.sample;
            let buffer = if sample.GetBufferCount()? == 1 {
                sample.GetBufferByIndex(0)?
            } else {
                sample.ConvertToContiguousBuffer()?
            };
            if let Ok(surface) = buffer.cast::<IMFDXGIBuffer>() {
                self.video_processor(&surface, crop, size, frame.hdr10, bgra)?;
                return Ok(PicturePath::VideoProcessor);
            }
            if frame.hdr10 {
                return Err(PictureError::HdrInMemory);
            }
            let raster = frame.raster;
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
                    return result.map(|()| PicturePath::Processor);
                }
            }
            if let Ok(surface) = buffer.cast::<IMF2DBuffer>() {
                self.scratch
                    .resize(surface.GetContiguousLength()? as usize, 0);
                surface.ContiguousCopyTo(&mut self.scratch)?;
                return self
                    .plan
                    .convert(
                        &self.scratch,
                        raster.0.next_multiple_of(2) as usize,
                        bgra,
                        &current,
                    )
                    .map(|()| PicturePath::Processor);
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
            result.map(|()| PicturePath::Processor)
        }
    }

    /// A decoder's surface: the video processor crops, scales and converts it on the
    /// GPU, and the result is read back through one staging texture.
    fn video_processor(
        &mut self,
        surface: &IMFDXGIBuffer,
        crop: Crop,
        size: (u32, u32),
        hdr10: bool,
        bgra: &mut Vec<u8>,
    ) -> std::result::Result<(), PictureError> {
        // SAFETY: The sample keeps the surface alive. The decoder made it on the device
        // the worker created, which is protected for use from more than one thread.
        unsafe {
            let mut resource: Option<ID3D11Texture2D> = None;
            surface.GetResource(
                &ID3D11Texture2D::IID,
                std::ptr::from_mut(&mut resource).cast(),
            )?;
            let resource = resource.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            resource.GetDesc(&mut desc);
            let geometry = Geometry::checked(crop, (desc.Width, desc.Height), size)?;
            let device = resource.GetDevice()?;
            if !self
                .gpu
                .as_ref()
                .is_some_and(|gpu| gpu.matches(&device, geometry, hdr10))
            {
                self.gpu = Some(gpu::Gpu::new(device, geometry, hdr10)?);
            }
            self.gpu.as_ref().expect("created or found above").convert(
                &resource,
                surface.GetSubresourceIndex()?,
                desc.MipLevels,
                bgra,
            )?;
            Ok(())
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

/// Where each output line (or column) takes its luma and chroma samples from, as
/// positions in 8.8 fixed point.
///
/// `prefiltered` is for a plane already averaged 2 by 2 (see [`box_filter`]): its
/// sample `k` then stands for samples `2k` and `2k + 1`, so its centre is at `2k + ½`
/// in sample units and every position is `(at - 128) / 2` with half as many samples.
fn axis(
    out: &mut Vec<(Tap, Tap)>,
    origin: u32,
    visible: u32,
    extent: u32,
    size: u32,
    vertical: bool,
    prefiltered: bool,
) {
    out.clear();
    let position = |at: i64| if prefiltered { (at - 128) / 2 } else { at };
    let samples = |n: u32| if prefiltered { n.div_ceil(2) } else { n };
    for i in 0..size {
        // Pixel centers, with the luma coordinate clamped to the clean aperture.
        let p = ((f64::from(i) + 0.5) * f64::from(visible) / f64::from(size) - 0.5)
            .clamp(0., f64::from(visible - 1));
        let at = ((f64::from(origin) + p) * 256.).round() as i64;
        // Chroma location 0: level with the left luma sample, halfway between lines.
        let chroma = at / 2 - if vertical { 64 } else { 0 };
        out.push((
            Tap::new(position(at), samples(extent)),
            Tap::new(position(chroma), samples(extent.div_ceil(2))),
        ));
    }
}

#[derive(Default)]
struct Resize {
    key: Option<Geometry>,
    columns: Vec<(Tap, Tap)>,
    rows: Vec<(Tap, Tap)>,
    filtered: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    crop: Crop,
    raster: (u32, u32),
    size: (u32, u32),
}

impl Geometry {
    /// Whether each axis is shrunk to a half or less, and so is averaged 2 by 2 first.
    fn prefilter(self) -> (bool, bool) {
        (
            self.size.0 <= self.crop.width / 2,
            self.size.1 <= self.crop.height / 2,
        )
    }

    fn checked(
        crop: Crop,
        raster: (u32, u32),
        size: (u32, u32),
    ) -> std::result::Result<Self, PictureError> {
        if crop.width == 0
            || crop.height == 0
            || size.0 == 0
            || size.1 == 0
            || crop.x.saturating_add(crop.width) > raster.0
            || crop.y.saturating_add(crop.height) > raster.1
        {
            return Err(PictureError::InvalidRaster);
        }
        Ok(Self { crop, raster, size })
    }
}

impl Resize {
    fn prepare(
        &mut self,
        crop: Crop,
        raster: (u32, u32),
        size: (u32, u32),
    ) -> std::result::Result<(), PictureError> {
        let key = Geometry::checked(crop, raster, size)?;
        if self.key == Some(key) {
            return Ok(());
        }
        let (wide, high) = key.prefilter();
        axis(
            &mut self.columns,
            crop.x,
            crop.width,
            raster.0,
            size.0,
            false,
            wide,
        );
        axis(
            &mut self.rows,
            crop.y,
            crop.height,
            raster.1,
            size.1,
            true,
            high,
        );
        self.key = Some(key);
        Ok(())
    }

    fn convert(
        &mut self,
        bytes: &[u8],
        stride: usize,
        bgra: &mut Vec<u8>,
        current: &impl Fn() -> bool,
    ) -> std::result::Result<(), PictureError> {
        let Some(
            geometry @ Geometry {
                raster: (w, h),
                size: (width, height),
                ..
            },
        ) = self.key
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
        // Shrinking by half or more averages each 2 by 2 block first, so the two
        // taps that follow stand for all the samples the output pixel covers.
        let (wide, high) = geometry.prefilter();
        let step = |half: bool| usize::from(half) + 1;
        let (sx, sy) = (step(wide), step(high));
        let (luma, chroma, y_stride, uv_stride) = if !(wide || high) {
            (luma, chroma, stride, stride)
        } else {
            let (yw, yh) = ((w as usize).div_ceil(sx), (h as usize).div_ceil(sy));
            let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
            let (uw, uh) = (cw.div_ceil(sx) * 2, ch.div_ceil(sy));
            self.filtered.resize(yw * yh + uw * uh, 0);
            let (y, uv) = self.filtered.split_at_mut(yw * yh);
            box_filter(
                luma, y, w as usize, h as usize, stride, yw, sx, sy, 1, current,
            )?;
            box_filter(chroma, uv, cw, ch, stride, uw, sx, sy, 2, current)?;
            (&*y, &*uv, yw, uw)
        };
        bgra.resize(width as usize * height as usize * 4, 0);
        let row = |index: usize, stride: usize| index * stride..(index + 1) * stride;
        for (&(y, cy), out) in self
            .rows
            .iter()
            .zip(bgra.chunks_exact_mut(width as usize * 4))
        {
            if !current() {
                return Err(PictureError::Cancelled);
            }
            let (y0, y1) = (&luma[row(y.a, y_stride)], &luma[row(y.b, y_stride)]);
            let uv0 = chroma[row(cy.a, uv_stride)].as_chunks::<2>().0;
            let uv1 = chroma[row(cy.b, uv_stride)].as_chunks::<2>().0;
            let interpolate =
                |top: i32, bottom: i32, weight: i32| (top << 8) + (bottom - top) * weight;
            for (&(x, cx), px) in self.columns.iter().zip(out.as_chunks_mut::<4>().0) {
                // SAFETY: prepare clamps every luma tap to the plane's width and every
                // chroma tap to half that width, rounded up, for the plane it will read
                // (the averaged one when shrinking). Stride was validated above for both.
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

/// Averages each `sx` by `sy` block of one plane into a sample: the prefilter for
/// shrinking, which keeps thin lines and text from flickering. `channels` is 1 for luma
/// and 2 for interleaved chroma; `w` and `h` count samples, not bytes. A last block
/// that runs past the edge repeats the edge.
#[allow(clippy::too_many_arguments)]
fn box_filter(
    input: &[u8],
    output: &mut [u8],
    w: usize,
    h: usize,
    src_stride: usize,
    dst_stride: usize,
    sx: usize,
    sy: usize,
    channels: usize,
    current: &impl Fn() -> bool,
) -> std::result::Result<(), PictureError> {
    let invalid = || PictureError::InvalidRaster;
    let width = w.checked_mul(channels).ok_or_else(invalid)?;
    let line = |first: usize| -> std::result::Result<&[u8], PictureError> {
        input
            .get(first * src_stride..)
            .and_then(|rest| rest.get(..width))
            .ok_or_else(invalid)
    };
    for (y, row) in output.chunks_exact_mut(dst_stride).enumerate() {
        if !current() {
            return Err(PictureError::Cancelled);
        }
        let lines = line(y * sy)?;
        let next = line((y * sy + sy - 1).min(h - 1))?;
        for (x, block) in row.chunks_exact_mut(channels).enumerate() {
            let first = x * sx * channels;
            let last = ((x + 1) * sx - 1).min(w - 1) * channels;
            for (c, out) in block.iter_mut().enumerate() {
                let (a, b) = (first + c, last + c);
                *out = ((u16::from(lines[a])
                    + u16::from(lines[b])
                    + u16::from(next[a])
                    + u16::from(next[b])
                    + 2)
                    / 4) as u8;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const APERTURE: Crop = Crop {
        x: 0,
        y: 0,
        width: 3,
        height: 3,
    };

    /// A 4 by 4 raster with an odd aperture inside it, luma then NV12 chroma.
    const BYTES: [u8; 36] = [
        16, 235, 63, 0, 0, 0, //
        63, 63, 63, 0, 0, 0, //
        63, 63, 63, 0, 0, 0, //
        0, 0, 0, 0, 0, 0, //
        128, 128, 102, 240, 0, 0, //
        128, 128, 128, 128, 0, 0,
    ];

    fn convert(
        resize: &mut Resize,
        crop: Crop,
        size: (u32, u32),
        bytes: &[u8],
        stride: usize,
    ) -> Vec<[u8; 4]> {
        let mut picture = Vec::new();
        resize.prepare(crop, (4, 4), size).unwrap();
        resize
            .convert(bytes, stride, &mut picture, &|| true)
            .unwrap();
        assert_eq!(picture.len(), size.0 as usize * size.1 as usize * 4);
        picture.as_chunks::<4>().0.to_vec()
    }

    #[test]
    fn limited_range_and_bt709_siting_survive_odd_aperture() {
        let mut resize = Resize::default();
        let picture = convert(&mut resize, APERTURE, (3, 3), &BYTES, 6);
        assert_eq!(picture[0], [0, 0, 0, 255]);
        assert_eq!(picture[2], [0, 1, 255, 255]);
        assert_eq!(picture[3], [55, 55, 55, 255]);
        assert_eq!(picture[4], [34, 34, 130, 255]);
        assert_eq!(picture[5], [14, 14, 205, 255]);
        assert_eq!(picture[8], [41, 41, 105, 255]);
    }

    #[test]
    fn shrinking_by_half_averages_two_by_two_blocks() {
        let mut resize = Resize::default();
        // The whole 4 by 4 raster to 2 by 2: every output pixel is one averaged block.
        // Luma blocks are 94, 32, 32 and 16; chroma averages to 122 and 156.
        let picture = convert(
            &mut resize,
            Crop {
                width: 4,
                height: 4,
                ..APERTURE
            },
            (2, 2),
            &BYTES,
            6,
        );
        assert_eq!(picture[0], [78, 77, 141, 255]);
        assert_eq!(picture[1], [6, 5, 69, 255]);
        assert_eq!(picture[2], [6, 5, 69, 255]);
        assert_eq!(picture[3], [0, 0, 50, 255]);
        // Exactly half is still averaged; one pixel more is not. A raster with neutral
        // chroma makes the two paths agree on one grey, which checks each size prepares
        // and converts (the tap arithmetic is checked against the reference below).
        let mut flat = [128u8; 36];
        flat[..24].fill(100);
        for size in [(2, 2), (3, 3), (2, 4), (4, 2), (1, 1), (1, 2), (2, 1)] {
            let picture = convert(
                &mut resize,
                Crop {
                    width: 4,
                    height: 4,
                    ..APERTURE
                },
                size,
                &flat,
                6,
            );
            assert!(
                picture.iter().all(|px| px[..3] == [98, 98, 98]),
                "{size:?}: {picture:?}"
            );
        }
        // A preview is never made larger than the picture, so nothing here upscales.
        for (bounds, fitted) in [
            ((4000, 4000), (3, 3)),
            ((1920, 1080), (3, 3)),
            ((1, 1), (1, 1)),
            ((2, 4000), (2, 2)),
            ((4000, 1), (1, 1)),
        ] {
            assert_eq!(APERTURE.fit(bounds), fitted);
        }
        let wide = Crop {
            width: 161,
            height: 89,
            ..APERTURE
        };
        assert_eq!(wide.fit((1920, 1080)), (161, 89));
        assert_eq!(wide.fit((100, 100)), (100, 56));
    }

    #[test]
    fn a_padded_stride_and_an_odd_raster_are_read_within_the_planes() {
        let mut resize = Resize::default();
        // 5 by 3 luma with a stride of 8, then 8 bytes of chroma for two lines.
        let bytes: Vec<u8> = (0..48).map(|i| i as u8 % 251).collect();
        for size in [(5, 3), (2, 2), (1, 1), (2, 1), (1, 2), (3, 1), (2, 3)] {
            let mut picture = Vec::new();
            resize
                .prepare(
                    Crop {
                        x: 1,
                        y: 1,
                        width: 3,
                        height: 1,
                    },
                    (5, 3),
                    size,
                )
                .unwrap();
            resize.convert(&bytes, 8, &mut picture, &|| true).unwrap();
            assert_eq!(picture.len(), size.0 as usize * size.1 as usize * 4);
        }
        // A stride too narrow for the chroma line is refused, as is an aperture outside.
        let mut picture = Vec::new();
        resize
            .prepare(
                Crop {
                    width: 4,
                    height: 4,
                    ..APERTURE
                },
                (4, 4),
                (2, 2),
            )
            .unwrap();
        assert!(matches!(
            resize.convert(&BYTES, 3, &mut picture, &|| true),
            Err(PictureError::InvalidRaster)
        ));
        assert!(matches!(
            resize.prepare(
                Crop {
                    x: 2,
                    width: 4,
                    height: 4,
                    ..APERTURE
                },
                (4, 4),
                (2, 2)
            ),
            Err(PictureError::InvalidRaster)
        ));
        assert!(matches!(
            resize.prepare(
                Crop {
                    width: 4,
                    height: 4,
                    ..APERTURE
                },
                (4, 4),
                (0, 2)
            ),
            Err(PictureError::InvalidRaster)
        ));
    }

    #[test]
    fn taps_match_pixel_centres_including_the_averaged_planes() {
        // A deterministic picture that is not flat, so a wrong tap shows.
        let (w, h, stride) = (24u32, 14u32, 26usize);
        let mut bytes = Vec::with_capacity(stride * h as usize * 3 / 2);
        let mut seed = 0x1234_5678u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        for _ in 0..stride * h as usize {
            bytes.push(next());
        }
        for _ in 0..stride * (h / 2) as usize {
            bytes.push(next());
        }
        let crop = Crop {
            x: 3,
            y: 2,
            width: 17,
            height: 9,
        };
        let mut resize = Resize::default();
        for size in [
            (17, 9),
            (9, 5),
            (5, 3),
            (2, 1),
            (17, 5),
            (4, 3),
            (6, 2),
            (1, 1),
        ] {
            let mut picture = Vec::new();
            resize.prepare(crop, (w, h), size).unwrap();
            resize
                .convert(&bytes, stride, &mut picture, &|| true)
                .unwrap();
            let reference = reference(&bytes, stride, (w, h), crop, size);
            for (i, px) in picture.as_chunks::<4>().0.iter().enumerate() {
                let expected = reference[i];
                for channel in 0..3 {
                    assert!(
                        (i32::from(px[channel]) - expected[channel]).abs() <= 3,
                        "{size:?} pixel {i}: {px:?} against {expected:?}"
                    );
                }
                assert_eq!(px[3], 255);
            }
        }
    }

    /// Each `step` by `step` block of a plane averaged into one sample.
    fn average(
        plane: &[u8],
        stride: usize,
        samples: usize,
        lines: usize,
        channels: usize,
        step: (usize, usize),
    ) -> Vec<Vec<f64>> {
        let (sx, sy) = step;
        let at = |line: usize, sample: usize, c: usize| {
            f64::from(plane[line * stride + sample * channels + c])
        };
        (0..lines.div_ceil(sy))
            .map(|y| {
                let bottom = (y * sy + sy - 1).min(lines - 1);
                (0..samples.div_ceil(sx))
                    .flat_map(|x| {
                        let right = (x * sx + sx - 1).min(samples - 1);
                        (0..channels).map(move |c| {
                            (at(y * sy, x * sx, c)
                                + at(y * sy, right, c)
                                + at(bottom, x * sx, c)
                                + at(bottom, right, c))
                                / 4.
                        })
                    })
                    .collect()
            })
            .collect()
    }

    fn bilinear(plane: &[Vec<f64>], x: f64, y: f64, channels: usize, c: usize) -> f64 {
        let width = plane[0].len() / channels;
        let x = x.clamp(0., (width - 1) as f64);
        let y = y.clamp(0., (plane.len() - 1) as f64);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(width - 1), (y0 + 1).min(plane.len() - 1));
        let (fx, fy) = (x - x0 as f64, y - y0 as f64);
        let at = |line: usize, sample: usize| plane[line][sample * channels + c];
        at(y0, x0) * (1. - fx) * (1. - fy)
            + at(y0, x1) * fx * (1. - fy)
            + at(y1, x0) * (1. - fx) * fy
            + at(y1, x1) * fx * fy
    }

    /// The conversion in floating point, written from the definitions rather than the
    /// fixed-point code. Positions are pixel-centre coordinates (the centre of sample 0
    /// is 0): an averaged sample's centre is half a step further in, chroma is level
    /// with the left luma sample and halfway between lines, and an output pixel's centre
    /// is taken in the aperture and clamped to its samples.
    fn reference(
        bytes: &[u8],
        stride: usize,
        raster: (u32, u32),
        crop: Crop,
        size: (u32, u32),
    ) -> Vec<[i32; 3]> {
        let (w, h) = (raster.0 as usize, raster.1 as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let step = (
            usize::from(size.0 <= crop.width / 2) + 1,
            usize::from(size.1 <= crop.height / 2) + 1,
        );
        let luma = average(&bytes[..stride * h], stride, w, h, 1, step);
        let chroma = average(
            &bytes[stride * h..stride * (h + ch)],
            stride,
            cw,
            ch,
            2,
            step,
        );
        let centre = |i: u32, visible: u32, size: u32| {
            ((i as f64 + 0.5) * f64::from(visible) / f64::from(size) - 0.5)
                .clamp(0., f64::from(visible - 1))
        };
        let averaged = |at: f64, step: usize| (at - (step as f64 - 1.) / 2.) / step as f64;
        (0..size.1)
            .flat_map(|j| (0..size.0).map(move |i| (i, j)))
            .map(|(i, j)| {
                let (px, py) = (
                    f64::from(crop.x) + centre(i, crop.width, size.0),
                    f64::from(crop.y) + centre(j, crop.height, size.1),
                );
                let (cx, cy) = (px / 2., (py - 0.5) / 2.);
                let y = bilinear(&luma, averaged(px, step.0), averaged(py, step.1), 1, 0) - 16.;
                let cb = bilinear(&chroma, averaged(cx, step.0), averaged(cy, step.1), 2, 0) - 128.;
                let cr = bilinear(&chroma, averaged(cx, step.0), averaged(cy, step.1), 2, 1) - 128.;
                [
                    1.1644 * y + 2.1124 * cb,
                    1.1644 * y - 0.2132 * cb - 0.5329 * cr,
                    1.1644 * y + 1.7927 * cr,
                ]
                .map(|v| v.round().clamp(0., 255.) as i32)
            })
            .collect()
    }
}
