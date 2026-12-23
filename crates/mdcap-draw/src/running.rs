//! The bar of a recording (`docs/ui-design-overlay.md`, "Recording"): whether it runs, whether
//! there is sound, Pause, Stop and Discard. The other facts are in the time's tooltip.

use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::theme::Palette;

use crate::bar::{self, Bar, Fill, Ink, Part};
use crate::look::{self, Cell, Ground, RED};

/// A control of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// The time, which only has a tooltip.
    Time,
    /// Pause or Resume.
    Pause,
    Stop,
    Discard,
    /// The answers to the question before a recording is thrown away.
    Keep,
    Throw,
}

/// What the bar shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Running {
    pub time: String,
    /// Size, rate and format, the megabytes, dropped frames: the time's tooltip.
    pub facts: String,
    /// What is not as usual: "Paused", or a warning when `warn` is set.
    pub state: String,
    pub warn: bool,
    pub paused: bool,
    /// The sound's level, 0 to 100; none when no sound is recorded.
    pub level: Option<u8>,
    /// The sound that was asked for is gone.
    pub lost: bool,
    /// Pause, or with `paused` Resume, can be pressed.
    pub pause: bool,
    /// Asking before the recording is thrown away.
    pub confirm: bool,
}

/// What of a bar is left out in a narrow place.
#[derive(Clone, Copy, PartialEq)]
struct Fit {
    level: bool,
    state: f32,
    time: bool,
    words: bool,
}

impl Running {
    /// Lays the bar out no wider than `room`. As it narrows the state is cut short, then the
    /// sound's level goes, the state, the time, and the words on the buttons; Stop and Discard
    /// always stay.
    pub fn layout(&self, room: f32, mut measure: impl FnMut(Face, f32, &str) -> f32) -> Bar<Run> {
        let whole = Fit {
            level: true,
            state: f32::MAX,
            time: true,
            words: true,
        };
        let mut lay = |fit: Fit| Bar::new(self.parts(fit), &mut measure);
        let bar = lay(whole);
        if bar.rect().w <= room {
            return bar;
        }
        // The state takes what the others leave, down to a few letters.
        for level in [true, false] {
            let least = lay(Fit {
                level,
                state: 0.,
                ..whole
            });
            let left = room - least.rect().w - 12.;
            if !self.state.is_empty() && left >= 48. {
                return lay(Fit {
                    level,
                    state: left.floor(),
                    ..whole
                });
            }
            if self.state.is_empty() && least.rect().w <= room {
                return least;
            }
        }
        let steps = [(true, true), (false, true), (false, false)];
        let mut bar = bar;
        for (time, words) in steps {
            bar = lay(Fit {
                level: false,
                state: 0.,
                time,
                words,
            });
            if bar.rect().w <= room {
                break;
            }
        }
        bar
    }

    fn parts(&self, fit: Fit) -> Vec<Part<Run>> {
        let button = |key, label: &str, fill, tip: &str| Part::Button {
            key,
            icon: None,
            label: label.into(),
            fill,
            tip: tip.into(),
        };
        let cell = |key, icon, state, tip: &str| Part::Cell {
            key,
            icon,
            state,
            tip: tip.into(),
        };
        if self.confirm {
            let mut parts = vec![Part::Space(8.)];
            let question = if fit.time {
                "Discard this recording?"
            } else {
                "Discard?"
            };
            if fit.words {
                parts.push(Part::words(question, Face::Semibold, 13., Ink::Text));
                parts.push(Part::Space(12.));
            }
            parts.extend([
                button(Run::Keep, "Keep", Fill::Secondary, ""),
                Part::Space(8.),
                button(Run::Throw, "Discard", Fill::Destructive, ""),
                Part::Space(2.),
            ]);
            return parts;
        }
        let mut parts = vec![Part::Space(10.)];
        parts.push(Part::Dot {
            colour: RED,
            hollow: self.paused,
        });
        parts.push(Part::Space(8.));
        if fit.time {
            parts.push(Part::Words {
                key: Some(Run::Time),
                text: self.time.clone(),
                least: "0:00",
                most: f32::MAX,
                face: Face::Mono,
                size: 13.,
                ink: Ink::Text,
                tip: self.facts.clone(),
            });
            parts.push(Part::Space(8.));
        }
        if !self.state.is_empty() && fit.state > 0. {
            let ink = if self.warn { Ink::Warn } else { Ink::Muted };
            let mut words = Part::words(self.state.clone(), Face::Ui, 12., ink);
            if let Part::Words { most, .. } = &mut words {
                *most = fit.state;
            }
            parts.extend([words, Part::Space(10.)]);
        }
        if fit.level {
            parts.extend([
                Part::Divider,
                Part::Level {
                    percent: self.level,
                    lost: self.lost,
                },
                Part::Space(4.),
            ]);
        }
        if fit.time {
            parts.push(Part::Divider);
        }
        let (icon, name, on) = if self.paused {
            (glyph::PLAY, "Resume", Cell::On)
        } else {
            (glyph::PAUSE, "Pause", Cell::Rest)
        };
        let state = if self.pause { on } else { Cell::Off };
        parts.push(cell(Run::Pause, icon, state, name));
        if fit.words {
            parts.extend([
                Part::Space(4.),
                button(Run::Stop, "Stop", Fill::Stop, "Stop and save"),
                Part::Space(4.),
            ]);
        } else {
            parts.push(cell(Run::Stop, glyph::STOP, Cell::Red, "Stop and save"));
        }
        parts.push(cell(Run::Discard, glyph::DELETE, Cell::Rest, "Discard"));
        parts
    }
}

/// The bar of a whole display's recording once the pointer has left it: a dot and the time.
#[derive(Clone, Debug, PartialEq)]
pub struct Resting {
    pub rect: Rect,
    time: String,
    paused: bool,
}

const RESTING: f32 = 26.;

impl Resting {
    /// At the top middle of `work`, where the whole bar opens again.
    pub fn new(
        time: String,
        paused: bool,
        work: Rect,
        mut measure: impl FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let w =
            (40. + measure(Face::Mono, 12., &time).max(measure(Face::Mono, 12., "0:00"))).ceil();
        let x = (work.cx() - w / 2.).round();
        Self {
            rect: Rect::new(x, work.y + bar::EDGE, w, RESTING),
            time,
            paused,
        }
    }

    pub fn bounds(&self) -> Rect {
        look::panel_bounds(self.rect, Ground::Desktop)
    }

    /// The pill alone, with its shadow.
    pub fn draw_ground(&self, p: &mut Painter, pal: &Palette, high_contrast: bool) {
        let radius = RESTING / 2.;
        look::panel(p, pal, self.rect, radius, Ground::Desktop, high_contrast);
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, high_contrast: bool) {
        let r = self.rect;
        self.draw_ground(p, pal, high_contrast);
        if self.paused {
            p.ring(r.x + 16., r.cy(), 3.4, 1.4, pal.muted, 1.);
        } else {
            look::dot(p, r.x + 16., r.cy(), 4., RED);
        }
        p.text(
            Face::Mono,
            12.,
            r.x + 28.,
            r.cy(),
            &self.time,
            pal.text,
            r.w,
        );
    }
}
