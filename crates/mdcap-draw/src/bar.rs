//! A bar: one row of controls in a floating panel on the desktop (`docs/ui-design-overlay.md`,
//! "Panels"). The mode bar while aiming, what a recording is made with, the controls of a
//! running recording and the text bar are all this panel with other parts.
//!
//! As the [`dock`](crate::dock), it is laid out without a painter, only with the widths of the
//! words, and everything after that reads the same rectangles: [`Bar::hit`], [`Bar::tip`] and
//! [`Bar::draw`].

use std::time::Instant;

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, mix};
use mdshared_ui::glyph;
use mdshared_ui::meter::{LevelMeter, draw_meter};
use mdshared_ui::overlay::Side as TipSide;
use mdshared_ui::theme::Palette;

use crate::dock::{CELL, HANG, MARGIN, Side, TOOLS_H, Tip};
use crate::look::{self, AMBER, Cell, Ground, R_CELL, R_DOCK, R_OPTION, RED};

/// A bar's height.
pub const HEIGHT: f32 = TOOLS_H;
/// The least room a bar keeps to the sides of its area.
pub const EDGE: f32 = 8.;
/// The room round a filled button.
pub const AROUND: f32 = 6.;
/// The dark amber that reads as a mark on light and on dark.
pub const AMBER_DEEP: Rgb = [0xC2, 0x7A, 0x00];
const AMBER_TEXT: Rgb = [0x8A, 0x56, 0x00];

const PAD: f32 = 4.;
const ICON: f32 = 16.;
const VALUE_PAD: f32 = 10.;
const VALUE_ICON: f32 = 22.;
const CHEVRON: f32 = 20.;
const GAP: f32 = 9.;
const BODY: f32 = 13.;
const SWITCH: f32 = 76.;
const METER: f32 = 62.;

/// The ink of words on a bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    Text,
    Muted,
    /// Something is not as it was asked for.
    Warn,
}

/// How a button is filled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Primary,
    Secondary,
    Destructive,
    /// Recording's own: Record with a dot, Stop with a square.
    Record,
    Stop,
}

/// One part of a bar. `tip` is the tooltip: what it does and its key, as "Whole screen · F".
#[derive(Clone, Debug, PartialEq)]
pub enum Part<K> {
    /// A square cell with an icon.
    Cell {
        key: K,
        icon: &'static str,
        state: Cell,
        tip: String,
    },
    /// A cell with a value, an icon before it and a chevron when it opens a menu.
    Value {
        key: K,
        icon: Option<&'static str>,
        label: String,
        chevron: bool,
        state: Cell,
        tip: String,
    },
    Button {
        key: K,
        icon: Option<&'static str>,
        label: String,
        fill: Fill,
        tip: String,
    },
    /// Two icons of which one is on.
    Switch {
        keys: [K; 2],
        icons: [&'static str; 2],
        tips: [&'static str; 2],
        second: bool,
        /// The second one's colour is recording's.
        red: bool,
    },
    /// Words that cannot be pressed. `least` reserves the room of other words, so that a time
    /// that counts does not move what follows it; past `most` they are cut short. With a key
    /// they have a tooltip.
    Words {
        key: Option<K>,
        text: String,
        least: &'static str,
        most: f32,
        face: Face,
        size: f32,
        ink: Ink,
        tip: String,
    },
    /// A disc of 10, or a ring in the muted ink.
    Dot {
        colour: Rgb,
        hollow: bool,
    },
    /// A smaller mark, of 8.
    Mark(Rgb),
    /// An icon that only says what the bar is about, in the accent, or in the ink of a warning.
    Sign {
        icon: &'static str,
        warn: bool,
    },
    /// The speaker and the sound's level, 0 to 100; none draws an empty track. `lost` strikes the
    /// speaker out in amber.
    Level {
        percent: Option<u8>,
        lost: bool,
    },
    Divider,
    Space(f32),
}

impl<K> Part<K> {
    /// Body words in the ordinary face.
    pub fn words(text: impl Into<String>, face: Face, size: f32, ink: Ink) -> Self {
        Self::Words {
            key: None,
            text: text.into(),
            least: "",
            most: f32::MAX,
            face,
            size,
            ink,
            tip: String::new(),
        }
    }
}

/// A part where it was placed.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed<K> {
    pub part: Part<K>,
    pub rect: Rect,
}

/// How a bar is drawn now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State<K> {
    pub hover: Option<K>,
    pub pressed: Option<K>,
    /// The control whose menu is open.
    pub open: Option<K>,
    pub high_contrast: bool,
}

