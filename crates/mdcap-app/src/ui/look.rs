//! What the window is drawn with: the palette with mdcap's accent, the surfaces, the type
//! sizes, the spacing grid and the logo. `docs/ui-design.md`, "Foundations", says why each value
//! is what it is. The annotation document keeps its own colours; nothing here reaches it.

use mdshared_ui::{
    controls::button,
    gfx::{Painter, Rect, Rgb, mix, rgb},
    platform,
    theme::{DARK, LIGHT, Palette},
    tokens::{self, Tokens},
};
use std::sync::OnceLock;

/// The accent is the logo's teal, a step deeper on light so that it reads as text there, and the
/// same hue lifted on dark. Both pass [`tokens::accented`] unchanged.
pub(super) const ACCENT_LIGHT: Rgb = rgb(0x136F84);
pub(super) const ACCENT_DARK: Rgb = rgb(0x56C2D6);

pub(super) const WHITE: Rgb = [255, 255, 255];
pub(super) const BLACK: Rgb = [0, 0, 0];
/// Recording: the playhead and recording marks.
pub(super) const RED: Rgb = rgb(0xE5484D);
/// A star, and nothing else in the chrome.
pub(super) const AMBER: Rgb = rgb(0xF2A31B);
/// The outline of text that looks sensitive: an amber that keeps 3:1 on a white capture.
pub(super) const AMBER_DEEP: Rgb = rgb(0xC27A00);
/// The ground of a mark over a picture, at [`PLATE_ALPHA`].
pub(super) const PLATE: Rgb = rgb(0x111214);
pub(super) const PLATE_ALPHA: f32 = 0.82;

// Type: five sizes, no text below 11.
/// Plates, key hints, day labels in the strip.
pub(super) const T_MICRO: f32 = 11.;
/// Second lines, counts, captions.
pub(super) const T_META: f32 = 12.;
/// Controls, rows, body.
pub(super) const T_BODY: f32 = 13.;
/// A capture's title, a group's name.
pub(super) const T_STRONG: f32 = 14.;
/// A page's title.
pub(super) const T_TITLE: f32 = 20.;

// Spacing: a 4 px grid, named by its multiple.
pub(super) const S1: f32 = 4.;
pub(super) const S2: f32 = 8.;
pub(super) const S3: f32 = 12.;
pub(super) const S4: f32 = 16.;
pub(super) const S6: f32 = 24.;
pub(super) const S8: f32 = 32.;

// Radii: marks and thumbnails, controls (the toolkit's own), cards and panels, the dock.
pub(super) const R_SMALL: f32 = 4.;
pub(super) const R_CONTROL: f32 = button::RADIUS;
pub(super) const R_CARD: f32 = 8.;
pub(super) const R_DOCK: f32 = 10.;

/// The palette the window is drawn in and whether it is a high-contrast one. The surfaces are
/// asked for here and never mixed where they are drawn, so high contrast has one place.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Look {
    pub pal: Palette,
    pub high_contrast: bool,
}

impl Look {
    /// The light or the dark look with mdcap's accent.
    pub fn new(dark: bool) -> Self {
        let pal = if dark {
            tokens::accented(&DARK, ACCENT_DARK)
        } else {
            tokens::accented(&LIGHT, ACCENT_LIGHT)
        };
        Self {
            pal,
            high_contrast: false,
        }
    }

    /// The look for the system's state: under high contrast the contrast theme's own colours,
    /// accent included.
    pub fn system(dark: bool, high_contrast: bool) -> Self {
        if !high_contrast {
            return Self::new(dark);
        }
        let colors = platform::system_contrast_colors();
        Self {
            pal: Tokens::high_contrast_with(colors.as_ref(), dark).palette,
            high_contrast: true,
        }
    }

    /// The window's ground: the title row and the left column, Mica behind it when active.
    pub fn chrome(&self) -> Rgb {
        self.pal.title
    }

    /// The content card.
    pub fn card(&self) -> Rgb {
        self.pal.page
    }

    /// The well a capture lies in: the card darkened, so that a white capture and a black one
    /// both stand out of it.
    pub fn stage(&self) -> Rgb {
        self.step(self.pal.page, BLACK, 0.085, 0.34)
    }

    /// The line round a capture on the stage.
    pub fn hairline(&self) -> Rgb {
        if self.high_contrast {
            self.pal.line
        } else if self.pal.dark {
            mix(self.pal.page, WHITE, 0.13)
        } else {
            mix(self.pal.page, BLACK, 0.16)
        }
    }

