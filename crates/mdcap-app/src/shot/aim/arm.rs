//! What a press on the picture does instead of selecting: placing a size preset, or drawing a
//! freeform outline.
//!
//! While something is armed there is no selection. The one that was up is kept, and `Esc`
//! brings it back.

use mdcap_capture::{Event, HINT_FREEFORM, HINT_POINTER, Key};
use mdcap_model::{
    geom::{Pt, Rect},
    outline::{Outline, Stroke},
    presets::{by_digit, by_name},
    settings::Preset,
};

use super::{Action, Aim, DragStart, click_distance};

/// The tool the next press uses.
pub(super) enum Tool {
    /// A preset that follows the pointer until a click places it. `digit` is the key that
    /// picked it, which may still turn out to be the first digit of a typed size.
    Preset {
        preset: Preset,
        digit: Option<char>,
        /// Where the pointer was when the preset was picked, until it has left that place.
        /// From then on the user is placing it and no longer typing.
        still_at: Option<Pt>,
    },
    /// A line drawn round what to capture.
    Outline(Stroke),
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

    pub fn presets(&self) -> &[Preset] {
        &self.presets
    }

    /// Arms the preset at a place of the list, from the mode bar's menu.
    pub fn arm_preset(&mut self, place: usize) {
        if let Some(preset) = self.presets.get(place).cloned() {
            self.disarm();
            self.arm(Tool::Preset {
                preset,
                digit: None,
                still_at: None,
            });
        }
    }

    /// Puts away what the next press would use. The selection that was up comes back.
    pub fn put_away(&mut self) {
        self.disarm();
    }

    /// Whether the next press draws an outline.
    pub fn drawing(&self) -> bool {
        matches!(
            &self.armed,
            Some(Armed {
                tool: Tool::Outline(_),
                ..
            })
        )
    }

    /// The preset in hand, as its measure.
    pub fn armed_size(&self) -> Option<String> {
        match &self.armed.as_ref()?.tool {
            Tool::Preset { preset, .. } => Some(crate::shot::chrome::measure(&preset.measure())),
            Tool::Outline(_) => None,
        }
    }