impl<K> Default for State<K> {
    fn default() -> Self {
        Self {
            hover: None,
            pressed: None,
            open: None,
            high_contrast: false,
        }
    }
}

/// A bar laid out.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar<K> {
    rect: Rect,
    radius: f32,
    /// The side its tooltips go on.
    tips: TipSide,
    placed: Vec<Placed<K>>,
}

/// Where a bar as wide as `w` goes on what it belongs to: under it, over it, or inside its
/// bottom edge where neither side has room; centred, and inside `work`. `gap` is added to the
/// distance, for a frame thicker than a line.
pub fn hang(on: Rect, work: Rect, w: f32, gap: f32) -> (Side, f32, f32) {
    let away = HANG + gap;
    let (side, y) = if on.bottom() + away + HEIGHT + EDGE <= work.bottom() {
        (Side::Under, on.bottom() + away)
    } else if on.y - away - HEIGHT - EDGE >= work.y {
        (Side::Over, on.y - away - HEIGHT)
    } else {
        let low = on.bottom().min(work.bottom()) - MARGIN - HEIGHT;
        (Side::Inside, low.max(work.y + EDGE))
    };
    let x = (on.cx() - w / 2.)
        .min(work.right() - EDGE - w)
        .max(work.x + EDGE);
    (side, x.round(), y.round())
}

impl<K: Copy + PartialEq> Bar<K> {
    /// Lays the parts out in a row at the origin. `measure` answers the width of words:
    /// `|face, size, words| painter.measure(face, size, words)`.
    pub fn new(
        parts: impl IntoIterator<Item = Part<K>>,
        mut measure: impl FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let mut x = PAD;
        let mut placed = Vec::new();
        for part in parts {
            let (w, h) = match &part {
                Part::Cell { .. } => (CELL, CELL),
                Part::Value {
                    icon,
                    label,
                    chevron,
                    ..
                } => {
                    let words = measure(Face::Ui, BODY, label).ceil();
                    let icon = if icon.is_some() { VALUE_ICON } else { 0. };
                    let chevron = if *chevron { CHEVRON } else { 0. };
                    (2. * VALUE_PAD + icon + words + chevron, button::HEIGHT)
                }
                Part::Button {
                    icon, label, fill, ..
                } => {
                    let face = match fill {
                        Fill::Secondary | Fill::Destructive => Face::Ui,
                        _ => Face::Semibold,
                    };
                    let lead = match fill {
                        Fill::Record | Fill::Stop => 18. + 4.,
                        _ if icon.is_some() => button::LEADING_ICON + button::LEADING_GAP,
                        _ => 0.,
                    };
                    let words = measure(face, button::TEXT, label);
                    ((words + 2. * button::PAD).round() + lead, button::HEIGHT)
                }
                Part::Switch { .. } => (SWITCH, 30.),
                Part::Words {
                    text,
                    least,
                    most,
                    face,
                    size,
                    ..
                } => {
                    let least = if least.is_empty() {
                        0.
                    } else {
                        measure(*face, *size, least)
                    };
                    let w = measure(*face, *size, text).max(least).ceil();
                    (w.min(*most), 20.)
                }
                Part::Dot { .. } => (10., 10.),
                Part::Mark(_) => (8., 8.),
                Part::Sign { .. } => (ICON, ICON),
                Part::Level { .. } => (METER, 20.),
                Part::Divider => (GAP, 20.),
                Part::Space(w) => (*w, 0.),
            };
            let rect = Rect::new(x, (HEIGHT - h) / 2., w, h);
            x += w;
            placed.push(Placed { part, rect });
        }
        Self {
            rect: Rect::new(0., 0., (x + PAD).ceil(), HEIGHT),
            radius: R_DOCK,
            tips: TipSide::Below,
            placed,
        }
    }

    /// With the ends of a pill.
    pub fn round(mut self) -> Self {
        self.radius = HEIGHT / 2.;
        self
    }

