//! What the main window and the overlay share of the look (`docs/ui-design.md` and
//! `docs/ui-design-overlay.md`, "Foundations"): the few colours the palette has no field for, the
//! radii, the floating panel and the state of a cell in it. Everything else is the palette's own
//! (`pal.accent`, `pal.popup`, `pal.hover`).

use mdshared_ui::gfx::{Painter, Path, Rect, Rgb, Shade, mix, rgb, soft_bounds};
use mdshared_ui::platform;
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use mdshared_ui::tokens::{self, HIGH_CONTRAST_DARK, HIGH_CONTRAST_LIGHT, Tokens};

/// The accent is the logo's teal, a step deeper on light so that it reads as text there, and the
/// same hue lifted on dark. Both pass [`tokens::accented`] unchanged.
pub const ACCENT_LIGHT: Rgb = rgb(0x136F84);
pub const ACCENT_DARK: Rgb = FRAME;

/// Recording, and the default annotation colour.
pub const RED: Rgb = rgb(0xE5484D);
/// A star, and a frame that lost its place.
pub const AMBER: Rgb = rgb(0xF2A31B);
/// The frame round what a screenshot takes: the accent's light step, in both themes, since the
/// ground under it is the desktop and not the theme's. Under high contrast the caller gives the
/// marks the system's highlight instead.
pub const FRAME: Rgb = rgb(0x56C2D6);
/// The ground of a tag, a notice and the loupe.
pub const PLATE: Rgb = rgb(0x111214);
/// The second words on a plate.
pub const PLATE_SOFT: Rgb = rgb(0xB9BEC6);

/// The corner radii of an option's cell, a tool's cell, a card or flyout, and the dock.
pub const R_OPTION: f32 = 6.;
pub const R_CELL: f32 = 7.;
pub const R_CARD: f32 = 8.;
pub const R_DOCK: f32 = 10.;

/// The toolkit's light or dark palette with mdcap's accent.
pub fn palette(dark: bool) -> Palette {
    if dark {
        tokens::accented(&DARK, ACCENT_DARK)
    } else {
        tokens::accented(&LIGHT, ACCENT_LIGHT)
    }
}

/// The palette for the system's state: under high contrast the contrast theme's own colours,
/// accent included.
pub fn system_palette(dark: bool, high_contrast: bool) -> Palette {
    if !high_contrast {
        return palette(dark);
    }
    let colors = platform::system_contrast_colors();
    Tokens::high_contrast_with(colors.as_ref(), dark).palette
}

/// Whether `pal` is a high-contrast one: `flag` for the system's own theme, or one of the
/// toolkit's two.
pub fn high_contrast(pal: &Palette, flag: bool) -> bool {
    flag || *pal == HIGH_CONTRAST_LIGHT || *pal == HIGH_CONTRAST_DARK
}

/// The fill of something chosen that lies on `ground`.
pub fn tint(pal: &Palette, ground: Rgb) -> Rgb {
    mix(ground, pal.accent, if pal.dark { 0.24 } else { 0.14 })
}

/// What a floating panel lies on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    /// The main window's stage: a known colour, so a quiet edge is enough.
    Stage,
    /// The desktop: anything, so the edge and the shadow are stronger.
    Desktop,
}

impl Ground {
    fn shades(self) -> [Shade; 2] {
        match self {
            Self::Stage => [Shade::new(0., 6., 18., 0.42), Shade::new(0., 1., 3., 0.30)],
            Self::Desktop => [Shade::new(0., 8., 24., 0.42), Shade::new(0., 1., 3., 0.34)],
        }
    }
}

/// A floating panel: the popup's colours, an edge and a soft shadow; under high contrast an
/// edge and no shadow.
pub fn panel(p: &mut Painter, pal: &Palette, r: Rect, radius: f32, ground: Ground, contrast: bool) {
    if high_contrast(pal, contrast) {
        p.frame(r, radius, pal.popup, pal.popup_line);
        return;
    }
    let k = match (ground, pal.dark) {
        (Ground::Stage, false) => 0.42,
        (Ground::Stage, true) => 0.9,
        (Ground::Desktop, false) => 0.6,
        (Ground::Desktop, true) => 1.,
    };
    p.soft_shadow(r, radius, &ground.shades(), k);
    match ground {
        Ground::Stage => p.frame(r, radius, pal.popup, pal.popup_line),
        Ground::Desktop => {
            let edge = if pal.dark {
                rgb(0x4A4D55)
            } else {
                rgb(0xB9BFC9)
            };
            let t = whole(p, 1.);
            p.rbox(r.inset(-t), radius + t, edge);
            p.rbox(r, radius, pal.popup);
        }
    }
}

