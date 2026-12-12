//! Annotations: the objects drawn on a screenshot, their history, and their text form.
//!
//! The same model serves the overlay and the main window's editor (DESIGN.md, Annotating):
//!
//! - [`object`]: what each tool leaves behind, in the picture's own pixels, with its geometry
//!   (bounds, hit testing, handles, moving, recolouring).
//! - [`doc`]: a capture's objects and crop with undo and redo; a drag is one step.
//! - [`draft`]: drawing a new object from a press, a drag and a release.
//! - [`tool`]: the tools, their keys, the options each remembers and the recent colours.
//! - [`smooth`]: smoothing a freehand stroke.
//! - [`format`]: the text form kept in `objects.txt`.
//!
//! Drawing them, and burning redactions into what leaves the tool, is `mdcap-draw`'s.

pub mod doc;
pub mod draft;
pub mod format;
pub mod object;
pub mod smooth;
pub mod tool;

use object::{Colour, Frame, P};

/// The label of a measured distance: its length in pixels and its angle in degrees, counted
/// anticlockwise from pointing right as on a protractor (the picture's y runs down), from
/// -179 to 180. A zero length has no angle.
pub fn distance_label(from: P, to: P) -> String {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let len = dx.hypot(dy);
    if len < 0.5 {
        return String::from("0 px");
    }
    let mut angle = (-dy).atan2(dx).to_degrees().round() as i32;
    if angle == -180 {
        angle = 180;
    }
    format!("{} px · {angle}°", len.round() as i64)
}

/// The label of a measured rectangle: its whole-pixel width and height.
pub fn area_label(frame: Frame) -> String {
    format!("{} × {}", frame.w.round() as i64, frame.h.round() as i64)
}

/// The colour of one pixel of a picture held as straight RGBA, top down, `width` pixels a row;
/// `None` outside it or for a buffer too short.
pub fn pick(rgba: &[u8], width: u32, height: u32, at: P) -> Option<Colour> {
    if !(at.x >= 0.0 && at.y >= 0.0) {
        return None;
    }
    let (x, y) = (at.x.floor() as u64, at.y.floor() as u64);
    if x >= u64::from(width) || y >= u64::from(height) {
        return None;
    }
    let i = usize::try_from((y * u64::from(width) + x) * 4).ok()?;
    let px = rgba.get(i..i + 4)?;
    Some(Colour {
        r: px[0],
        g: px[1],
        b: px[2],
        a: px[3],
    })
}

/// The colour as the colour picker copies it: `#RRGGBB`, upper case as the loupe shows it.
pub fn picked_text(c: Colour) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_labels_read_like_a_protractor() {
        let o = P::new(10.0, 10.0);
        assert_eq!(distance_label(o, P::new(110.0, 10.0)), "100 px · 0°");
        assert_eq!(distance_label(o, P::new(10.0, -90.0)), "100 px · 90°");
        assert_eq!(distance_label(o, P::new(-90.0, 10.0)), "100 px · 180°");
        assert_eq!(distance_label(o, P::new(10.0, 110.0)), "100 px · -90°");
        assert_eq!(distance_label(o, P::new(13.0, 6.0)), "5 px · 53°");
        assert_eq!(distance_label(o, o), "0 px");
    }

    #[test]
    fn area_labels_round_to_whole_pixels() {
        assert_eq!(area_label(Frame::new(0.0, 0.0, 812.4, 459.6)), "812 × 460");
    }

    #[test]
    fn the_picker_reads_one_pixel_and_refuses_outside() {
        let mut rgba = vec![0u8; 3 * 2 * 4];
        rgba[(3 + 2) * 4..][..4].copy_from_slice(&[1, 2, 3, 4]);
        let c = pick(&rgba, 3, 2, P::new(2.9, 1.2)).unwrap();
        assert_eq!(
            c,
            Colour {
                r: 1,
                g: 2,
                b: 3,
                a: 4
            }
        );
        assert_eq!(picked_text(Colour::rgb(0x0a0bfc)), "#0A0BFC");
        for at in [
            P::new(3.0, 0.0),
            P::new(0.0, 2.0),
            P::new(-0.5, 0.0),
            P::new(f32::NAN, 0.0),
        ] {
            assert_eq!(pick(&rgba, 3, 2, at), None, "{at:?}");
        }
        assert_eq!(pick(&rgba[..8], 3, 2, P::new(2.0, 1.0)), None);
    }
}
