//! Event-driven aiming state. The caller supplies layout, pointer events and window order.

use mdcap_capture::{Display, Event, Key, Modifiers, Window};
use mdcap_model::{
    geom::{Pt, Rect},
    keytable::Mode,
    overlay::RepeatRegion,
    select::{DragMods, Hit, Selection, parse_size},
    snap::{edges_of, snap_edge},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Copy,
    CopyFile,
    Drag,
    Keep,
    Edit,
    Save,
    Cancel,
    DisplaysChanged,
    NoWindow,
    Quiet,
    Discard,
    Live,
    Colour,
}

impl Action {
    pub fn uses_selection(self) -> bool {
        matches!(
            self,
            Self::Copy
                | Self::CopyFile
                | Self::Drag
                | Self::Keep
                | Self::Save
                | Self::Quiet
                | Self::Edit
        )
    }
}

pub(super) struct Aim<'a> {
    pub selection: Selection,
    pub pointer: Pt,
    pub size: String,
    pub hint: Option<&'static str>,
    pub rounded: Option<mdcap_model::overlay::Rounded>,
    pub window: Option<(usize, u32)>,
    pub last: Option<RepeatRegion>,
    pub repeat: Option<RepeatRegion>,
    pub wants_last: bool,
    pub(crate) windows: &'a [Window],
    pub(crate) displays: &'a [Display],
    all: Rect,
    full: bool,
    down: Option<Pt>,
    handle: bool,
    moved: bool,
    inside: bool,
    edges: (Vec<i32>, Vec<i32>),
    before_drag: Option<DragStart>,
}

struct DragStart {
    selection: Selection,
    rounded: Option<mdcap_model::overlay::Rounded>,
    window: Option<(usize, u32)>,
    full: bool,
    repeat: Option<RepeatRegion>,
}

impl<'a> Aim<'a> {
    pub fn new(
        bounds: Rect,
        pointer: Pt,
        windows: &'a [Window],
        displays: &'a [Display],
        mode: &Mode,
    ) -> Self {
        let mut aim = Self {
            selection: Selection::new(bounds),
            pointer,
            size: String::new(),
            hint: None,
            rounded: None,
            window: None,
            last: None,
            repeat: None,
            wants_last: false,
            windows,
            displays,
            all: bounds,
            full: false,
            down: None,
            handle: false,
            moved: false,
            inside: false,
            edges: edges_of(&windows.iter().map(|window| window.rect).collect::<Vec<_>>()),
            before_drag: None,
        };
        match mode {
            Mode::Display => aim.pick_display(),
            Mode::AllDisplays => {
                aim.selection.set_rect(Some(bounds));
                aim.full = true;
            }
            _ => {}
        }
        aim
    }

    pub fn hover(&self) -> Option<&Window> {
        self.windows.iter().find(|window| {
            window.rect.contains(self.pointer) && window.pass_through != Some(self.pointer)
        })
    }

    pub fn dragging(&self) -> bool {
        self.down.is_some()
    }

    pub fn pick_window(&mut self) {
        self.full = false;
        self.repeat = None;
        let window = self.hover();
        let rounded = window.and_then(|window| window.rounded);
        let rect = window.and_then(|window| window.rect.intersect(self.all));
        self.window = window.map(|window| window.identity);
        self.rounded = rounded;
        self.selection.set_rect(rect);
    }

    pub fn pick_last(&mut self) {
        if let Some(region) = &self.last {
            self.rounded = None;
            self.window = None;
            self.full = false;
            self.selection.set_rect(Some(region.bounds));
            self.repeat = Some(region.clone());
            self.wants_last = false;
        } else {
            self.wants_last = true;
            self.hint = Some("No previous region");
        }
    }

    pub fn display_at(&self, point: Pt) -> Rect {
        self.displays
            .iter()
            .find(|display| display.rect.contains(point))
            .map_or(self.all, |display| display.rect)
    }

