//! What is drawn round a region while its page is joined: the frame's lines, the plate with
//! the size, and the strip with the small picture of the page. The bar is a
//! [`crate::toolbar::Strip`] in [`Draw::panel_row`], as every other bar.

use mdcap_model::geom::{Pt, Rect};
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::{
    gfx::{Face, Painter, Rect as BoxRect, Rgb, rgb},
    theme::DARK,
};

use super::{Draw, Sprite, scale};

/// The frame on a live desktop, which is neither theme's.
const FRAME: Rgb = rgb(0x56c2d6);
/// The same when the place is lost.
const TROUBLE: Rgb = rgb(0xe0a03a);
/// The space round the small picture in the strip, in logical px.
const PAD: f32 = 4.;

/// The colour of the frame and of what the strip marks.
fn ink(trouble: bool) -> Rgb {
    if trouble { TROUBLE } else { FRAME }
}

/// The small picture of the page and what is marked on it, in its own rows.
pub struct Page<'a> {
    pub width: usize,
    /// XRGB rows from the top.
    pub pixels: &'a [u32],
    /// Where the region is in it now, first row and height. The first may be negative.
    pub place: (i64, i64),
    /// The first row shown.
    pub from: i64,
    /// Marks the last row as the one to come back to.
    pub trouble: bool,
}

impl Draw {
    /// The width the small picture has in a strip this wide.
    pub fn scroll_strip_inside(strip: Rect, dpi: u32) -> i32 {
        (strip.w - 2 * (PAD * scale(dpi)).round() as i32).max(1)
    }

    /// The rows of the small picture a strip this high shows.
    pub fn scroll_strip_rows(strip: Rect, dpi: u32) -> i32 {
        (strip.h - 2 * (PAD * scale(dpi)).round() as i32).max(1)
    }

    /// One line of the frame.
    pub fn scroll_edge(&mut self, edge: Rect, dpi: u32, trouble: bool) -> Option<Sprite> {
        let mut out = Vec::new();
        self.paint_piece(&mut out, edge, edge, dpi, |p, _, r| p.fill(r, ink(trouble)));
        out.pop()
    }

    /// The plate with the size of the page so far. `at` is its left edge and its lower one.
    pub fn scroll_tag(&mut self, bounds: Rect, at: Pt, dpi: u32, text: &str) -> Option<Sprite> {
        let scale = scale(dpi);
        let mut probe = Bitmap::new(1, 1);
        let width =
            Painter::new(&mut probe, &mut self.gfx, scale).measure(Face::Semibold, 12., text);
        let (w, h) = (
            ((width + 18.) * scale).ceil() as i32,
            (mdcap_model::scroll::TAG_H * scale).round() as i32,
        );
        let rect = Rect::new(at.x, at.y - h, w.min(bounds.w), h).clamp_into(bounds);
        let mut out = Vec::new();
        self.paint_piece(&mut out, bounds, rect, dpi, |p, _, r| {
            p.rbox(r, 5., DARK.popup);
            p.text(
                Face::Semibold,
                12.,
                r.x + 9.,
                r.cy(),
                text,
                DARK.text,
                r.w - 10.,
            );
        });
        out.pop()
    }

    /// The strip with the page so far, the region's place in it, and the row to come back to
    /// when the place is lost.
    pub fn scroll_strip(&mut self, strip: Rect, dpi: u32, page: &Page<'_>) -> Option<Sprite> {
        let pad = (PAD * scale(dpi)).round() as i32;
        let room = Self::scroll_strip_rows(strip, dpi) as i64;
        let rows = page.pixels.len().checked_div(page.width).unwrap_or(0) as i64;
        let from = page.from.clamp(0, rows);
        let shown = (rows - from).min(room);
        let mut picture = Bitmap::new(page.width as u32, shown.max(1) as u32);
        let start = from as usize * page.width;
        for (out, pixel) in picture
            .pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&page.pixels[start..start + shown as usize * page.width])
        {
            *out = (pixel | 0xff00_0000).to_le_bytes();
        }
        let mut out = Vec::new();
        self.paint_piece(&mut out, strip, strip, dpi, |p, pal, r| {
            p.frame(r, 8., pal.popup, pal.popup_line);
            if shown > 0 {
                p.blit(&picture, 0, shown as i32, pad, pad);
            }
            let px = p.px();
            // A line in the picture's rows, kept inside the strip.
            let line = |y: i64| r.y + (pad as f32 + (y - from).clamp(0, room) as f32) * px;
            let (left, wide) = (r.x + pad as f32 * px, page.width as f32 * px);
            let (first, last) = (line(page.place.0), line(page.place.0 + page.place.1));
            let colour = ink(page.trouble);
            if last > first && !page.trouble {
                for edge in [
                    BoxRect::new(left, first, wide, 2. * px),
                    BoxRect::new(left, last - 2. * px, wide, 2. * px),
                    BoxRect::new(left, first, 2. * px, last - first),
                    BoxRect::new(left + wide - 2. * px, first, 2. * px, last - first),
                ] {
                    p.fill(edge, FRAME);
                }
            }
            if page.trouble {
                let end = line(rows);
                p.fill(BoxRect::new(left, end - px, wide, 2. * px), colour);
                // Under the line where there is room, else over it.
                let below = end + 16. <= r.bottom();
                let y = if below { end + 9. } else { end - 10. };
                let plate = BoxRect::new(left, y - 7., wide, 14.);
                p.fill(plate, DARK.popup);
                p.text_center(Face::Ui, 10., plate, "joined to here", DARK.text);
            }
        });
        out.pop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(sprite: &Sprite, x: i32, y: i32) -> [u8; 4] {
        let at = (y * sprite.rect.w + x) as usize * 4;
        sprite.bgra[at..at + 4].try_into().unwrap()
    }