/// Everything [`panel`] can touch round `r`.
pub fn panel_bounds(r: Rect, ground: Ground) -> Rect {
    soft_bounds(r.inset(-1.), &ground.shades())
}

/// How a cell of a panel stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cell {
    #[default]
    Rest,
    Hover,
    /// Held down, or what it opened is open.
    Pressed,
    /// Chosen.
    On,
    /// Chosen in a recording.
    Red,
    /// It cannot be used: a faint icon and no box.
    Off,
}

/// Draws the ground of a cell and answers the ink of what stands on it.
pub fn cell(
    p: &mut Painter,
    pal: &Palette,
    r: Rect,
    radius: f32,
    state: Cell,
    contrast: bool,
) -> Rgb {
    match state {
        Cell::Rest => pal.text,
        Cell::Off => pal.faint,
        Cell::Hover => {
            p.rbox(r, radius, pal.hover);
            pal.text
        }
        Cell::Pressed => {
            p.rbox(r, radius, pal.press);
            pal.text
        }
        // A contrast theme says "chosen" with its highlight pair, not with a tint.
        Cell::On | Cell::Red if high_contrast(pal, contrast) => {
            p.rbox(r, radius, pal.accent);
            pal.on_accent
        }
        Cell::On => {
            p.rbox(r, radius, tint(pal, pal.popup));
            pal.accent
        }
        Cell::Red => {
            let (part, ink) = if pal.dark {
                (0.26, rgb(0xFF8589))
            } else {
                (0.14, rgb(0xCE2C31))
            };
            p.rbox(r, radius, mix(pal.popup, RED, part));
            ink
        }
    }
}

/// The line between two groups of a panel, one device pixel wide.
pub fn divider(p: &mut Painter, pal: &Palette, x: f32, y: f32, h: f32) {
    let w = p.px();
    p.fill(Rect::new(x, y, w, h), pal.popup_line);
}

/// The keyboard's place on a cell: a ring 2 wide inside it.
pub fn focus_ring(p: &mut Painter, r: Rect, radius: f32, c: Rgb) {
    let r = r.inset(1.);
    let k = (radius - 1.).clamp(0., r.w.min(r.h) / 2.);
    let path = Path::new()
        .move_to(r.x + k, r.y)
        .line_to(r.right() - k, r.y)
        .quad_to(r.right(), r.y, r.right(), r.y + k)
        .line_to(r.right(), r.bottom() - k)
        .quad_to(r.right(), r.bottom(), r.right() - k, r.bottom())
        .line_to(r.x + k, r.bottom())
        .quad_to(r.x, r.bottom(), r.x, r.bottom() - k)
        .line_to(r.x, r.y + k)
        .quad_to(r.x, r.y, r.x + k, r.y)
        .close();
    p.stroke_path(&path, 2., c, 1.);
}

pub(crate) fn dot(p: &mut Painter, x: f32, y: f32, radius: f32, c: Rgb) {
    p.rbox(
        Rect::new(x - radius, y - radius, radius * 2., radius * 2.),
        radius,
        c,
    );
}

/// `t` as a whole number of device pixels, at least one, so that a line is as thick on every
/// side of a rectangle at 125 and 150 %.
pub(crate) fn whole(p: &Painter, t: f32) -> f32 {
    let px = p.px();
    // A half goes up, also where the division lands a hair under it.
    (t / px + 0.501).floor().max(1.) * px
}

/// `r` with its edges on device pixels.
pub(crate) fn snapped(p: &Painter, r: Rect) -> Rect {
    let px = p.px();
    let on = |v: f32| (v / px).round() * px;
    let (x, y) = (on(r.x), on(r.y));
    Rect::new(x, y, on(r.right()) - x, on(r.bottom()) - y)
}