    /// Chooses the display at the corner, or the one holding most of a selection in a gap.
    pub fn control_display(&self, rect: Rect) -> Option<Display> {
        if let Some(region) = &self.repeat {
            return self
                .displays
                .iter()
                .copied()
                .filter_map(|display| {
                    let area: i64 = region
                        .pieces
                        .iter()
                        .filter_map(|part| part.intersect(display.rect))
                        .map(|part| i64::from(part.w) * i64::from(part.h))
                        .sum();
                    (area > 0).then_some((area, display))
                })
                .max_by_key(|(area, _)| *area)
                .map(|(_, display)| display);
        }
        self.displays
            .iter()
            .copied()
            .find(|d| d.rect.contains(Pt::new(rect.x, rect.y)))
            .or_else(|| {
                self.displays
                    .iter()
                    .copied()
                    .filter_map(|d| {
                        let area = d.rect.intersect(rect)?;
                        Some((i64::from(area.w) * i64::from(area.h), d))
                    })
                    .max_by_key(|(area, _)| *area)
                    .map(|(_, display)| display)
            })
    }

    fn pick_display(&mut self) {
        self.repeat = None;
        self.rounded = None;
        self.window = None;
        let rect = if self.full {
            self.all
        } else {
            self.display_at(self.pointer)
        };
        self.selection = Selection::new(self.all);
        self.selection.set_rect(Some(rect));
        self.full = true;
    }

    pub fn event(&mut self, event: Event) -> Option<Action> {
        if !matches!(event, Event::Wake | Event::Key(Key::Swallow)) {
            self.hint = None;
        }
        match event {
            Event::Close => return Some(Action::DisplaysChanged),
            Event::Wake => {}
            Event::Down(at, _) => {
                self.before_drag = Some(DragStart {
                    selection: self.selection,
                    rounded: self.rounded,
                    window: self.window,
                    full: self.full,
                    repeat: self.repeat.clone(),
                });
                self.pointer = at;
                self.size.clear();
                self.moved = false;
                self.inside = self.repeat.as_ref().map_or_else(
                    || self.selection.rect().is_some_and(|r| r.contains(at)),
                    |r| r.pieces.iter().any(|part| part.contains(at)),
                );
                self.down = Some(at);
                match self.selection.hit(at, 7) {
                    Hit::Handle(handle) => {
                        self.handle = true;
                        self.selection.begin_handle_drag(handle);
                    }
                    Hit::Inside | Hit::Outside => {
                        self.handle = false;
                        self.selection.begin_drag(at);
                    }
                }
            }
            Event::Move(at, mods, held) => {
                self.pointer = at;
                if held {
                    self.drag(at, mods);
                } else if self.down.take().is_some() {
                    self.selection.end_drag();
                    self.before_drag = None;
                }
            }
            Event::Up(at, mods) => {
                self.pointer = at;
                if let Some(down) = self.down {
                    if !self.moved && click_distance(down, at) {
                        self.selection.end_drag();
                        if !self.handle && !self.inside {
                            self.pick_window();
                        }
                    } else {
                        self.drag(at, mods);
                        self.selection.end_drag();
                    }
                }
                self.down = None;
                self.before_drag = None;
            }
            Event::Key(Key::Escape | Key::Discard) if self.dragging() => {
                if let Some(before) = self.before_drag.take() {
                    self.selection = before.selection;
                    self.rounded = before.rounded;
                    self.window = before.window;
                    self.full = before.full;
                    self.repeat = before.repeat;
                }
                self.down = None;
            }
            Event::Right | Event::Key(Key::Escape) => {
                if !self.size.is_empty() {
                    self.size.clear();
                } else if self.selection.rect().is_some() {
                    self.selection.clear();
                    self.repeat = None;
                    self.rounded = None;
                    self.window = None;
                    self.full = false;
                } else {
                    return Some(Action::Cancel);
                }
            }
            Event::Key(Key::Close) => return Some(Action::Cancel),
            Event::Key(Key::Discard) => return Some(Action::Discard),
            Event::Key(Key::Live) => return Some(Action::Live),
            Event::Key(Key::Colour) => return Some(Action::Colour),
            Event::Key(Key::LastRegion) => self.pick_last(),
            Event::Key(Key::Swallow) => {}
            // Keys reserved for features this version does not have do nothing in the
            // screenshot overlay (the recording picker reads S, R, P and T before this point).
            Event::Key(Key::Unavailable(_)) => {}
            Event::Key(Key::Window) => self.pick_window(),
            Event::Key(Key::Full) => self.pick_display(),
            Event::Key(Key::Nudge(dx, dy, resize)) => {
                self.repeat = None;
                self.rounded = None;
                self.window = None;
                if resize {
                    self.selection.resize(dx, dy);
                } else {
                    self.selection.nudge(dx, dy);
                }
            }
            // "x" only separates the two numbers of a typed size; as the first character it
            // would start a redaction, which this version does not have.
            Event::Key(Key::Size('x')) if self.size.is_empty() => {}
            Event::Key(Key::Size(c)) if self.size.len() < 24 => {
                self.size.push(c);
            }
            Event::Key(Key::Size(_)) => {}
            Event::Key(Key::Backspace) => {
                self.size.pop();
            }
            Event::Key(Key::Enter) if !self.size.is_empty() => {
                if let Some((w, h)) = parse_size(&self.size) {
                    if self.selection.rect().is_none() {
                        self.selection.set_rect(Some(Rect::new(
                            self.pointer.x,
                            self.pointer.y,
                            1,
                            1,
                        )));
                    }
                    self.rounded = None;
                    self.window = None;
                    self.repeat = None;
                    self.selection.set_size(w, h);
                    self.size.clear();
                }
            }
            Event::Key(Key::Copy | Key::Enter) => {
                return self
                    .selection
                    .rect()
                    .filter(|r| !r.is_empty())
                    .map(|_| Action::Copy);
            }
            Event::Key(Key::Edit) => {
                if self.selection.rect().is_none() {
                    self.pick_window();
                }
                return self.selection.rect().map(|_| Action::Edit);
            }
            Event::Key(Key::CopyFile) => {
                return self
                    .selection
                    .rect()
                    .filter(|r| !r.is_empty())
                    .map(|_| Action::CopyFile);
            }
            Event::Key(Key::Save) => {
                return self
                    .selection
                    .rect()
                    .filter(|r| !r.is_empty())
                    .map(|_| Action::Save);
            }
        }
        None
    }

