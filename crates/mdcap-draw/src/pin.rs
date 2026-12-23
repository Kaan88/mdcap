//! A pin's pixels: the picture at its zoom, the thin line round it and, while the pointer is
//! over it, its buttons. The result is one premultiplied bitmap for a layered window, so what
//! the capture cut out (a freeform outline, a window's corners) stays see-through.
//!
//! Scaling averages the area each target pixel covers. That is a smooth reduction, and in an
//! enlargement it keeps the picture's own pixels square and sharp instead of blurring text.

use mdcap_model::{
    geom::Rect,
    pins::{TOOLS, Tool, tools},
};
use mdshared_text::image::Image;
use mdshared_ui::{
    gfx::{Face, Rect as BoxRect, Rgb},
    glyph,
};

use crate::{Draw, Sprite, scale};

/// The frame's light line, the same in both themes because it lies on whatever is below.
const LINE: Rgb = [0xff, 0xff, 0xff];
/// The frame's line while the pointer is over the pin.
const OVER: Rgb = [0x56, 0xc2, 0xd6];
/// The dark line outside it, black at this strength of 255.
const HALO: u8 = 97;
/// The gaps of the dashed line, black at this strength of 255.
const GAPS: u8 = 115;
/// The dark plate the buttons and words lie on, and its lighter form under the pointer.
const PLATE: Rgb = [0x11, 0x12, 0x14];
const PLATE_OVER: Rgb = [0x3a, 0x3e, 0x45];
const INK: Rgb = [0xff, 0xff, 0xff];

/// How a pin looks right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinLook {
    /// The picture and a hairline.
    Rest,
    /// The pointer is over it: an accent line, the buttons, and the zoom when it is not 100 %.
    Over {
        /// The button under the pointer.
        tool: Option<Tool>,
        /// The zoom in percent.
        zoom: u16,
    },
    /// The mouse passes through: a dashed line and a lock.
    Through,
}

/// How far the frame reaches beyond the picture on every side, in device pixels.
pub fn pin_margin(dpi: u32) -> i32 {
    2 * line_width(dpi)
}

fn line_width(dpi: u32) -> i32 {
    (scale(dpi).round() as i32).max(1)
}

/// Gives the picture at `w` by `h` to `out` row by row, as premultiplied BGRA. A whole second
/// copy of a pinned screen would be large for the moment it is needed.
fn scaled(picture: &Image, w: usize, h: usize, mut out: impl FnMut(usize, &[[u8; 4]])) {
    let (sw, sh) = (picture.width as usize, picture.height as usize);
    let source = picture.rgba.as_chunks::<4>().0;
    let premultiplied = |[r, g, b, a]: [u8; 4]| {
        let by = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
        [by(b), by(g), by(r), a]
    };
    let mut target = vec![[0u8; 4]; w];
    if (sw, sh) == (w, h) {
        for (y, line) in source.chunks_exact(sw).enumerate() {
            for (to, &from) in target.iter_mut().zip(line) {
                *to = premultiplied(from);
            }
            out(y, &target);
        }
        return;
    }
    let (across, down) = (Taps::new(sw, w), Taps::new(sh, h));
    // One source row scaled across, kept because the next target row often needs it again.
    let mut row = vec![0u32; w * 4];
    let mut held = usize::MAX;
    let mut sums = vec![0u32; w * 4];
    for y in 0..h {
        sums.fill(0);
        for (sy, weight) in down.of(y) {
            if held != sy {
                let line = &source[sy * sw..(sy + 1) * sw];
                for (x, cell) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let mut sum = [0u32; 4];
                    for (sx, weight) in across.of(x) {
                        for (sum, c) in sum.iter_mut().zip(premultiplied(line[sx])) {
                            *sum += u32::from(c) * weight;
                        }
                    }
                    // 8 bits of colour times ONE, kept to 16 bits for the second pass.
                    *cell = sum.map(|c| c >> (SHIFT - 8));
                }
                held = sy;
            }
            for (sum, c) in sums.iter_mut().zip(&row) {
                *sum += c * weight;
            }
        }
        let half = 1 << (SHIFT + 7);
        for (to, sums) in target.iter_mut().zip(sums.as_chunks::<4>().0) {
            *to = sums.map(|sum| ((sum + half) >> (SHIFT + 8)) as u8);
        }
        out(y, &target);
    }
}

const SHIFT: u32 = 14;
const ONE: u32 = 1 << SHIFT;

/// Which source pixels each target pixel covers along one side, and how much of each.
struct Taps {
    first: Vec<(usize, usize)>,
    weights: Vec<u32>,
}

