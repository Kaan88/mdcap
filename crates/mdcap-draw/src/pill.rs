//! The countdown pill of a delayed capture: the seconds left and how to stop it.

use mdcap_model::geom::Rect;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Face, Painter};

use super::{Draw, Sprite, scale};

const HEIGHT: f32 = 44.;
const MARGIN: f32 = 16.;
const NUMBER: f32 = 22.;
const NOTE: f32 = 12.;

impl Draw {
    /// Paints the pill at the upper right of `area`, a display's work area: away from the
    /// taskbar, where the menus and flyouts a delay is mostly used for open. Its width follows
    /// the text.
    pub fn delay_pill(&mut self, area: Rect, dpi: u32, number: &str, note: &str) -> Option<Sprite> {
        let scale = scale(dpi);
        let mut probe = Bitmap::new(1, 1);
        let mut measure = Painter::new(&mut probe, &mut self.gfx, scale);
        // Room for the widest digits, so the pill keeps its size while it counts.
        let digits: String = number
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        let number_w = measure
            .measure(Face::Semibold, NUMBER, &digits)
            .max(measure.measure(Face::Semibold, NUMBER, number));
        let note_w = measure.measure(Face::Ui, NOTE, note);
        let px = |v: f32| (v * scale).round() as i32;
        let (w, h) = (px(16. + number_w + 12. + note_w + 16.), px(HEIGHT));
        let margin = px(MARGIN);
        let rect = Rect::new(area.right() - w - margin, area.y + margin, w, h).clamp_into(area);
        let mut out = Vec::new();
        self.paint_piece(&mut out, area, rect, dpi, |p, pal, r| {
            p.frame(r, r.h / 2., pal.popup, pal.popup_line);
            let slot = r.x + 16.;
            let own = p.measure(Face::Semibold, NUMBER, number);
            p.text(
                Face::Semibold,
                NUMBER,
                slot + (number_w - own) / 2.,
                r.cy(),
                number,
                pal.text,
                number_w + 2.,
            );
            p.text(
                Face::Ui,
                NOTE,
                slot + number_w + 12.,
                r.cy(),
                note,
                pal.muted,
                note_w + 2.,
            );
        });
        out.pop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pill_sits_at_the_upper_right_of_the_work_area_and_scales() {
        let area = Rect::new(-1920, 40, 1920, 1000);
        let mut draw = Draw::new(true);
        let mut widths = Vec::new();
        for dpi in [96, 144] {
            let pill = draw.delay_pill(area, dpi, "5", "Esc cancels").unwrap();
            assert_eq!(area.intersect(pill.rect), Some(pill.rect));
            assert_eq!(area.right() - pill.rect.right(), pill.rect.y - area.y);
            assert_eq!(
                pill.bgra.len(),
                pill.rect.w as usize * pill.rect.h as usize * 4
            );
            // See-through outside the rounded ends, painted in the middle.
            assert_eq!(pill.bgra[3], 0);
            let middle = pill.bgra.len() / 2 + pill.rect.w as usize * 2;
            assert_ne!(pill.bgra[middle / 4 * 4 + 3], 0);
            widths.push(pill.rect.w);
        }
        assert!(widths[1] > widths[0]);
    }

    #[test]
    fn the_pill_keeps_its_place_while_it_counts() {
        let area = Rect::new(0, 0, 800, 600);
        let mut draw = Draw::new(false);
        let at = |draw: &mut Draw, n: &str| draw.delay_pill(area, 96, n, "Esc").unwrap().rect;
        let first = at(&mut draw, "9");
        for n in ["8", "5", "1"] {
            assert_eq!(at(&mut draw, n), first, "{n}");
        }
        assert!(draw.delay_pill(Rect::default(), 96, "3", "Esc").is_none());
    }
}
