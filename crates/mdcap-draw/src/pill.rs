//! The countdown pill of a delayed capture: a ring that empties, the seconds left, and how to
//! stop it.

use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, soft_bounds};

use crate::look::PLATE_SOFT;
use crate::marks::{NOTICE_SHADE, plate_ground};

const HEIGHT: f32 = 40.;
const MARGIN: f32 = 16.;
const PAD: f32 = 14.;
const RING: f32 = 12.;
const TEXT: f32 = 13.;
pub const NOTE: &str = "Esc cancels";

/// The pill laid out.
#[derive(Clone, Debug, PartialEq)]
pub struct Pill {
    pub rect: Rect,
    label: String,
    label_w: f32,
    note_x: f32,
    /// How much of the delay is left, 1 to 0.
    left: f32,
}

impl Pill {
    /// The pill of a delay of which `seconds` are left, at the upper right of `work`, a
    /// display's work area: away from the taskbar, where the menus and flyouts a delay is mostly
    /// used for open.
    pub fn place(
        seconds: u32,
        left: f32,
        work: Rect,
        mut measure: impl FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let time = mdcap_model::delay::text(seconds);
        let unit = if seconds < 60 { " s" } else { "" };
        let label = format!("Screenshot in {time}{unit}");
        // Room for the widest digits, so the pill keeps its size while it counts.
        let digits = |c: char| if c.is_ascii_digit() { '0' } else { c };
        let widest: String = label.chars().map(digits).collect();
        let label_w = measure(Face::Semibold, TEXT, &label)
            .max(measure(Face::Semibold, TEXT, &widest))
            .ceil();
        let note_x = PAD + 2. * RING + 10. + label_w + 10.;
        let w = (note_x + measure(Face::Ui, TEXT, NOTE) + 16.).ceil();
        let x = (work.right() - MARGIN - w).max(work.x);
        Self {
            rect: Rect::new(x.round(), (work.y + MARGIN).round(), w, HEIGHT),
            label,
            label_w,
            note_x,
            left: left.clamp(0., 1.),
        }
    }

    pub fn bounds(&self) -> Rect {
        soft_bounds(self.rect.inset(-1.), &NOTICE_SHADE)
    }

    /// Draws it; `mark` is the ring's colour, the frame's own.
    pub fn draw(&self, p: &mut Painter, mark: Rgb) {
        let r = self.rect;
        p.soft_shadow(r, HEIGHT / 2., &NOTICE_SHADE, 1.);
        plate_ground(p, r, HEIGHT / 2.);
        let (x, cy) = (r.x + PAD + RING, r.cy());
        p.ring(x, cy, RING - 1.25, 2.5, [255; 3], 0.16);
        if self.left > 0. {
            p.arc(x, cy, RING - 1.25, 2.5, 0., self.left, mark, 1.);
        }
        let words = x + RING + 10.;
        p.text(
            Face::Semibold,
            TEXT,
            words,
            cy,
            &self.label,
            [255; 3],
            self.label_w + 2.,
        );
        let note = r.x + self.note_x;
        p.text(Face::Ui, TEXT, note, cy, NOTE, PLATE_SOFT, r.right() - note);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(_: Face, size: f32, s: &str) -> f32 {
        // Digits of several widths, as in a proportional face.
        let one = |c: char| match c {
            '1' => 0.3,
            '0' => 0.6,
            _ => 0.5,
        };
        s.chars().map(one).sum::<f32>() * size
    }

    #[test]
    fn the_pill_sits_at_the_upper_right_of_the_work_area() {
        let work = Rect::new(-1920., 40., 1920., 1000.);
        let pill = Pill::place(3, 0.5, work, measure).rect;
        assert_eq!(work.right() - pill.right(), 16.);
        assert_eq!(pill.y - work.y, 16.);
        assert!(pill.w > 150. && pill.h == HEIGHT);
    }

    #[test]
    fn the_pill_keeps_its_place_while_it_counts() {
        let work = Rect::new(0., 0., 800., 600.);
        let first = Pill::place(9, 1., work, measure).rect;
        for n in [8, 5, 1] {
            assert_eq!(Pill::place(n, 0.3, work, measure).rect, first, "{n}");
        }
        // On a place too small for it, it starts at the edge.
        let small = Rect::new(0., 0., 60., 30.);
        assert_eq!(Pill::place(3, 1., small, measure).rect.x, 0.);
    }
}