impl Taps {
    fn new(source: usize, target: usize) -> Self {
        let mut taps = Self {
            first: Vec::with_capacity(target + 1),
            weights: Vec::new(),
        };
        // In units of 1 / target of a source pixel: a source pixel is `target` long, a
        // target pixel `source`.
        for i in 0..target {
            let (from, to) = (i * source, (i + 1) * source);
            let start = from / target;
            taps.first.push((start, taps.weights.len()));
            let mut left = ONE;
            for s in start..to.div_ceil(target) {
                let covered = to.min((s + 1) * target) - from.max(s * target);
                let weight = if (s + 1) * target >= to {
                    // The last takes what is left, so the weights always add up.
                    left
                } else {
                    (covered * ONE as usize / source) as u32
                };
                left -= weight;
                taps.weights.push(weight);
            }
        }
        taps.first.push((source, taps.weights.len()));
        taps
    }

    fn of(&self, i: usize) -> impl Iterator<Item = (usize, u32)> + '_ {
        let (start, from) = self.first[i];
        let to = self.first[i + 1].1;
        self.weights[from..to]
            .iter()
            .enumerate()
            .map(move |(n, &weight)| (start + n, weight))
    }
}

/// Premultiplied BGRA of a colour at an alpha.
fn ink([r, g, b]: Rgb, a: u8) -> [u8; 4] {
    let by = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
    [by(b), by(g), by(r), a]
}

/// Lays a sprite whose rectangle is in the bitmap's pixels over the bitmap.
fn lay(bgra: &mut [u8], width: i32, sprite: &Sprite) {
    let r = sprite.rect;
    for y in 0..r.h {
        let from = (y * r.w) as usize * 4;
        let to = ((r.y + y) * width + r.x) as usize * 4;
        let length = r.w as usize * 4;
        for (under, over) in bgra[to..to + length]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(sprite.bgra[from..from + length].as_chunks::<4>().0)
        {
            let rest = 255 - u32::from(over[3]);
            for (under, over) in under.iter_mut().zip(over) {
                *under = (u32::from(*over) + (u32::from(*under) * rest + 127) / 255).min(255) as u8;
            }
        }
    }
}

/// The picture and its frame, without anything that needs a font: `w + 2 m` by `h + 2 m`
/// pixels, where m is [`pin_margin`].
pub fn pin_picture(picture: &Image, w: i32, h: i32, dpi: u32, look: PinLook) -> Sprite {
    let (w, h) = (w.max(1), h.max(1));
    let line = line_width(dpi);
    let m = pin_margin(dpi);
    let (full_w, full_h) = (w + 2 * m, h + 2 * m);
    let mut bgra = vec![0u8; full_w as usize * full_h as usize * 4];
    scaled(picture, w as usize, h as usize, |y, row| {
        let from = ((y as i32 + m) * full_w + m) as usize;
        bgra.as_chunks_mut::<4>().0[from..from + row.len()].copy_from_slice(row);
    });
    let halo = ink([0; 3], HALO);
    for (y, out) in bgra.chunks_exact_mut(full_w as usize * 4).enumerate() {
        let y = y as i32;
        let across = out.as_chunks_mut::<4>().0;
        let inside = (m..m + h).contains(&y);
        let mut edge = |x: i32| {
            // How deep the point is in the frame: the halo is outside, the line inside it.
            let deep = x.min(y).min(full_w - 1 - x).min(full_h - 1 - y);
            across[x as usize] = if deep < line {
                halo
            } else {
                match look {
                    PinLook::Rest => ink(LINE, 255),
                    PinLook::Over { .. } => ink(OVER, 255),
                    // Six on and five off, along whichever side it is.
                    PinLook::Through if (x + y) / line % 11 < 6 => ink(LINE, 255),
                    PinLook::Through => ink([0; 3], GAPS),
                }
            };
        };
        if inside {
            (0..m).chain(m + w..full_w).for_each(&mut edge);
        } else {
            (0..full_w).for_each(&mut edge);
        }
    }
    Sprite {
        rect: Rect::new(0, 0, full_w, full_h),
        bgra,
    }
}