    fn bgra(colour: Rgb) -> [u8; 4] {
        [colour[2], colour[1], colour[0], 255]
    }

    #[test]
    fn a_line_of_the_frame_is_solid_and_turns_amber() {
        let mut draw = Draw::new(true);
        let edge = Rect::new(-5, 10, 2, 40);
        for (trouble, colour) in [(false, FRAME), (true, TROUBLE)] {
            let line = draw.scroll_edge(edge, 96, trouble).unwrap();
            assert_eq!(line.rect, edge);
            assert!(
                line.bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == bgra(colour))
            );
        }
        assert!(draw.scroll_edge(Rect::default(), 96, false).is_none());
    }

    #[test]
    fn the_plate_stands_on_its_point_and_stays_on_the_display() {
        let mut draw = Draw::new(false);
        let bounds = Rect::new(0, 0, 600, 400);
        let tag = draw
            .scroll_tag(bounds, Pt::new(40, 100), 96, "400 × 1180")
            .unwrap();
        assert_eq!((tag.rect.x, tag.rect.bottom(), tag.rect.h), (40, 100, 24));
        let longer = draw
            .scroll_tag(bounds, Pt::new(40, 100), 144, "400 × 11800")
            .unwrap();
        assert!(longer.rect.w > tag.rect.w && longer.rect.h == 36);
        let kept = draw
            .scroll_tag(bounds, Pt::new(590, 5), 96, "400 × 1180")
            .unwrap();
        assert_eq!(bounds.intersect(kept.rect), Some(kept.rect));
    }

    #[test]
    fn the_strip_shows_its_part_of_the_page_and_marks_the_place() {
        let mut draw = Draw::new(true);
        let strip = Rect::new(10, 20, 100, 108);
        assert_eq!(Draw::scroll_strip_inside(strip, 96), 92);
        assert_eq!(Draw::scroll_strip_rows(strip, 96), 100);
        // Each row of the page has its own grey.
        let pixels: Vec<u32> = (0..250u32).flat_map(|y| [y * 0x01_0101; 92]).collect();
        let mut page = Page {
            width: 92,
            pixels: &pixels,
            place: (60, 40),
            from: 30,
            trouble: false,
        };
        let shown = draw.scroll_strip(strip, 96, &page).unwrap();
        assert_eq!(shown.rect, strip);
        // Row 30 of the page is the first one inside.
        assert_eq!(pixel(&shown, 50, 4), [30, 30, 30, 255]);
        assert_eq!(pixel(&shown, 50, 4 + 99), [129, 129, 129, 255]);
        // The region's place: rows 60 to 100 of the page.
        for y in [30, 31, 68, 69] {
            assert_eq!(pixel(&shown, 50, 4 + y), bgra(FRAME), "{y}");
        }
        assert_eq!(pixel(&shown, 5, 4 + 50), bgra(FRAME));
        assert_eq!(pixel(&shown, 50, 4 + 50), [80, 80, 80, 255]);

        // Lost: the end of the page is marked, and the place is not known.
        page.from = 190;
        page.trouble = true;
        let shown = draw.scroll_strip(strip, 96, &page).unwrap();
        assert_eq!(pixel(&shown, 50, 4 + 60), bgra(TROUBLE));
        assert_eq!(pixel(&shown, 5, 4 + 30), [220, 220, 220, 255]);
        // An empty page draws an empty strip.
        page.pixels = &[];
        assert!(draw.scroll_strip(strip, 96, &page).is_some());
    }
}
