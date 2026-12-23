//! What a press on the picture does instead of selecting: placing a size preset.
//!
//! While something is armed there is no selection. The one that was up is kept, and `Esc`
//! brings it back.

use mdcap_capture::{Event, Key};
use mdcap_model::{
    geom::Rect,
    presets::{by_digit, by_name},
    settings::Preset,
};

use super::{Action, Aim, DragStart, click_distance};

/// The tool the next press uses.
pub(super) enum Tool {
    /// A preset that follows the pointer until a click places it. `digit` is the key that
    /// picked it, which may still turn out to be the first digit of a typed size.
    Preset { preset: Preset, digit: Option<char> },
}

pub(super) struct Armed {
    tool: Tool,
    before: DragStart,
}

impl Aim<'_> {
    /// The presets the digit keys pick. Without any, a digit begins a typed size as before.
    pub fn offer_presets(&mut self, presets: Vec<Preset>) {
        self.presets = presets;
    }

    /// Arms the preset a key row names. When there is none, says so beside the pointer and
    /// leaves the ordinary aiming in place: the picture is already taken.
    pub fn arm_named(&mut self, name: &str) -> bool {
        let Some(preset) = by_name(&self.presets, name).cloned() else {
            self.note = Some(format!("No size preset is called \"{name}\""));
            return false;
        };
        self.arm(Tool::Preset {
            preset,
            digit: None,
        });
        true
    }

    /// Arms the preset of a digit key, if it has one.
    pub(super) fn arm_digit(&mut self, digit: char) -> bool {
        let Some(preset) = by_digit(&self.presets, digit).cloned() else {
            return false;
        };
        self.arm(Tool::Preset {
            preset,
            digit: Some(digit),
        });
        true
    }

    fn arm(&mut self, tool: Tool) {
        let before = self.state();
        self.selection.clear();
        self.rounded = None;
        self.window = None;
        self.repeat = None;
        self.full = false;
        self.wants_last = false;
        self.size.clear();
        self.armed = Some(Armed { tool, before });
    }

    /// Puts the tool away and the selection that was up back.
    fn disarm(&mut self) {
        if let Some(armed) = self.armed.take() {
            self.restore(armed.before);
        }
        self.down = None;
    }

    /// Ends the tool with the selection it made.
    fn made(&mut self) {
        self.armed = None;
        self.down = None;
    }

    /// Whether a press uses a tool now, and no outline or selection is offered.
    pub fn armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Where a click would place the armed preset; `None` where it does not fit, and while a
    /// drag draws one of its shape instead.
    pub fn armed_frame(&self) -> Option<Rect> {
        let Tool::Preset { preset, .. } = &self.armed.as_ref()?.tool;
        (!self.moved || self.down.is_none())
            .then(|| preset.frame(self.pointer, self.display_at(self.pointer)))
            .flatten()
    }

    /// What the overlay says beside the pointer about a key row or the armed tool.
    pub fn caption(&self) -> Option<String> {
        if self.note.is_some() {
            return self.note.clone();
        }
        let Tool::Preset { preset, .. } = &self.armed.as_ref()?.tool;
        preset
            .frame(self.pointer, self.display_at(self.pointer))
            .is_none()
            .then(|| format!("{} is larger than this display", preset.measure()))
    }

    /// Gives an event to the armed tool. `None` means the event is not the tool's.
    pub(super) fn armed_event(&mut self, event: Event) -> Option<Option<Action>> {
        let Tool::Preset { preset, digit } = &self.armed.as_ref()?.tool;
        let (preset, digit) = (preset.clone(), *digit);
        match event {
            Event::Down(at, _) => {
                self.pointer = at;
                self.moved = false;
                self.down = Some(at);
                if let Some(aspect) = preset.aspect() {
                    self.selection.begin_shaped_drag(at, aspect);
                }
            }
            Event::Move(at, _, held) => {
                self.pointer = at;
                self.hover = self.target_at(at);
                if held {
                    self.drag_shape(&preset);
                } else if self.down.is_some() {
                    // The release was lost. What was drawn stays; an unmoved press did nothing.
                    self.release(None);
                }
            }
            Event::Up(at, _) => {
                self.pointer = at;
                if self.down.is_some() {
                    self.drag_shape(&preset);
                    self.release(Some(&preset));
                }
            }
            Event::Key(Key::Enter) => {
                self.release(Some(&preset));
            }
            Event::Right | Event::Key(Key::Escape | Key::Backspace) => self.disarm(),
            Event::Key(Key::Discard) if self.down.is_some() => self.disarm(),
            // The digit began a size after all: the selection that was up gets it.
            Event::Key(Key::Size(next)) if digit.is_some() => {
                self.disarm();
                self.size.extend(digit);
                self.size.push(next);
            }
            // Another way to select: it starts from where the tool was picked up.
            Event::Key(Key::Size(_) | Key::Window | Key::Full | Key::LastRegion) => {
                self.disarm();
                return None;
            }
            Event::Close
            | Event::Wake
            | Event::Key(Key::Close | Key::Discard | Key::Live | Key::Colour | Key::Swallow) => {
                return None;
            }
            // There is nothing to confirm, move or annotate yet.
            Event::Key(_) => {}
        }
        Some(None)
    }

    /// Draws a rectangle of an aspect preset's shape once the press has moved. A size has only
    /// one rectangle, which keeps following the pointer.
    fn drag_shape(&mut self, preset: &Preset) {
        let Some(down) = self.down.filter(|_| preset.aspect().is_some()) else {
            return;
        };
        if self.moved || !click_distance(down, self.pointer) {
            self.moved = true;
            self.selection.drag_to(self.pointer, Default::default());
        }
    }

    /// Ends a press: keeps what a drag drew, or places the preset where the pointer is. Where
    /// it does not fit it stays armed, and the overlay says why.
    fn release(&mut self, click: Option<&Preset>) {
        let drawn = self.down.is_some() && self.moved;
        self.down = None;
        self.selection.end_drag();
        if drawn && self.selection.rect().is_some() {
            self.made();
            return;
        }
        let Some(preset) = click.filter(|_| !drawn) else {
            return;
        };
        if let Some(frame) = preset.frame(self.pointer, self.display_at(self.pointer)) {
            self.selection.place(frame, preset.aspect());
            self.made();
        }
    }
}