    /// With its top left corner at a point; tooltips go under it, or with `over` over it.
    pub fn at(mut self, x: f32, y: f32, over: bool) -> Self {
        let (dx, dy) = (x - self.rect.x, y - self.rect.y);
        let moved = |r: Rect| Rect::new(r.x + dx, r.y + dy, r.w, r.h);
        self.rect = moved(self.rect);
        for placed in &mut self.placed {
            placed.rect = moved(placed.rect);
        }
        self.tips = if over { TipSide::Above } else { TipSide::Below };
        self
    }

    /// Hung on what it belongs to: see [`hang`].
    pub fn on(self, on: Rect, work: Rect, gap: f32) -> Self {
        let (side, x, y) = hang(on, work, self.rect.w, gap);
        self.at(x, y, side != Side::Under)
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Whether what it opens goes up: it stands over or inside its place.
    pub fn opens_up(&self) -> bool {
        self.tips == TipSide::Above
    }

    /// The same bar with its keys as another type's.
    pub fn map<J>(self, key: impl Fn(K) -> J) -> Bar<J> {
        let part = |part| match part {
            Part::Cell {
                key: k,
                icon,
                state,
                tip,
            } => Part::Cell {
                key: key(k),
                icon,
                state,
                tip,
            },
            Part::Value {
                key: k,
                icon,
                label,
                chevron,
                state,
                tip,
            } => Part::Value {
                key: key(k),
                icon,
                label,
                chevron,
                state,
                tip,
            },
            Part::Button {
                key: k,
                icon,
                label,
                fill,
                tip,
            } => Part::Button {
                key: key(k),
                icon,
                label,
                fill,
                tip,
            },
            Part::Switch {
                keys,
                icons,
                tips,
                second,
                red,
            } => Part::Switch {
                keys: keys.map(&key),
                icons,
                tips,
                second,
                red,
            },
            Part::Words {
                key: k,
                text,
                least,
                most,
                face,
                size,
                ink,
                tip,
            } => Part::Words {
                key: k.map(&key),
                text,
                least,
                most,
                face,
                size,
                ink,
                tip,
            },
            Part::Dot { colour, hollow } => Part::Dot { colour, hollow },
            Part::Mark(colour) => Part::Mark(colour),
            Part::Sign { icon, warn } => Part::Sign { icon, warn },
            Part::Level { percent, lost } => Part::Level { percent, lost },
            Part::Divider => Part::Divider,
            Part::Space(w) => Part::Space(w),
        };
        Bar {
            rect: self.rect,
            radius: self.radius,
            tips: self.tips,
            placed: self
                .placed
                .into_iter()
                .map(|p| Placed {
                    part: part(p.part),
                    rect: p.rect,
                })
                .collect(),
        }
    }

    /// Everything the bar touches, its shadow included.
    pub fn bounds(&self) -> Rect {
        look::panel_bounds(self.rect, Ground::Desktop)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.rect.contains(x, y)
    }

    /// The parts that answer something, each with its key and tooltip.
    fn keys(&self) -> impl Iterator<Item = (K, Rect, &str, bool)> {
        self.placed.iter().flat_map(|Placed { part, rect: r }| {
            let one = |key: K, tip, on| [Some((key, *r, tip, on)), None];
            match part {
                Part::Cell {
                    key, state, tip, ..
                }
                | Part::Value {
                    key, state, tip, ..
                } => one(*key, tip.as_str(), *state != Cell::Off),
                Part::Button { key, tip, .. } => one(*key, tip.as_str(), true),
                Part::Words {
                    key: Some(key),
                    tip,
                    ..
                } => one(*key, tip.as_str(), false),
                Part::Switch { keys, tips, .. } => {
                    let half = r.w / 2.;
                    let part = |i: usize| Rect::new(r.x + i as f32 * half, r.y, half, r.h);
                    [
                        Some((keys[0], part(0), tips[0], true)),
                        Some((keys[1], part(1), tips[1], true)),
                    ]
                }
                _ => [None, None],
            }
            .into_iter()
            .flatten()
        })
    }

    /// The control that can be pressed at a point. A cell answers over the bar's whole height,
    /// so nothing between it and the edge is dead.
    pub fn hit(&self, x: f32, y: f32) -> Option<K> {
        if !self.rect.contains(x, y) {
            return None;
        }
        self.keys()
            .find(|(_, r, _, usable)| *usable && x >= r.x && x < r.right())
            .map(|(key, ..)| key)
    }

    /// What the pointer is over, controls that cannot be used and words with a tooltip included.
    pub fn over(&self, x: f32, y: f32) -> Option<K> {
        if !self.rect.contains(x, y) {
            return None;
        }
        self.keys()
            .find(|(_, r, ..)| x >= r.x && x < r.right())
            .map(|(key, ..)| key)
    }

    /// Where a control is.
    pub fn item(&self, key: K) -> Option<Rect> {
        self.keys().find(|(k, ..)| *k == key).map(|(_, r, ..)| r)
    }

    /// Every part in order.
    pub fn parts(&self) -> &[Placed<K>] {
        &self.placed
    }

    /// The tooltip of a control: at the bar's edge, so it covers none of it.
    pub fn tip(&self, key: K) -> Option<Tip<'_>> {
        let (_, r, text, _) = self.keys().find(|(k, ..)| *k == key)?;
        (!text.is_empty()).then(|| Tip {
            text,
            anchor: Rect::new(r.x, self.rect.y, r.w, self.rect.h),
            side: self.tips,
        })
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, state: &State<K>) {
        self.draw_ground(p, pal, state.high_contrast);
        self.draw_parts(p, pal, state);
    }