    /// What there is to say beside the pointer. A key that has nothing to do here says nothing.
    pub fn said(&self) -> Option<String> {
        let hint = self.hint.filter(|hint| {
            matches!(
                *hint,
                "No previous region"
                    | "Live capture unavailable"
                    | "Confirm again when the live frame is frozen"
                    | "The display was repainted. Confirm again"
                    | "Sharing is blocked: the display could not be repainted"
                    | "Colour copy failed"
                    | "Colour copied"
            )
        });
        self.caption().or_else(|| hint.map(Into::into))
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
            still_at: None,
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
            still_at: Some(self.pointer),
        });
        true
    }

    /// Arms the freeform outline. The live desktop has no shade that could show the line, so
    /// there it only says what to do first.
    pub(super) fn arm_outline(&mut self) {
        if self.showing_live() {
            self.note = Some("Freeze the picture with Tab before drawing an outline".into());
        } else {
            self.scrolling = false;
            self.arm(Tool::Outline(Stroke::default()));
        }
    }

    fn arm(&mut self, tool: Tool) {
        let before = self.state();
        self.selection.clear();
        self.rounded = None;
        self.window = None;
        self.repeat = None;
        self.freeform = None;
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

    /// Puts an outline away that was still to be drawn when the live desktop came up.
    pub(super) fn outline_cannot_be_drawn(&mut self) {
        if matches!(
            &self.armed,
            Some(Armed {
                tool: Tool::Outline(_),
                ..
            })
        ) {
            self.disarm();
        }
    }

    /// Whether a press uses a tool now, and no outline or selection is offered.
    pub fn armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Where a click would place the armed preset; `None` where it does not fit, and while a
    /// drag draws one of its shape instead.
    pub fn armed_frame(&self) -> Option<Rect> {
        let Tool::Preset { preset, .. } = &self.armed.as_ref()?.tool else {
            return None;
        };
        (!self.moved || self.down.is_none())
            .then(|| preset.frame(self.pointer, self.display_at(self.pointer)))
            .flatten()
    }

    /// The freeform line drawn so far, while the button is held.
    pub fn stroke(&self) -> Option<&[Pt]> {
        match &self.armed.as_ref()?.tool {
            Tool::Outline(stroke) if self.down.is_some() => Some(stroke.points()),
            _ => None,
        }
    }

    /// The outline that cuts the selection, moved and resized with it.
    pub fn cut(&self) -> Option<Outline> {
        Some(self.freeform.as_ref()?.fitted(self.selection.rect()?))
    }

    /// Says something beside the pointer until the next press or key.
    pub fn say(&mut self, note: Option<String>) {
        self.note = note;
    }

    /// What the overlay says beside the pointer about a key row or the armed tool.
    pub fn caption(&self) -> Option<String> {
        if self.note.is_some() {
            return self.note.clone();
        }
        match &self.armed.as_ref()?.tool {
            Tool::Preset { preset, .. } => preset
                .frame(self.pointer, self.display_at(self.pointer))
                .is_none()
                .then(|| format!("{} is larger than this display", preset.measure())),
            // The bar and the pointer say that a line is to be drawn.
            Tool::Outline(_) => None,
        }
    }

    /// Gives an event to the armed tool. `None` means the event is not the tool's.
    pub(super) fn armed_event(&mut self, event: Event) -> Option<Option<Action>> {
        let tool = &mut self.armed.as_mut()?.tool;
        let mut typing = false;
        let digit = match tool {
            Tool::Preset {
                digit, still_at, ..
            } => {
                if let Event::Move(at, ..) = event {
                    // A hand that types can shake the mouse by a pixel or two.
                    still_at.take_if(|from| !click_distance(*from, at));
                }
                typing = still_at.is_some();
                *digit
            }
            Tool::Outline(_) => None,
        };
        let drawing = matches!(tool, Tool::Outline(_));
        match event {
            Event::Down(at, _) => {
                self.pointer = at;
                self.moved = false;
                self.down = Some(at);
                self.press();
            }
            Event::Move(at, _, held) => {
                self.pointer = at;
                self.hover = self.target_at(at);
                if held {
                    self.pull();
                } else if self.down.is_some() {
                    // The release was lost. What was drawn stays; an unmoved press did nothing.
                    self.release(false);
                }
            }
            Event::Up(at, _) => {
                self.pointer = at;
                if self.down.is_some() {
                    self.pull();
                    self.release(true);
                }
            }
            Event::Key(Key::Enter) => {
                if !drawing {
                    self.release(true);
                }
            }
            Event::Right | Event::Key(Key::Escape | Key::Backspace) => self.disarm(),
            Event::Key(Key::Discard) if self.down.is_some() => self.disarm(),
            Event::Key(Key::Unavailable(HINT_FREEFORM)) => {
                self.disarm();
                if !drawing {
                    self.arm_outline();
                }
            }
            // The digit began a size after all: the selection that was up gets it. Once the
            // preset was taken somewhere, the digit of another preset picks that one instead.
            Event::Key(Key::Size(next))
                if digit.is_some() && (typing || by_digit(&self.presets, next).is_none()) =>
            {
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
            | Event::Key(
                Key::Close
                | Key::Discard
                | Key::Live
                | Key::Colour
                | Key::Swallow
                | Key::Unavailable(HINT_POINTER),
            ) => {
                return None;
            }
            // There is nothing to confirm, move or annotate yet.
            Event::Key(_) => {}
        }
        Some(None)
    }

    /// Begins what a press at the pointer does with the tool.
    fn press(&mut self) {
        let at = self.pointer;
        match self.armed.as_mut().map(|armed| &mut armed.tool) {
            Some(Tool::Preset { preset, .. }) => {
                if let Some(aspect) = preset.aspect() {
                    self.selection.begin_shaped_drag(at, aspect);
                }
            }
            Some(Tool::Outline(stroke)) => {
                *stroke = Stroke::default();
                stroke.push(at);
            }
            None => {}
        }
    }

    /// Follows the pointer with the button held. A line gets longer. An aspect preset draws a
    /// rectangle of its shape once the press has moved; a size has only one rectangle, which
    /// keeps following the pointer.
    fn pull(&mut self) {
        let (at, Some(down)) = (self.pointer, self.down) else {
            return;
        };
        match self.armed.as_mut().map(|armed| &mut armed.tool) {
            Some(Tool::Outline(stroke)) => stroke.push(at),
            Some(Tool::Preset { preset, .. })
                if preset.aspect().is_some() && (self.moved || !click_distance(down, at)) =>
            {
                self.moved = true;
                self.selection.drag_to(at, Default::default());
            }
            _ => {}
        }
    }

    /// Ends a press: keeps what was drawn, or on a click places the preset where the pointer
    /// is. A preset that does not fit there and a line that went round nothing stay armed.
    fn release(&mut self, click: bool) {
        let drawn = self.down.take().is_some() && self.moved;
        self.selection.end_drag();
        let Some(armed) = &self.armed else {
            return;
        };
        match &armed.tool {
            Tool::Outline(stroke) => {
                if let Some(outline) = stroke.close() {
                    self.selection.set_rect(Some(outline.bounds()));
                    self.freeform = Some(outline);
                    self.made();
                }
            }
            Tool::Preset { .. } if drawn => {
                if self.selection.rect().is_some() {
                    self.made();
                }
            }
            Tool::Preset { preset, .. } if click => {
                let display = self.display_at(self.pointer);
                if let Some(frame) = preset.frame(self.pointer, display) {
                    self.selection.place(frame, preset.aspect());
                    self.made();
                }
            }
            Tool::Preset { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use mdcap_capture::{Display, Modifiers};
    use mdcap_model::{keytable::Mode, presets::parse_list};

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
    fn once_the_pointer_has_moved_another_presets_digit_picks_that_preset() {
        let displays = displays();
        let up = Rect::new(10, 20, 30, 40);
        let picked = |x: i32| {
            let mut aim = aim(&displays, "Banner 1200x630; Wide 16:9");
            aim.selection.set_rect(Some(up));
            key(&mut aim, Key::Size('1'));
            aim.event(Event::Move(Pt::new(x, 540), MODS, false));
            aim
        };
        let mut moved = picked(1000);
        key(&mut moved, Key::Size('2'));
        assert_eq!(moved.size, "");
        assert_eq!(moved.armed_frame(), Some(Rect::new(520, 270, 960, 540)));
        // What was selected before the first preset is still kept behind the second.
        key(&mut moved, Key::Escape);
        assert_eq!(moved.selection.rect(), Some(up));

        // Also when the pointer has come back to where it was.
        let mut back = picked(1000);
        back.event(Event::Move(Pt::new(960, 540), MODS, false));
        key(&mut back, Key::Size('2'));
        assert!(back.armed());

        // Typed in one go, with the mouse shaking a little, it is a size.
        let mut typed = picked(962);
        key(&mut typed, Key::Size('2'));
        assert_eq!((typed.size.as_str(), typed.armed()), ("12", false));

        // A key that is no preset's can only go on with a size.
        for next in ['8', 'x'] {
            let mut moved = picked(1000);
            key(&mut moved, Key::Size(next));
            assert_eq!(moved.size, format!("1{next}"));
        }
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
        aim.event(Event::Up(Pt::new(260, 185), MODS));
        assert_eq!(aim.selection.rect(), Some(Rect::new(100, 100, 160, 90)));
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

    const O: Key = Key::Unavailable(HINT_FREEFORM);

    fn draw(aim: &mut Aim<'_>, points: &[(i32, i32)]) {
        let points: Vec<_> = points.iter().map(|&(x, y)| Pt::new(x, y)).collect();
        aim.event(Event::Down(points[0], MODS));
        for &at in &points[1..] {
            aim.event(Event::Move(at, MODS, true));
        }
        aim.event(Event::Up(points[points.len() - 1], MODS));
    }

    const TRIANGLE: [(i32, i32); 4] = [(100, 100), (300, 100), (200, 250), (110, 110)];

    #[test]
    fn a_line_round_something_selects_its_box_and_keeps_the_outline() {
        let displays = displays();
        let mut aim = aim(&displays, "");
        key(&mut aim, O);
        assert_eq!(aim.caption(), None);
        assert_eq!(aim.stroke(), None);
        aim.event(Event::Down(Pt::new(100, 100), MODS));
        aim.event(Event::Move(Pt::new(300, 100), MODS, true));
        assert!(aim.dragging());
        assert_eq!(aim.stroke().unwrap().len(), 2);
        assert_eq!(aim.caption(), None);
        key(&mut aim, Key::Escape);
        assert!(!aim.armed() && aim.cut().is_none());

        key(&mut aim, O);
        draw(&mut aim, &TRIANGLE);
        assert!(!aim.armed() && !aim.dragging());
        assert_eq!(aim.selection.rect(), Some(Rect::new(100, 100, 201, 151)));
        assert_eq!(aim.cut().unwrap().bounds(), Rect::new(100, 100, 201, 151));
        assert_eq!(key(&mut aim, Key::Enter), Some(Action::Copy));
    }

    #[test]
    fn a_line_round_nothing_leaves_the_tool_ready_and_o_puts_it_away() {
        let displays = displays();
        let mut aim = aim(&displays, "");
        let up = Rect::new(10, 20, 30, 40);
        aim.selection.set_rect(Some(up));
        key(&mut aim, O);
        click(&mut aim, 50, 50);
        draw(&mut aim, &[(0, 0), (60, 60), (120, 120)]);
        assert!(aim.armed() && aim.selection.rect().is_none());
        assert_eq!(key(&mut aim, Key::Enter), None);
        assert!(aim.armed());
        key(&mut aim, O);
        assert!(!aim.armed());
        assert_eq!(aim.selection.rect(), Some(up));
        // From a preset, O changes the tool and not the selection kept behind it.
        aim.offer_presets(parse_list("Banner 1200x630").unwrap());
        key(&mut aim, Key::Size('1'));
        key(&mut aim, O);
        assert_eq!(aim.armed_frame(), None);
        key(&mut aim, Key::Escape);
        assert_eq!(aim.selection.rect(), Some(up));
    }

    #[test]
    fn the_outline_follows_moves_and_resizes_and_ends_with_its_selection() {
        let displays = displays();
        let mut aim = aim(&displays, "");
        key(&mut aim, O);
        draw(&mut aim, &TRIANGLE);
        let drawn = aim.cut().unwrap();
        key(&mut aim, Key::Nudge(5, 0, false));
        key(&mut aim, Key::Nudge(0, 10, true));
        assert_eq!(aim.cut().unwrap().bounds(), Rect::new(105, 100, 201, 161));
        // A handle stretches it, and Esc during the drag brings the shape back.
        aim.event(Event::Down(Pt::new(306, 261), MODS));
        aim.event(Event::Move(Pt::new(506, 461), MODS, true));
        assert_eq!(aim.cut().unwrap().bounds(), Rect::new(105, 100, 401, 361));
        key(&mut aim, Key::Escape);
        assert_eq!(aim.cut().unwrap().bounds(), Rect::new(105, 100, 201, 161));
        // Space moves it whole.
        let space = Modifiers {
            space: true,
            ..MODS
        };
        aim.event(Event::Down(Pt::new(200, 150), space));
        aim.event(Event::Up(Pt::new(250, 150), space));
        assert_eq!(aim.cut().unwrap().bounds(), Rect::new(155, 100, 201, 161));
        // Back at the first size it is exactly what was drawn.
        aim.selection.set_rect(Some(drawn.bounds()));
        assert_eq!(aim.cut().unwrap(), drawn);

        for end in [
            Event::Key(Key::Full),
            Event::Key(Key::Window),
            Event::Key(Key::Escape),
        ] {
            let mut aim = self::aim(&displays, "");
            key(&mut aim, O);
            draw(&mut aim, &TRIANGLE);
            aim.event(end);
            assert_eq!(aim.cut(), None, "{end:?}");
        }
        // A new rectangle is a rectangle.
        aim.event(Event::Down(Pt::new(900, 900), MODS));
        aim.event(Event::Up(Pt::new(950, 960), MODS));
        assert_eq!(aim.selection.rect(), Some(Rect::new(900, 900, 50, 60)));
        assert_eq!(aim.cut(), None);
    }

    #[test]
    fn the_live_desktop_has_no_outline_to_draw() {
        let displays = displays();
        let mut aim = aim(&displays, "");
        key(&mut aim, O);
        aim.picture_live();
        assert!(!aim.armed());
        key(&mut aim, O);
        assert!(!aim.armed());
        assert!(aim.caption().unwrap().contains("Tab"));
    }

    #[test]
    fn the_recording_picker_ignores_the_key() {
        let displays = displays();
        let mut aim = Aim::new(LARGE, Pt::new(5, 5), &[], &displays, &Mode::Select);
        key(&mut aim, O);
        assert!(!aim.armed());
    }
}