#[cfg(test)]
mod tests {
    use mdcap_capture::{Display, Modifiers};
    use mdcap_model::{geom::Pt, keytable::Mode, presets::parse_list};

    use super::*;

    const SMALL: Rect = Rect::new(-800, 0, 800, 600);
    const LARGE: Rect = Rect::new(0, 0, 1920, 1080);
    const MODS: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        space: false,
    };

    fn displays() -> [Display; 2] {
        [(SMALL, 96), (LARGE, 144)].map(|(rect, dpi)| Display { id: 0, rect, dpi })
    }

    fn aim<'a>(displays: &'a [Display], presets: &str) -> Aim<'a> {
        let mut aim = Aim::new(
            SMALL.union(LARGE),
            Pt::new(960, 540),
            &[],
            displays,
            &Mode::Select,
        );
        aim.aim_at_frozen_picture(None);
        aim.offer_presets(parse_list(presets).unwrap());
        aim
    }

    fn key(aim: &mut Aim<'_>, key: Key) -> Option<Action> {
        aim.event(Event::Key(key))
    }

    fn click(aim: &mut Aim<'_>, x: i32, y: i32) {
        aim.event(Event::Down(Pt::new(x, y), MODS));
        aim.event(Event::Up(Pt::new(x, y), MODS));
    }

    #[test]
    fn a_digit_picks_a_preset_that_follows_the_pointer_until_the_click() {
        let displays = displays();
        let mut aim = aim(&displays, "Banner 1200x630; Wide 16:9");
        key(&mut aim, Key::Size('1'));
        assert_eq!(aim.armed_frame(), Some(Rect::new(360, 225, 1200, 630)));
        assert_eq!(aim.selection.rect(), None);
        aim.event(Event::Move(Pt::new(700, 400), MODS, false));
        assert_eq!(aim.armed_frame(), Some(Rect::new(100, 85, 1200, 630)));
        // Nothing can be confirmed before it is placed.
        assert_eq!(key(&mut aim, Key::Copy), None);
        assert_eq!(key(&mut aim, Key::Edit), None);
        assert!(aim.armed());
        click(&mut aim, 700, 400);
        assert!(!aim.armed());
        assert_eq!(aim.selection.rect(), Some(Rect::new(100, 85, 1200, 630)));
        assert_eq!(key(&mut aim, Key::Enter), Some(Action::Copy));
    }

    #[test]
    fn a_size_typed_from_a_preset_digit_is_still_a_size() {
        let displays = displays();
        let mut aim = aim(&displays, "Banner 1200x630");
        let up = Rect::new(10, 20, 30, 40);
        aim.selection.set_rect(Some(up));
        for c in "1280x720".chars() {
            key(&mut aim, Key::Size(c));
        }
        assert_eq!(aim.size, "1280x720");
        assert!(!aim.armed());
        assert_eq!(aim.selection.rect(), Some(up));
        key(&mut aim, Key::Enter);
        assert_eq!(aim.selection.rect(), Some(Rect::new(10, 20, 1280, 720)));
    }

    #[test]
    fn a_digit_without_a_preset_begins_a_size_and_nothing_else() {
        let displays = displays();
        let mut aim = aim(&displays, "Banner 1200x630");
        key(&mut aim, Key::Size('2'));
        assert!(!aim.armed());
        assert_eq!(aim.size, "2");
        // Within a size a preset's digit is a digit.
        key(&mut aim, Key::Size('1'));
        assert_eq!(aim.size, "21");
        assert_eq!(aim.selection.rect(), None);
    }

    #[test]
    fn escape_backspace_and_right_click_bring_the_selection_back() {
        let displays = displays();
        let up = Rect::new(10, 20, 30, 40);
        for event in [
            Event::Key(Key::Escape),
            Event::Key(Key::Backspace),
            Event::Right,
        ] {
            let mut aim = aim(&displays, "Banner 1200x630");
            aim.selection.set_rect(Some(up));
            key(&mut aim, Key::Size('1'));
            assert_eq!(aim.selection.rect(), None);
            assert_eq!(aim.event(event), None);
            assert!(!aim.armed());
            assert_eq!(aim.selection.rect(), Some(up));
        }
    }

    #[test]
    fn a_preset_larger_than_the_display_says_so_and_waits_for_one_it_fits() {
        let displays = displays();
        let mut aim = aim(&displays, "Banner 1200x630");
        aim.event(Event::Move(Pt::new(-400, 300), MODS, false));
        key(&mut aim, Key::Size('1'));
        assert_eq!(aim.armed_frame(), None);
        assert_eq!(
            aim.caption().unwrap(),
            "1200 × 630 is larger than this display"
        );
        click(&mut aim, -400, 300);
        assert!(aim.armed() && aim.selection.rect().is_none());
        key(&mut aim, Key::Enter);
        assert!(aim.armed());
        // On the scaled display the size is the same number of device pixels.
        aim.event(Event::Move(Pt::new(960, 540), MODS, false));
        assert_eq!(aim.caption(), None);
        click(&mut aim, 960, 540);
        assert_eq!(aim.selection.rect(), Some(Rect::new(360, 225, 1200, 630)));
    }

    #[test]
    fn an_aspect_preset_is_placed_by_a_click_and_drawn_by_a_drag() {
        let displays = displays();
        let mut aim = aim(&displays, "Banner 1200x630; Wide 16:9");
        key(&mut aim, Key::Size('2'));
        click(&mut aim, 960, 540);
        assert_eq!(aim.selection.rect(), Some(Rect::new(480, 270, 960, 540)));

        key(&mut aim, Key::Size('2'));
        aim.event(Event::Down(Pt::new(100, 100), MODS));
        aim.event(Event::Move(Pt::new(260, 120), MODS, true));
        assert!(aim.dragging());
        assert_eq!(aim.armed_frame(), None);
        aim.event(Event::Up(Pt::new(420, 120), MODS));
        assert!(!aim.armed() && !aim.dragging());
        assert_eq!(aim.selection.rect(), Some(Rect::new(100, 100, 320, 180)));
        // Its handles keep the shape.
        aim.event(Event::Down(Pt::new(420, 280), MODS));
        aim.event(Event::Up(Pt::new(260, 281), MODS));
        let rect = aim.selection.rect().unwrap();
        assert!(
            rect.w < 200 && (rect.w * 9 - rect.h * 16).abs() <= 16,
            "{rect:?}"
        );
    }

    #[test]
    fn a_drag_that_is_cancelled_or_loses_its_release_leaves_nothing_behind() {
        let displays = displays();
        let mut aim = aim(&displays, "Wide 16:9");
        key(&mut aim, Key::Size('1'));
        aim.event(Event::Down(Pt::new(100, 100), MODS));
        aim.event(Event::Move(Pt::new(300, 200), MODS, true));
        key(&mut aim, Key::Escape);
        assert!(!aim.armed() && !aim.dragging());
        assert_eq!(aim.selection.rect(), None);

        key(&mut aim, Key::Size('1'));
        aim.event(Event::Down(Pt::new(100, 100), MODS));
        aim.event(Event::Move(Pt::new(100, 100), MODS, false));
        assert!(aim.armed() && !aim.dragging());
    }

    #[test]
    fn other_ways_to_select_put_the_preset_away() {
        let displays = displays();
        let mut aim = aim(&displays, "Banner 1200x630");
        key(&mut aim, Key::Size('1'));
        key(&mut aim, Key::Full);
        assert!(!aim.armed());
        assert_eq!(aim.selection.rect(), Some(LARGE));
        key(&mut aim, Key::Size('1'));
        assert_eq!(key(&mut aim, Key::Close), Some(Action::Cancel));
    }

    #[test]
    fn a_key_row_arms_its_preset_and_an_unknown_name_is_said_until_the_next_input() {
        let displays = displays();
        let mut aim = aim(&displays, "Banner 1200x630; Wide 16:9");
        assert!(aim.arm_named("banner"));
        // Picked by a key and not by a digit, so a digit is a new choice.
        key(&mut aim, Key::Size('2'));
        assert_eq!(aim.armed_frame(), Some(Rect::new(480, 270, 960, 540)));
        key(&mut aim, Key::Escape);

        assert!(!aim.arm_named("Gone"));
        assert!(!aim.armed());
        aim.event(Event::Move(Pt::new(5, 5), MODS, false));
        assert_eq!(aim.caption().unwrap(), "No size preset is called \"Gone\"");
        key(&mut aim, Key::Full);
        assert_eq!(aim.caption(), None);
    }
}
