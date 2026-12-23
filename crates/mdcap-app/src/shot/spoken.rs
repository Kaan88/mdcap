//! What a screen reader is told of the overlay: how it stands, and the names of its panels.
//! [`mdcap_capture::Spoken`] says when and how it is heard.

use mdcap_capture::{Overlay, Spoken};
use mdcap_draw::{
    spoken::{self, panel},
    toolbar::Art,
};
use mdcap_model::geom::Rect;

use super::{super::Aim, Edit};

const TITLE: &str = "mdcap screenshot";
/// The caption the text mode's row has until the text is there.
const READING: &str = "Reading the text\u{2026}";

impl Edit {
    /// Tells the overlay's windows what they are now. `hint` is what the overlay says beside the
    /// pointer, `live` whether the desktop shows through it.
    pub fn spoken(&self, overlay: &Overlay<'_>, aim: &Aim<'_>, hint: Option<&str>, live: bool) {
        // Names that change with every move of a drag would only be noise.
        if !aim.dragging() {
            overlay.spoken(&self.words(aim, hint, live));
        }
    }

    fn words(&self, aim: &Aim<'_>, hint: Option<&str>, live: bool) -> Spoken {
        let selected = aim.selection.rect();
        let mut spoken = Spoken {
            title: TITLE,
            stage: match selected {
                Some(_) => "selected",
                None if live => "live, select an area",
                None => "select an area",
            },
            detail: selected.map_or_else(String::new, size),
            said: self.note.as_deref().or(hint).map(spoken::sentences),
            panels: Vec::new(),
        };
        // On the live desktop, and before anything is selected, there are no panels.
        if live {
            return spoken;
        }
        let Some((bar, _, _)) = Self::panel(aim) else {
            return spoken;
        };
        spoken.panels.push((bar.rect(), spoken::delivery()));
        if let Some(([(options, row), (tools, items)], _)) = self.strips(aim) {
            let title = if self.text.is_some() {
                let reading = row
                    .items()
                    .any(|(item, _)| item.art == Art::Caption(READING.into()));
                spoken.stage = if reading {
                    "reading the text"
                } else {
                    "text shown"
                };
                spoken.detail.clear();
                spoken::TEXT
            } else {
                spoken::OPTIONS
            };
            let names = |strip: &mdcap_draw::toolbar::Strip<_>, title| {
                panel(title, strip.items().map(|(item, _)| item))
            };
            spoken.panels.push((options, names(&row, title)));
            spoken.panels.push((tools, names(&items, spoken::TOOLS)));
        }
        spoken.panels.extend(self.card_words(aim));
        spoken
    }

    /// The card of a code: all it says, then its buttons.
    fn card_words(&self, aim: &Aim<'_>) -> Option<(Rect, String)> {
        let (rect, view) = self.card_place(aim)?;
        let mut title = format!("{}, {}: {}", spoken::CODE, view.title, view.rows.concat());
        for more in [view.host.join(" "), view.warnings.join(" ")] {
            if !more.is_empty() {
                title = format!("{title}. {more}");
            }
        }
        Some((
            rect,
            panel(&title, view.strip.items().map(|(item, _)| item)),
        ))
    }
}

/// A size as the overlay writes it.
pub(super) fn size(rect: Rect) -> String {
    format!("{} \u{d7} {}", rect.w, rect.h)
}

#[cfg(test)]
mod tests {
    use mdcap_capture::{
        Capture, Clock, Display, EarlyKeys, Event, Key, Modifiers, activation_count, window_names,
    };
    use mdcap_draw::Draw;
    use mdcap_model::{geom::Pt, keytable::Mode};

    use super::{super::super::live, *};
    use crate::annotation::{Command, Tool};