impl Draw {
    /// Lays what this look has on the picture (buttons, the zoom, a lock) over a bitmap that
    /// [`pin_picture`] made with the same dpi and look. Quick at any size, unlike that.
    pub fn pin_marks(&mut self, sprite: &mut Sprite, dpi: u32, look: PinLook) {
        let m = pin_margin(dpi);
        let (w, h) = (sprite.rect.w - 2 * m, sprite.rect.h - 2 * m);
        let area = Rect::new(m, m, w, h);
        let px = |v: f32| (v * scale(dpi)).round() as i32;
        match look {
            PinLook::Rest => {}
            PinLook::Over { tool, zoom } => {
                if let Some(places) = tools(w, h, dpi) {
                    for (at, item) in places.into_iter().zip(TOOLS) {
                        let (icon, plate) = (
                            match item {
                                Tool::Copy => glyph::COPY,
                                Tool::Through => glyph::LOCK,
                                Tool::More => glyph::MORE,
                                Tool::Close => glyph::CLOSE,
                            },
                            if tool == Some(item) {
                                PLATE_OVER
                            } else {
                                PLATE
                            },
                        );
                        self.pin_plate(sprite, area, at.translate(m, m), dpi, plate, icon);
                    }
                }
                if zoom != 100 {
                    let text = format!("{zoom} %");
                    let width = px(12. * 4.2 + 14.);
                    let at = Rect::new(m + px(6.), m + h - px(30.), width, px(24.));
                    self.pin_words(sprite, area, at, dpi, &text);
                }
            }
            PinLook::Through => {
                let side = px(24.);
                let at = Rect::new(m + w - px(6.) - side, m + px(6.), side, side);
                self.pin_plate(sprite, area, at, dpi, PLATE, glyph::LOCK);
            }
        }
    }

    fn pin_plate(
        &mut self,
        sprite: &mut Sprite,
        area: Rect,
        at: Rect,
        dpi: u32,
        plate: Rgb,
        icon: &str,
    ) {
        self.pin_piece(sprite, area, at, dpi, |p, r| {
            p.rbox_a(r, 6., plate, 0.92);
            p.icon(icon, 14., r.cx(), r.cy(), INK);
        });
    }

    fn pin_words(&mut self, sprite: &mut Sprite, area: Rect, at: Rect, dpi: u32, text: &str) {
        self.pin_piece(sprite, area, at, dpi, |p, r| {
            p.rbox_a(r, 5., PLATE, 0.92);
            p.text_center(Face::Ui, 12., r, text, INK);
        });
    }