    /// The tint of a chosen tool, a toggled icon button or a selected tile's plate on `ground`.
    pub fn tint(&self, ground: Rgb) -> Rgb {
        self.step(ground, self.pal.accent, 0.14, 0.24)
    }

    /// The fill of what the pointer is over, on the chrome or the card.
    pub fn hover(&self, ground: Rgb) -> Rgb {
        if self.high_contrast {
            self.pal.hover
        } else {
            mix(ground, self.pal.text, 0.05)
        }
    }

    /// The fill of a picture that is not there yet.
    pub fn blank(&self, ground: Rgb) -> Rgb {
        self.step(ground, self.pal.text, 0.06, 0.07)
    }

    /// The fill of the left list's chosen row.
    pub fn chosen(&self) -> Rgb {
        if self.high_contrast {
            self.pal.on
        } else {
            self.step(self.chrome(), self.pal.text, 0.07, 0.09)
        }
    }

    /// `ground` moved towards `ink` by the theme's own share. High contrast has no tints.
    fn step(&self, ground: Rgb, ink: Rgb, light: f32, dark: f32) -> Rgb {
        if self.high_contrast {
            ground
        } else {
            mix(ground, ink, if self.pal.dark { dark } else { light })
        }
    }
}

/// The logo as it is packaged: the picture the application's icon is made from
/// (`packaging/logo/make-icons.py`), so the title row and the taskbar show one mark.
static LOGO: &[u8] = include_bytes!("../../../../packaging/logo/mdcap-128.png");

/// Draws the logo `size` wide, centred on `(cx, cy)`.
pub(super) fn logo(p: &mut Painter, cx: f32, cy: f32, size: f32) {
    static PIXELS: OnceLock<Option<(Vec<u8>, u32, u32)>> = OnceLock::new();
    if let Some((rgba, w, h)) = PIXELS.get_or_init(|| mdshared_text::decode_png_rgba(LOGO)) {
        let r = Rect::new(cx - size / 2., cy - size / 2., size, size);
        p.image(rgba, *w, *h, r, 0., 1.);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_ui::tokens::{HIGH_CONTRAST_DARK, HIGH_CONTRAST_LIGHT};

    /// WCAG's contrast ratio, worked out here so the toolkit's own rule is not its own witness.
    fn contrast(a: Rgb, b: Rgb) -> f32 {
        let light = |c: Rgb| {
            let [r, g, b] = c.map(|v| {
                let v = f32::from(v) / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn both_accents_reach_text_contrast_and_are_drawn_as_written() {
        for (dark, accent) in [(false, ACCENT_LIGHT), (true, ACCENT_DARK)] {
            let look = Look::new(dark);
            assert_eq!(look.pal.accent, accent);
            assert_eq!(look.pal.dark, dark);
            for ground in [look.card(), look.chrome(), look.stage()] {
                assert!(contrast(accent, ground) >= tokens::ACCENT_CONTRAST);
            }
            assert!(contrast(look.pal.on_accent, accent) >= tokens::ACCENT_CONTRAST);
        }
    }

    #[test]
    fn second_text_reads_on_every_surface() {
        for look in [Look::new(false), Look::new(true)] {
            for ground in [look.card(), look.chrome(), look.stage()] {
                assert!(contrast(look.pal.muted, ground) >= 4.5);
            }
        }
    }

    #[test]
    fn high_contrast_keeps_the_systems_colours_and_draws_no_tints() {
        for pal in [HIGH_CONTRAST_LIGHT, HIGH_CONTRAST_DARK] {
            let look = Look {
                pal,
                high_contrast: true,
            };
            assert_eq!(look.stage(), pal.page);
            assert_eq!(look.hairline(), pal.line);
            assert_eq!(look.tint(pal.page), pal.page);
            assert_eq!((look.hover(pal.page), look.chosen()), (pal.hover, pal.on));
        }
        for dark in [false, true] {
            let look = Look::system(dark, true);
            assert!(look.high_contrast);
            assert_ne!(look.pal.accent, ACCENT_LIGHT);
            assert_ne!(look.pal.accent, ACCENT_DARK);
        }
    }

    #[test]
    fn the_packaged_logo_decodes() {
        let (rgba, w, h) = mdshared_text::decode_png_rgba(LOGO).unwrap();
        assert_eq!((w, h, rgba.len()), (128, 128, 128 * 128 * 4));
    }
}