    fn aim(displays: &[Display]) -> Aim<'_> {
        Aim::new(
            displays[0].rect,
            Pt::new(300, 200),
            &[],
            displays,
            &Mode::Select,
        )
    }

    #[test]
    fn the_overlay_says_how_it_stands_and_what_its_panels_hold() {
        let displays = [Display {
            rect: Rect::new(0, 0, 1920, 1080),
            dpi: 96,
            id: 0,
        }];
        let mut aim = aim(&displays);
        let mut edit = Edit::new();
        let first = edit.words(&aim, None, false);
        assert_eq!((first.stage, first.panels.len()), ("select an area", 0));
        aim.selection.set_rect(Some(Rect::new(300, 200, 780, 352)));
        edit.session.command(Command::Tool(Tool::Arrow));
        let spoken = edit.words(&aim, Some("Colour copied"), false);
        assert_eq!(spoken.stage, "selected");
        assert_eq!(spoken.detail, "780 \u{d7} 352");
        assert_eq!(spoken.said.as_deref(), Some("Colour copied"));
        let names: Vec<&str> = spoken
            .panels
            .iter()
            .map(|(_, name)| name.as_str())
            .collect();
        assert_eq!(names[0], "mdcap capture actions: Copy, Save, Close");
        assert!(names[1].starts_with("mdcap capture options: "));
        assert!(names[2].starts_with("mdcap capture tools: "));
        assert!(names[2].contains("Arrow (selected)"), "{}", names[2]);
        assert!(names[2].contains("Pin to the screen"), "{}", names[2]);
        // What cannot be used is not listed, and no key is read out.
        assert!(!names[2].contains("Undo") && !names[2].contains('\u{b7}'));
        // A reason comes before a hint.
        edit.note = Some("Undo your marks first".into());
        let spoken = edit.words(&aim, Some("Colour copied"), false);
        assert_eq!(spoken.said.as_deref(), Some("Undo your marks first"));
        // The live desktop has no panels.
        assert!(edit.words(&aim, None, true).panels.is_empty());
    }

    #[test]
    #[ignore = "opens the overlay on the desktop"]
    fn live_overlay_windows_are_named_after_its_state() {
        let clock = Clock::new().unwrap();
        let capture = Capture::take(clock).unwrap();
        capture.flush(clock).unwrap();
        let displays = [mdcap_capture::displays().unwrap()[0]];
        let display = displays[0].rect;
        let mut overlay =
            Overlay::open(&capture, &[display], clock, EarlyKeys::register(false)).unwrap();
        let mut aim = aim(&displays);
        let mut edit = Edit::new();
        let mut draw = Draw::new(true);
        let view = live::LiveAim::default();
        let activations = activation_count();
        let mut names = |aim: &mut Aim<'_>, edit: &Edit| {
            super::super::super::paint(&mut overlay, aim, &mut draw, false, None, (&view, edit))
                .unwrap();
            window_names()
        };
        assert_eq!(names(&mut aim, &edit), ["mdcap screenshot: select an area"]);
        aim.selection.set_rect(Some(Rect::new(300, 200, 420, 200)));
        let shown = names(&mut aim, &edit);
        for start in [
            "mdcap screenshot: selected 420 \u{d7} 200",
            "mdcap capture actions: Copy, Save, Close",
            "mdcap capture options",
            "mdcap capture tools: ",
        ] {
            let found = shown.iter().filter(|name| name.starts_with(start)).count();
            assert_eq!(found, 1, "{start} in {shown:?}");
        }
        edit.session.command(Command::Tool(Tool::Pen));
        let shown = names(&mut aim, &edit);
        assert!(
            shown.iter().any(|name| name.contains("Pen (selected)")),
            "{shown:?}"
        );
        // A drag keeps the last names, and the end of it brings the new size.
        let mods = Modifiers::default();
        for event in [
            Event::Key(Key::Escape),
            Event::Down(Pt::new(100, 100), mods),
            Event::Move(Pt::new(200, 180), mods, true),
        ] {
            aim.event(event);
        }
        assert!(aim.dragging());
        let during = names(&mut aim, &edit);
        aim.event(Event::Up(Pt::new(200, 180), mods));
        assert_ne!(names(&mut aim, &edit), during);
        assert_eq!(activation_count(), activations);
    }
}
