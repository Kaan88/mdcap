//! A piece the screens of the main window and of the overlay share, drawn from `Painter`
//! primitives.

use mdshared_ui::gfx::{Painter, Path, Rgb};

/// An arrow from one point to another with a filled head.
pub fn arrow(p: &mut Painter, from: (f32, f32), to: (f32, f32), width: f32, c: Rgb) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    let head = width * 4.2;
    let base = (to.0 - ux * head, to.1 - uy * head);
    let shaft = Path::new().move_to(from.0, from.1).line_to(base.0, base.1);
    p.stroke_path(&shaft, width, c, 1.0);
    let half = head * 0.55;
    p.polygon(
        &[
            to,
            (base.0 - uy * half, base.1 + ux * half),
            (base.0 + uy * half, base.1 - ux * half),
        ],
        c,
    );
}