    /// Draws a piece that fits the picture whole, or leaves it out.
    fn pin_piece(
        &mut self,
        sprite: &mut Sprite,
        area: Rect,
        at: Rect,
        dpi: u32,
        draw: impl Fn(&mut mdshared_ui::gfx::Painter<'_>, BoxRect),
    ) {
        if area.intersect(at) != Some(at) {
            return;
        }
        let mut out = Vec::new();
        self.paint_piece(&mut out, area, at, dpi, |p, _, r| draw(p, r));
        for piece in &out {
            lay(&mut sprite.bgra, sprite.rect.w, piece);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pin's whole bitmap.
    fn whole(draw: &mut Draw, source: &Image, (w, h): (i32, i32), look: PinLook) -> Sprite {
        let mut sprite = pin_picture(source, w, h, 96, look);
        draw.pin_marks(&mut sprite, 96, look);
        sprite
    }

    fn picture(w: u32, h: u32, paint: impl Fn(u32, u32) -> [u8; 4]) -> Image {
        let rgba = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .flat_map(|(x, y)| paint(x, y))
            .collect();
        Image::new(w, h, rgba).unwrap()
    }

    fn at(sprite: &Sprite, x: i32, y: i32) -> [u8; 4] {
        let i = (y * sprite.rect.w + x) as usize * 4;
        sprite.bgra[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn at_its_own_size_the_picture_is_exact_inside_a_two_line_frame() {
        let source = picture(5, 4, |x, y| [x as u8 * 50, y as u8 * 60, 7, 255]);
        let pin = pin_picture(&source, 5, 4, 96, PinLook::Rest);
        let m = pin_margin(96);
        assert_eq!((m, pin.rect), (2, Rect::new(0, 0, 9, 8)));
        for (x, y) in [(0, 0), (4, 3), (2, 1)] {
            assert_eq!(at(&pin, x + m, y + m), [7, y as u8 * 60, x as u8 * 50, 255]);
        }
        // Dark outside, light inside it, and both on every side.
        for (x, y) in [(0, 4), (8, 4), (4, 0), (4, 7), (0, 0)] {
            assert_eq!(at(&pin, x, y), [0, 0, 0, HALO]);
        }
        for (x, y) in [(1, 4), (7, 4), (4, 1), (4, 6), (1, 1)] {
            assert_eq!(at(&pin, x, y), [255; 4]);
        }
        assert_eq!(pin_margin(192), 4);
        let over = pin_picture(
            &source,
            5,
            4,
            96,
            PinLook::Over {
                tool: None,
                zoom: 100,
            },
        );
        assert_eq!(at(&over, 1, 4), [0xd6, 0xc2, 0x56, 255]);
        let through = pin_picture(&source, 5, 4, 96, PinLook::Through);
        assert_eq!(at(&through, 1, 1), [255; 4]);
        assert_eq!(at(&through, 7, 1), [0, 0, 0, GAPS]);
    }

    #[test]
    fn what_a_capture_cut_out_stays_see_through_at_every_size() {
        // The right half is cut away; its hidden colour must not come back at the edge.
        let source = picture(8, 8, |x, _| {
            if x < 4 {
                [200, 0, 0, 255]
            } else {
                [0, 255, 0, 0]
            }
        });
        for size in [2, 4, 8, 12, 24] {
            let pin = pin_picture(&source, size, size, 96, PinLook::Rest);
            for y in 0..size {
                for x in 0..size {
                    let [b, g, r, a] = at(&pin, x + 2, y + 2);
                    assert_eq!((b, g), (0, 0), "{size}: {x},{y}");
                    assert!(r <= a);
                    if x >= size / 2 {
                        assert_eq!(a, 0);
                    } else {
                        assert_eq!((r, a), (200, 255));
                    }
                }
            }
        }
    }

    /// The whole scaled picture.
    fn all(picture: &Image, w: usize, h: usize) -> Vec<u8> {
        let mut pixels = Vec::new();
        scaled(picture, w, h, |y, row| {
            assert_eq!(pixels.len(), y * w * 4);
            pixels.extend_from_slice(row.as_flattened());
        });
        pixels
    }

    #[test]
    fn scaling_averages_down_and_keeps_pixels_square_up() {
        let checks = picture(4, 4, |x, y| {
            if (x + y) % 2 == 0 {
                [255; 4]
            } else {
                [0, 0, 0, 255]
            }
        });
        for pixel in all(&checks, 2, 2).as_chunks::<4>().0 {
            assert!(pixel[..3].iter().all(|c| (127..=128).contains(c)));
            assert_eq!(pixel[3], 255);
        }
        let up = all(&checks, 12, 12);
        for y in 0..12 {
            for x in 0..12 {
                let white = (x / 3 + y / 3) % 2 == 0;
                assert_eq!(up[(y * 12 + x) * 4], if white { 255 } else { 0 });
            }
        }
        // Uneven sizes lose no light: a flat colour stays exactly that colour.
        let flat = picture(7, 5, |_, _| [90, 130, 251, 255]);
        for (w, h) in [(1, 1), (3, 4), (9, 11), (50, 3)] {
            let out = all(&flat, w, h);
            assert_eq!(out.len(), w * h * 4);
            for pixel in out.as_chunks::<4>().0 {
                assert_eq!(pixel, &[251, 130, 90, 255], "{w}x{h}");
            }
        }
    }

    #[test]
    fn the_buttons_and_words_show_only_where_they_belong() {
        let source = picture(200, 120, |_, _| [128, 128, 128, 255]);
        let mut draw = Draw::new(true);
        let m = pin_margin(96);
        let rest = whole(&mut draw, &source, (200, 120), PinLook::Rest);
        let over = |tool, zoom| PinLook::Over { tool, zoom };
        let shown = whole(&mut draw, &source, (200, 120), over(None, 100));
        let places = tools(200, 120, 96).unwrap();
        for r in places {
            let (x, y) = (r.x + m + 3, r.y + m + 13);
            assert_eq!(at(&rest, x, y), [128, 128, 128, 255]);
            assert!(at(&shown, x, y)[0] < 60, "a plate lies under each button");
        }
        // The one under the pointer is lighter, and only that one.
        let hot = whole(&mut draw, &source, (200, 120), over(Some(Tool::Close), 100));
        let plate =
            |sprite: &Sprite, i: usize| at(sprite, places[i].x + m + 3, places[i].y + m + 13);
        assert!(plate(&hot, 3)[0] > plate(&shown, 3)[0]);
        assert_eq!(plate(&hot, 0), plate(&shown, 0));
        // The zoom is written only when there is one.
        let (x, y) = (m + 9, m + 120 - 18);
        assert_eq!(at(&shown, x, y), [128, 128, 128, 255]);
        let zoomed = whole(&mut draw, &source, (200, 120), over(None, 125));
        assert!(at(&zoomed, x, y)[0] < 60);
        // The lock shows on one the mouse passes through, and nothing on one too small.
        let locked = whole(&mut draw, &source, (200, 120), PinLook::Through);
        assert!(at(&locked, m + 200 - 27, m + 18)[0] < 60);
        let small = whole(&mut draw, &source, (20, 12), PinLook::Through);
        assert!(small.bgra == pin_picture(&source, 20, 12, 96, PinLook::Through).bgra);
        // The picture stays opaque under all of it.
        assert!((m..m + 200).all(|x| at(&shown, x, m + 18)[3] == 255));
    }
}