    /// The panel itself, which stays while what is on it changes.
    pub fn draw_ground(&self, p: &mut Painter, pal: &Palette, high_contrast: bool) {
        let hc = look::high_contrast(pal, high_contrast);
        look::panel(p, pal, self.rect, self.radius, Ground::Desktop, hc);
    }

    /// Everything on the panel.
    pub fn draw_parts(&self, p: &mut Painter, pal: &Palette, state: &State<K>) {
        let hc = look::high_contrast(pal, state.high_contrast);
        for Placed { part, rect } in &self.placed {
            draw_part(p, pal, part, *rect, state, hc);
        }
    }
}

/// A cell's state with the pointer's part in it: what is chosen or off stays so.
fn pointed<K: Copy + PartialEq>(at: Cell, key: K, state: &State<K>) -> Cell {
    if at != Cell::Rest {
        return at;
    }
    let is = |k: Option<K>| k == Some(key);
    if is(state.open) || is(state.hover) && is(state.pressed) {
        Cell::Pressed
    } else if is(state.hover) {
        Cell::Hover
    } else {
        Cell::Rest
    }
}

fn draw_part<K: Copy + PartialEq>(
    p: &mut Painter,
    pal: &Palette,
    part: &Part<K>,
    r: Rect,
    state: &State<K>,
    hc: bool,
) {
    let (cx, cy) = (r.cx(), r.cy());
    match part {
        Part::Cell {
            key,
            icon,
            state: at,
            ..
        } => {
            let ink = look::cell(p, pal, r, R_CELL, pointed(*at, *key, state), hc);
            p.icon(icon, ICON, cx, cy, ink);
        }
        Part::Value {
            key,
            icon,
            label,
            chevron,
            state: at,
            ..
        } => {
            let at = pointed(*at, *key, state);
            let ink = look::cell(p, pal, r, R_OPTION, at, hc);
            let mut x = r.x + VALUE_PAD;
            if let Some(icon) = icon {
                p.icon(icon, ICON, x + ICON / 2., cy, ink);
                x += VALUE_ICON;
            }
            p.text(Face::Ui, BODY, x, cy, label, ink, r.right() - x);
            if *chevron {
                let ink = if ink == pal.text { pal.muted } else { ink };
                p.icon(glyph::DOWN, 12., r.right() - 14., cy, ink);
            }
        }
        Part::Button {
            key,
            icon,
            label,
            fill,
            ..
        } => {
            let hovered = state.hover == Some(*key);
            let pressed = hovered && state.pressed == Some(*key);
            if matches!(fill, Fill::Record | Fill::Stop) {
                return red_button(p, r, label, *fill == Fill::Stop, hovered, pressed);
            }
            let kind = match fill {
                Fill::Primary => Kind::Primary,
                Fill::Destructive => Kind::Destructive,
                _ => Kind::Secondary,
            };
            let look = button::Look {
                hovered,
                pressed,
                high_contrast: hc,
                ..Default::default()
            };
            button::draw_with_icon(p, pal, r, *icon, label, kind, look);
        }
        Part::Switch {
            keys,
            icons,
            second,
            red: tinted,
            ..
        } => {
            let step = |light: f32, dark: f32| {
                mix(pal.popup, pal.text, if pal.dark { dark } else { light })
            };
            p.rbox(r, 8., step(0.07, 0.10));
            let half = r.w / 2.;
            let knob = Rect::new(
                r.x + 2. + if *second { half - 2. } else { 0. },
                r.y + 2.,
                half,
                r.h - 4.,
            );
            let red: Rgb = if pal.dark {
                [0xFF, 0x85, 0x89]
            } else {
                [0xCE, 0x2C, 0x31]
            };
            let red = |on: bool| if on { red } else { pal.accent };
            let (ground, on) = if hc {
                (pal.accent, pal.on_accent)
            } else {
                p.rbox(knob.inset(-1.), 7., step(0.16, 0.24));
                let ground = if pal.dark {
                    mix(pal.popup, [255; 3], 0.14)
                } else {
                    [255; 3]
                };
                (ground, red(*second && *tinted))
            };
            p.rbox(knob, 6., ground);
            for (i, icon) in icons.iter().enumerate() {
                let x = if i == 0 {
                    r.x + 2. + half / 2.
                } else {
                    r.right() - 2. - half / 2.
                };
                let ink = if (i == 1) == *second {
                    on
                } else if state.hover == Some(keys[i]) {
                    pal.text
                } else {
                    pal.muted
                };
                p.icon(icon, ICON, x, cy, ink);
            }
        }
        Part::Words {
            text,
            face,
            size,
            ink,
            ..
        } => {
            let ink = match ink {
                Ink::Text => pal.text,
                Ink::Muted => pal.muted,
                Ink::Warn if hc => pal.text,
                Ink::Warn if pal.dark => AMBER,
                Ink::Warn => AMBER_TEXT,
            };
            p.text(*face, *size, r.x, cy, text, ink, r.w + 2.);
        }
        Part::Dot { colour, hollow } => {
            if *hollow {
                p.ring(cx, cy, 4.25, 1.5, pal.muted, 1.);
            } else {
                look::dot(p, cx, cy, 5., *colour);
            }
        }
        Part::Mark(colour) => look::dot(p, cx, cy, 4., *colour),
        Part::Sign { icon, warn } => {
            let ink = match warn {
                _ if hc => pal.text,
                true => AMBER_DEEP,
                false => pal.accent,
            };
            p.icon(icon, ICON, cx, cy, ink);
        }
        Part::Level { percent, lost } => {
            let (icon, ink) = match (percent, lost) {
                (_, true) => (glyph::MUTED, AMBER_DEEP),
                (None, _) => (glyph::MUTED, pal.muted),
                _ => (glyph::SPEAKER, pal.muted),
            };
            p.icon(icon, ICON, r.x + ICON / 2., cy, ink);
            let track = Rect::new(r.x + 22., cy - 2., 40., 4.);
            let mut meter = LevelMeter::new();
            let now = Instant::now();
            if let Some(level) = percent.filter(|_| !lost) {
                meter.update(now, f32::from(level) / 100.);
            }
            draw_meter(p, pal, track, &meter, now, false);
        }
        Part::Divider => look::divider(p, pal, r.x + 4., r.y, r.h),
        Part::Space(_) => {}
    }
}

/// A button in recording red: the toolkit's button with another fill, a dot or a square.
fn red_button(p: &mut Painter, r: Rect, label: &str, square: bool, hovered: bool, pressed: bool) {
    let shade = if pressed {
        0.24
    } else if hovered {
        0.12
    } else {
        0.
    };
    p.rbox(r, button::RADIUS, mix(RED, [0; 3], shade));
    let words = p.measure(Face::Semibold, BODY, label);
    let x = r.cx() - (words + 18.) / 2.;
    if square {
        p.rbox(Rect::new(x, r.cy() - 5., 10., 10.), 2., [255; 3]);
    } else {
        look::dot(p, x + 5., r.cy(), 5., [255; 3]);
    }
    p.text(
        Face::Semibold,
        BODY,
        x + 18.,
        r.cy(),
        label,
        [255; 3],
        words + 2.,
    );
}

#[cfg(test)]
#[path = "bar_tests.rs"]
mod tests;