    fn drag(&mut self, mut at: Pt, mods: Modifiers) {
        let Some(down) = self.down else {
            return;
        };
        if !self.moved && click_distance(down, at) {
            return;
        }
        self.rounded = None;
        self.window = None;
        self.repeat = None;
        self.moved = true;
        self.full = false;
        if !mods.ctrl && !mods.space {
            at.x = snap_edge(at.x, &self.edges.0, 8);
            at.y = snap_edge(at.y, &self.edges.1, 8);
        }
        if self.handle {
            self.selection.drag_handle(at);
        } else {
            self.selection
                .drag_to(at, DragMods::new(mods.shift, mods.space));
        }
    }
}

fn click_distance(a: Pt, b: Pt) -> bool {
    let dx = a.x.abs_diff(b.x);
    let dy = a.y.abs_diff(b.y);
    dx <= 3 && dy <= 3 && dx * dx + dy * dy <= 9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_escape_cancels_a_drag_or_resize_before_discarding() {
        let bounds = Rect::new(0, 0, 200, 150);
        let original = Rect::new(30, 30, 60, 50);
        let mut aim = Aim::new(bounds, Pt::new(30, 30), &[], &[], &Mode::Select);
        let mods = Modifiers {
            shift: true,
            ..Default::default()
        };
        for (start, key) in [
            (Pt::new(2, 2), Key::Escape),
            (Pt::new(30, 30), Key::Discard),
        ] {
            aim.selection.set_rect(Some(original));
            aim.event(Event::Down(start, mods));
            aim.event(Event::Move(Pt::new(14, 11), mods, true));
            assert_ne!(aim.selection.rect(), Some(original));
            assert_eq!(aim.event(Event::Key(key)), None);
            aim.event(Event::Up(start, mods));
            assert_eq!(aim.selection.rect(), Some(original));
        }
        assert_eq!(aim.event(Event::Key(Key::Discard)), Some(Action::Discard));
    }

    #[test]
    fn window_rounding_is_retained_for_a_pick_and_cleared_when_resized() {
        let bounds = Rect::new(0, 0, 200, 150);
        let frame = Rect::new(10, 10, 100, 100);
        let rounded = mdcap_model::overlay::Rounded { frame, radius: 8 };
        let windows = [Window {
            identity: (0, 0),
            rect: frame,
            pass_through: None,
            rounded: Some(rounded),
        }];
        let mut aim = Aim::new(bounds, Pt::new(20, 20), &windows, &[], &Mode::Select);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.rounded, Some(rounded));
        aim.event(Event::Key(Key::Nudge(1, 0, true)));
        assert_eq!(aim.rounded, None);
    }

    #[test]
    fn last_region_key_and_discard_are_distinct_from_ordinary_escape() {
        let bounds = Rect::new(0, 0, 200, 150);
        let mut aim = Aim::new(bounds, Pt::new(0, 0), &[], &[], &Mode::Select);
        aim.event(Event::Key(Key::LastRegion));
        assert!(aim.wants_last);
        let bounds = Rect::new(8, 9, 10, 11);
        aim.last = Some(RepeatRegion {
            pieces: vec![bounds],
            bounds,
        });
        aim.pick_last();
        assert_eq!(aim.selection.rect(), Some(bounds));
        assert_eq!(aim.event(Event::Key(Key::Discard)), Some(Action::Discard));
        assert_eq!(aim.event(Event::Key(Key::Escape)), None);
        assert_eq!(aim.event(Event::Key(Key::Escape)), Some(Action::Cancel));
    }

    #[test]
    fn window_and_exact_size_keep_their_within_desktop_origin_after_dragging_across_displays() {
        let left = Display {
            id: 0,
            rect: Rect::new(-600, 0, 600, 400),
            dpi: 144,
        };
        let right = Display {
            id: 0,
            rect: Rect::new(0, 100, 800, 500),
            dpi: 96,
        };
        let all = left.rect.union(right.rect);
        let window = Window {
            identity: (0, 0),
            rect: Rect::new(200, 170, 140, 130),
            pass_through: None,
            rounded: None,
        };
        let windows = [window];
        let displays = [left, right];
        let mut aim = Aim::new(all, Pt::new(-300, 30), &windows, &displays, &Mode::Select);
        let mods = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        aim.event(Event::Down(Pt::new(-300, 130), mods));
        aim.event(Event::Up(Pt::new(500, 300), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(-300, 130, 800, 170)));
        aim.event(Event::Move(Pt::new(230, 210), mods, false));
        assert_eq!(aim.hover().unwrap().rect, windows[0].rect);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.selection.rect(), Some(windows[0].rect));
        for c in "700x100".chars() {
            aim.event(Event::Key(Key::Size(c)));
        }
        assert_eq!(aim.event(Event::Key(Key::Enter)), None);
        assert_eq!(aim.selection.rect(), Some(Rect::new(200, 170, 600, 100)));
        aim.event(Event::Key(Key::Full));
        aim.event(Event::Key(Key::Full));
        aim.event(Event::Down(Pt::new(-70, 210), mods));
        aim.event(Event::Up(Pt::new(-68, 212), mods));
        assert_eq!(aim.selection.rect(), Some(all));
        assert!(!aim.dragging());
    }

    #[test]
    fn the_toolbar_goes_to_the_largest_intersection_when_the_corner_is_in_a_gap() {
        let left = Display {
            id: 0,
            rect: Rect::new(-200, 50, 200, 200),
            dpi: 144,
        };
        let right = Display {
            id: 0,
            rect: Rect::new(0, 0, 400, 250),
            dpi: 96,
        };
        let displays = [left, right];
        let all = left.rect.union(right.rect);
        let aim = Aim::new(all, Pt::new(100, 10), &[], &displays, &Mode::Display);
        assert_eq!(aim.display_at(Pt::new(-1, 0)), all);
        assert_eq!(
            aim.control_display(Rect::new(-40, 0, 200, 200)),
            Some(right)
        );
        assert_eq!(
            aim.control_display(Rect::new(-40, 60, 200, 200)),
            Some(left)
        );
        assert_eq!(aim.control_display(Rect::new(-40, 0, 30, 40)), None);
    }

    #[test]
    fn clicks_allow_three_pixels_of_jitter_and_layered_hit_testing_breaks_z_order_ties() {
        let bounds = Rect::new(0, 0, 300, 200);
        let click = Pt::new(10, 11);
        let seen = Pt::new(13, 11);
        let windows = [
            Window {
                identity: (0, 0),
                rect: Rect::new(0, 0, 100, 80),
                pass_through: Some(seen),
                rounded: None,
            },
            Window {
                identity: (0, 0),
                rect: Rect::new(0, 0, 200, 150),
                pass_through: None,
                rounded: None,
            },
        ];
        let mut aim = Aim::new(bounds, click, &windows, &[], &Mode::Window);
        let mods = Modifiers::default();
        aim.event(Event::Down(click, mods));
        aim.event(Event::Move(Pt::new(12, 12), mods, true));
        aim.event(Event::Up(seen, mods));
        assert_eq!(aim.selection.rect(), Some(windows[1].rect));
        aim.event(Event::Right);
        aim.event(Event::Down(click, mods));
        aim.event(Event::Up(Pt::new(14, 12), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(10, 11, 4, 1)));
    }

    #[test]
    fn keys_of_features_this_version_lacks_do_nothing_in_the_screenshot_overlay() {
        let bounds = Rect::new(0, 0, 400, 300);
        let mut aim = Aim::new(bounds, Pt::new(40, 40), &[], &[], &Mode::Select);
        for label in [
            "Freeform",
            "Ellipse",
            "Pen",
            "Highlighter",
            "Step marker",
            "Callout",
            "Spotlight",
            "Magnifier",
            "Measure",
            "Colour picker",
            "Crop tool",
            "Delete annotation",
            "Save as",
            "Pin",
            "Recognise text",
            "Select text",
            "Undo",
            "Redo",
            "Line",
            "Redact",
            "Window alone and arrow",
            "Full screen shortcut",
            "Set drawing colour",
            mdcap_capture::HINT_SOUND,
            mdcap_capture::HINT_RATE,
            mdcap_capture::HINT_POINTER,
            mdcap_capture::HINT_COUNTDOWN,
        ] {
            assert_eq!(
                aim.event(Event::Key(Key::Unavailable(label))),
                None,
                "{label}"
            );
            assert_eq!(aim.hint, None, "{label}");
        }
        // "x" cannot start a size; a digit starts one without any flash; "x" then separates.
        aim.event(Event::Key(Key::Size('x')));
        assert!(aim.size.is_empty());
        assert_eq!(aim.hint, None);
        for c in ['6', '4', '0', 'x', '4', '8', '0'] {
            aim.event(Event::Key(Key::Size(c)));
        }
        assert_eq!(aim.size, "640x480");
        assert_eq!(aim.hint, None);
    }

    #[test]
    fn modifiers_and_command_events_are_reduced_without_system_input() {
        let boundary = Rect::new(0, 0, 400, 300);
        let windows = [Window {
            identity: (0, 0),
            rect: Rect::new(70, 70, 80, 80),
            pass_through: None,
            rounded: None,
        }];
        let mut aim = Aim::new(boundary, Pt::new(40, 40), &windows, &[], &Mode::Select);
        let normal = Modifiers::default();
        aim.event(Event::Down(Pt::new(40, 40), normal));
        assert!(aim.dragging());
        aim.event(Event::Move(Pt::new(66, 64), normal, true));
        assert_eq!(aim.selection.rect(), Some(Rect::new(40, 40, 30, 30)));
        aim.event(Event::Up(
            Pt::new(66, 64),
            Modifiers {
                ctrl: true,
                ..normal
            },
        ));
        assert_eq!(aim.selection.rect(), Some(Rect::new(40, 40, 26, 24)));
        aim.event(Event::Key(Key::Nudge(1, 0, false)));
        aim.event(Event::Key(Key::Nudge(1, 0, true)));
        assert_eq!(aim.selection.rect(), Some(Rect::new(41, 40, 27, 24)));
        assert_eq!(aim.event(Event::Key(Key::CopyFile)), Some(Action::CopyFile));
        assert_eq!(aim.event(Event::Key(Key::Save)), Some(Action::Save));
        aim.event(Event::Key(Key::Swallow));
        aim.event(Event::Key(Key::Size('5')));
        assert_eq!(aim.size, "5");
        assert_eq!(aim.hint, None);
        aim.event(Event::Key(Key::Backspace));
        assert!(aim.size.is_empty());
        assert_eq!(aim.event(Event::Close), Some(Action::DisplaysChanged));
        assert_eq!(aim.event(Event::Key(Key::Close)), Some(Action::Cancel));
        assert!(!Action::NoWindow.uses_selection());
        assert!(Action::Quiet.uses_selection());
    }

    #[test]
    fn a_drag_can_be_resized_then_confirmed_and_escape_goes_back() {
        let mut aim = Aim::new(
            Rect::new(-200, 0, 400, 300),
            Pt::new(0, 0),
            &[],
            &[],
            &Mode::Select,
        );
        let mods = Modifiers::default();
        aim.event(Event::Down(Pt::new(-100, 20), mods));
        aim.event(Event::Up(Pt::new(20, 90), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(-100, 20, 120, 70)));
        aim.event(Event::Down(Pt::new(20, 90), mods));
        aim.event(Event::Up(Pt::new(50, 110), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(-100, 20, 150, 90)));
        assert_eq!(aim.event(Event::Key(Key::Enter)), Some(Action::Copy));
        assert_eq!(aim.event(Event::Key(Key::Escape)), None);
        assert_eq!(aim.event(Event::Key(Key::Escape)), Some(Action::Cancel));
    }

    #[test]
    fn a_window_hit_uses_z_order_and_the_second_full_key_uses_all_displays() {
        let left = Display {
            id: 0,
            rect: Rect::new(-800, 0, 800, 600),
            dpi: 144,
        };
        let right = Display {
            id: 0,
            rect: Rect::new(0, 0, 1200, 900),
            dpi: 96,
        };
        let displays = [left, right];
        let top = Rect::new(-40, 30, 80, 70);
        let windows = [
            Window {
                identity: (0, 0),
                rect: top,
                pass_through: None,
                rounded: None,
            },
            Window {
                identity: (0, 0),
                rect: right.rect,
                pass_through: None,
                rounded: None,
            },
        ];
        let all = left.rect.union(right.rect);
        let point = Pt::new(15, 45);
        let mut aim = Aim::new(all, point, &windows, &displays, &Mode::Window);
        aim.event(Event::Down(point, Modifiers::default()));
        aim.event(Event::Up(point, Modifiers::default()));
        assert_eq!(aim.selection.rect(), Some(top));
        aim.event(Event::Move(Pt::new(-90, 10), Modifiers::default(), false));
        aim.event(Event::Key(Key::Full));
        assert_eq!(aim.selection.rect(), Some(left.rect));
        aim.event(Event::Key(Key::Full));
        assert_eq!(aim.selection.rect(), Some(all));
    }
}
