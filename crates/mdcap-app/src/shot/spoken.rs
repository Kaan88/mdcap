//! What a screen reader is told of the overlay: how it stands, and the names of its panels.
//! [`mdcap_capture::Spoken`] says when and how it is heard.

use mdcap_capture::{Overlay, Spoken};
use mdcap_draw::spoken::{self, panel};
use mdcap_model::geom::Rect;

use super::{
    super::{Aim, chrome::Chrome},
    Edit,
};

const TITLE: &str = "mdcap screenshot";

impl Edit {
    /// Tells the overlay's windows what they are now, after `chrome` was laid out and shown.
    /// `live` is that the desktop shows through.
    pub fn spoken(&self, overlay: &Overlay<'_>, aim: &Aim<'_>, chrome: &Chrome, live: bool) {
        // Names that change with every move of a drag would only be noise.
        if !aim.dragging() {
            overlay.spoken(&self.words(aim, chrome, live));
        }
    }

    fn words(&self, aim: &Aim<'_>, chrome: &Chrome, live: bool) -> Spoken {
        let selected = aim.selection.rect();
        let text = self.text_view();
        let (stage, detail) = match (selected, &text) {
            (_, Some(view)) if view.reading => ("reading the text", String::new()),
            (_, Some(_)) => ("text shown", String::new()),
            (Some(rect), None) => ("selected", size(rect)),
            (None, _) if live => ("live, select an area", String::new()),
            (None, _) if aim.scrolling => ("select what to scroll", String::new()),
            (None, _) => ("select an area", String::new()),
        };
        let said = self.note().map(String::from).or_else(|| aim.said());
        let title = if text.is_some() {
            spoken::TEXT
        } else {
            spoken::MODES
        };
        let mut panels = chrome.spoken(title);
        panels.extend(self.card_words(aim));
        Spoken {
            title: TITLE,
            stage,
            detail,
            said: said.as_deref().map(spoken::sentences),
            panels,
        }
    }

    /// The card of a code: all it says, then its buttons.
    fn card_words(&self, aim: &Aim<'_>) -> Option<(Rect, String)> {
        let (screen, view) = self.text_card(aim)?;
        let mut title = format!("{}, {}: {}", spoken::CODE, view.title, view.rows.concat());
        for more in [view.host.join(" "), view.warnings.join(" ")] {
            if !more.is_empty() {
                title = format!("{title}. {more}");
            }
        }
        Some((
            screen.device(view.rect),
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

    use super::{
        super::super::{
            chrome::{Host, Stage},
            live,
            scene::{View, scene},
        },
        *,
    };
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

    /// What is said of the overlay as it would be painted now.
    fn said(edit: &Edit, aim: &Aim<'_>, chrome: &mut Chrome, live: bool) -> Spoken {
        let view = View {
            live,
            quiet: false,
            annotation: !live,
        };
        let mut draw = Draw::new(true);
        let about = (view, None, aim.said());
        scene(&mut draw, aim, &Host::Shot(edit), chrome, about, |_| None);
        edit.words(aim, chrome, live)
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
        let mut chrome = Chrome::after(None);
        chrome.stage = Stage::FULL;
        let first = said(&edit, &aim, &mut chrome, false);
        assert_eq!(first.stage, "select an area");
        assert_eq!(
            first.panels[0].1,
            "mdcap capture modes: Region (selected), Window, Whole screen, Freeform, \
             Scrolling capture, Size, Delay, Screenshot (selected), Recording"
        );
        aim.aim_to_scroll();
        let scrolling = said(&edit, &aim, &mut chrome, false);
        assert_eq!(scrolling.stage, "select what to scroll");
        assert!(
            scrolling.panels[0]
                .1
                .contains("Scrolling capture (selected)")
        );
        aim.outline_windows(false);

        aim.selection.set_rect(Some(Rect::new(300, 200, 780, 352)));
        edit.session.command(Command::Tool(Tool::Arrow));
        aim.say(Some("Colour copied".into()));
        let spoken = said(&edit, &aim, &mut chrome, false);
        assert_eq!(spoken.stage, "selected");
        assert_eq!(spoken.detail, "780 \u{d7} 352");
        assert_eq!(spoken.said.as_deref(), Some("Colour copied"));
        let [(_, dock)] = &spoken.panels[..] else {
            panic!("{:?}", spoken.panels)
        };
        assert!(dock.starts_with("mdcap capture tools: "), "{dock}");
        for name in [
            "Arrow (selected)",
            "Pin",
            "Copy text",
            "Save",
            "Copy",
            "Close",
        ] {
            assert!(
                dock.split(": ")
                    .nth(1)
                    .unwrap()
                    .split(", ")
                    .any(|n| n == name),
                "{name} in {dock}"
            );
        }
        // What cannot be used is not listed, and no key is read out.
        assert!(!dock.contains("Undo") && !dock.contains('\u{b7}'));
        // A reason comes before a hint.
        edit.note = Some("Undo your marks first".into());
        let spoken = said(&edit, &aim, &mut chrome, false);
        assert_eq!(spoken.said.as_deref(), Some("Undo your marks first"));
        // The live desktop has no panels.
        assert!(said(&edit, &aim, &mut chrome, true).panels.is_empty());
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
        let mut chrome = Chrome::after(None);
        chrome.stage = Stage::FULL;
        let mut names = |aim: &mut Aim<'_>, edit: &Edit| {
            super::super::super::paint(
                &mut overlay,
                aim,
                &mut draw,
                false,
                &mut chrome,
                (&view, edit),
            )
            .unwrap();
            window_names()
        };
        let first = names(&mut aim, &edit);
        for start in ["mdcap screenshot: select an area", "mdcap capture modes: "] {
            let found = first.iter().filter(|name| name.starts_with(start)).count();
            assert_eq!(found, 1, "{start} in {first:?}");
        }
        aim.selection.set_rect(Some(Rect::new(300, 200, 420, 200)));
        let shown = names(&mut aim, &edit);
        for start in [
            "mdcap screenshot: selected 420 \u{d7} 200",
            "mdcap capture tools: ",
        ] {
            let found = shown.iter().filter(|name| name.starts_with(start)).count();
            assert_eq!(found, 1, "{start} in {shown:?}");
        }
        assert!(!shown.iter().any(|name| name.contains("capture modes")));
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
