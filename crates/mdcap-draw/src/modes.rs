//! The mode bar (`docs/ui-design-overlay.md`, "Aiming"): what a drag or a click takes, a size, a
//! delay, and picture or video. It is the only chrome while aiming, at the top middle of the
//! display the pointer is on.

use mdshared_ui::gfx::{Face, Rect};
use mdshared_ui::glyph;

use crate::bar::{Bar, Part};
use crate::icons;
use crate::look::Cell;

/// The bar's distance from the display's top.
pub const TOP: f32 = 12.;

/// A control of the mode bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Region,
    Window,
    Screen,
    Freeform,
    /// The selection's program is scrolled, and the pictures joined.
    Scroll,
    Size,
    Delay,
    Picture,
    Video,
}

/// What the bar shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Modes {
    /// Region, Window, Freeform or Scroll.
    pub mode: Mode,
    /// The size or ratio in hand.
    pub size: Option<String>,
    /// The delay this aiming came after.
    pub delay: Option<String>,
    /// Aiming for a recording: what is chosen is red, and Freeform and Scroll cannot be.
    pub video: bool,
}

impl Modes {
    /// Lays the bar out over `area`, a display's logical rectangle.
    pub fn layout(&self, area: Rect, measure: impl FnMut(Face, f32, &str) -> f32) -> Bar<Mode> {
        let chosen = if self.video { Cell::Red } else { Cell::On };
        let mode = |key, icon, name: &str, tip: &str| {
            let tip = tip.to_owned();
            if self.mode == key {
                // The chosen mode carries its name, so the bar says what a drag will do.
                Part::Value {
                    key,
                    icon: Some(icon),
                    label: name.into(),
                    chevron: false,
                    state: chosen,
                    tip,
                }
            } else {
                let state = if self.video && matches!(key, Mode::Freeform | Mode::Scroll) {
                    Cell::Off
                } else {
                    Cell::Rest
                };
                Part::Cell {
                    key,
                    icon,
                    state,
                    tip,
                }
            }
        };
        let set = |key, icon, value: &Option<String>, tip: &str| match value {
            Some(value) => Part::Value {
                key,
                icon: Some(icon),
                label: value.clone(),
                chevron: false,
                state: chosen,
                tip: tip.into(),
            },
            None => Part::Cell {
                key,
                icon,
                state: Cell::Rest,
                tip: tip.into(),
            },
        };
        let freeform = if self.video {
            "Freeform is for screenshots"
        } else {
            "Freeform · O"
        };
        let scroll = if self.video {
            "Scrolling is for screenshots"
        } else {
            "Scrolling capture · S on a selection"
        };
        let mut parts = vec![
            mode(Mode::Region, icons::REGION, "Region", "Region"),
            mode(Mode::Window, icons::WINDOW, "Window", "Window · W takes it"),
            mode(Mode::Screen, icons::SCREEN, "Screen", "Whole screen · F"),
            mode(Mode::Freeform, icons::LASSO, "Freeform", freeform),
            mode(Mode::Scroll, icons::SCROLL, "Scrolling", scroll),
        ];
        // A recording has no preset sizes and starts by its own countdown.
        if !self.video {
            parts.extend([
                Part::Divider,
                set(Mode::Size, icons::SIZE, &self.size, "Size · 1 to 9"),
                set(Mode::Delay, glyph::CLOCK, &self.delay, "Delay"),
            ]);
        }
        parts.extend([
            Part::Divider,
            Part::Space(2.),
            Part::Switch {
                keys: [Mode::Picture, Mode::Video],
                icons: [icons::CAMERA, icons::VIDEO],
                tips: ["Screenshot", "Recording"],
                second: self.video,
                red: true,
            },
            Part::Space(2.),
        ]);
        let bar = Bar::new(parts, measure);
        let x = (area.cx() - bar.rect().w / 2.).max(area.x).round();
        bar.at(x, area.y + TOP, false)
    }
}
