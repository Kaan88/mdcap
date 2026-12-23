//! What a panel says of itself in words. The panels never take the focus, so a screen reader
//! has no controls to walk through: each panel is one window, and its name lists what is on it.
//!
//! The words come from the same parts the panel is drawn from ([`Bar::parts`], [`Dock::items`]
//! and the rows of a menu), so a name cannot say something the panel does not show.

use mdshared_ui::menu;

use crate::{
    bar::{Bar, Part},
    dock::{self, Dock},
    look::Cell,
    toolbar::{Art, Item},
};

/// The names of the panels, before the list of their controls.
pub const TOOLS: &str = "mdcap capture tools";
pub const MODES: &str = "mdcap capture modes";
pub const TEXT: &str = "mdcap text tools";
pub const CODE: &str = "mdcap code";
pub const RECORD_OPTIONS: &str = "mdcap recording options";
pub const RECORDING: &str = "mdcap recording controls";
pub const SCROLLING: &str = "mdcap scrolling capture controls";
pub const PAGE: &str = "mdcap scrolled page actions";
pub const MENU: &str = "mdcap menu";

/// Words of the screen as they are read out: what the dot parts are sentences of their own.
pub fn sentences(text: &str) -> String {
    text.replace(" \u{b7} ", ". ")
}

/// The part of a tip before its key: "Arrow · A" is "Arrow".
pub fn before_key(tip: &str) -> &str {
    tip.split('\u{b7}').next().unwrap_or_default().trim()
}

/// What one item is called. A label that is only a number or a letter needs its tip.
fn word<K>(item: &Item<K>) -> &str {
    match &item.art {
        Art::Text(label) | Art::Button { label, .. }
            if item.tip.is_empty() || label.chars().filter(|c| c.is_alphabetic()).count() > 1 =>
        {
            label
        }
        Art::Caption(_) => "",
        _ => before_key(&item.tip),
    }
}

fn list(title: &str, words: impl IntoIterator<Item = (String, bool)>) -> String {
    let words: Vec<String> = words
        .into_iter()
        .filter(|(word, _)| !word.is_empty())
        .map(|(word, on)| {
            if on {
                format!("{word} (selected)")
            } else {
                word
            }
        })
        .collect();
    if words.is_empty() {
        title.to_owned()
    } else {
        format!("{title}: {}", words.join(", "))
    }
}

/// A panel's name: its title and what can be used on it now, in order, with what is chosen.
pub fn panel<'a, K: 'a>(title: &str, items: impl IntoIterator<Item = &'a Item<K>>) -> String {
    list(
        title,
        items
            .into_iter()
            .filter(|item| item.enabled)
            .map(|item| (word(item).to_owned(), item.on)),
    )
}

/// The dock's name. The tools behind "More tools" are its menu's; the options of the tool in use
/// come after the tools and what is done with the capture, wherever their row is.
pub fn dock<K: Copy + PartialEq>(title: &str, dock: &Dock<K>) -> String {
    let options = |part| matches!(part, dock::Part::Option | dock::Part::Flyout);
    let (options, tools): (Vec<_>, Vec<_>) = dock.items().partition(|placed| options(placed.part));
    panel(
        title,
        tools.into_iter().chain(options).map(|placed| &placed.item),
    )
}

/// A bar's name. A value is said with what it is of: "Rate" is on no bar, "60 fps" is.
pub fn bar<K: Copy + PartialEq>(title: &str, bar: &Bar<K>) -> String {
    let on = |state: &Cell| matches!(state, Cell::On | Cell::Red);
    let words = bar.parts().iter().flat_map(|placed| match &placed.part {
        Part::Cell { state, .. } | Part::Value { state, .. } if *state == Cell::Off => Vec::new(),
        Part::Cell { state, tip, .. } => vec![(before_key(tip).to_owned(), on(state))],
        Part::Value {
            label, state, tip, ..
        } => {
            let name = before_key(tip);
            let word = if name.is_empty() || name.contains(label.as_str()) {
                name.to_owned()
            } else {
                format!("{name}: {label}")
            };
            vec![(
                if word.is_empty() { label.clone() } else { word },
                on(state),
            )]
        }
        Part::Button { label, .. } => vec![(label.clone(), false)],
        Part::Switch { tips, second, .. } => {
            vec![(tips[0].to_owned(), !second), (tips[1].to_owned(), *second)]
        }
        _ => Vec::new(),
    });
    list(title, words)
}

/// An open menu's name: its rows, with the one the arrow keys are on.
pub fn menu<T: Clone>(menu: &menu::Menu<T>) -> String {
    let at = menu.hover;
    let rows = menu.items.iter().enumerate();
    list(
        MENU,
        rows.filter(|(_, row)| row.enabled)
            .map(|(i, row)| (row.label.to_string(), at == Some(i))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bar::Fill,
        chooser::chooser,
        modes::{Mode, Modes},
        toolbar::Item,
    };
    use mdcap_model::recording::{Codec, Options, Sound};
    use mdshared_ui::gfx::{Face, Rect};
    use mdshared_ui::glyph;

    fn measure(_: Face, size: f32, words: &str) -> f32 {
        words.chars().count() as f32 * size * 0.6
    }

    #[test]
    fn a_panel_lists_what_can_be_used_and_what_is_chosen() {
        let items = [
            Item::caption("Width"),
            Item::icon(1, glyph::COPY, "Arrow \u{b7} A").on(true),
            Item::swatch(2, [255, 0, 0], "Red"),
            Item::text(3, "4", "Width 4"),
            Item::text(4, "Auto", "Let mdcap turn the wheel \u{b7} A"),
            Item::icon(5, glyph::SAVE, "Undo  \u{b7}  Ctrl+Z").enabled(false),
            Item::button(6, None, "Copy", true, ""),
        ];
        assert_eq!(
            panel(TOOLS, &items),
            "mdcap capture tools: Arrow (selected), Red, Width 4, Auto, Copy"
        );
        assert_eq!(panel::<u8>(TOOLS, []), TOOLS);
        assert_eq!(
            sentences("Lost the place \u{b7} Scroll back up a little"),
            "Lost the place. Scroll back up a little"
        );
    }

    #[test]
    fn the_mode_bar_says_what_a_drag_would_do() {
        let modes = Modes {
            mode: Mode::Window,
            size: Some("1280 \u{d7} 720".into()),
            delay: None,
            video: false,
        };
        let area = Rect::new(0., 0., 1920., 1080.);
        let words = bar(MODES, &modes.layout(area, measure));
        assert!(
            words.starts_with("mdcap capture modes: Region, Window (selected), Whole screen, "),
            "{words}"
        );
        assert!(
            words.contains("Size: 1280 \u{d7} 720 (selected), Delay, "),
            "{words}"
        );
        assert!(
            words.ends_with("Screenshot (selected), Recording"),
            "{words}"
        );
        // What a recording cannot do is not read out.
        let video = Modes {
            video: true,
            mode: Mode::Region,
            ..modes
        };
        let words = bar(MODES, &video.layout(area, measure));
        assert!(!words.contains("Freeform") && words.ends_with("Recording (selected)"));
    }

    #[test]
    fn the_recording_options_say_what_is_on() {
        let mut options = Options {
            sound: Sound::System,
            countdown: true,
            codec: Codec::Hevc,
            ..Options::default()
        };
        let words = |options: &Options, hdr| {
            bar(
                RECORD_OPTIONS,
                &chooser(options, hdr, 4000., measure).unwrap(),
            )
        };
        let said = words(&options, false);
        assert!(
            said.starts_with("mdcap recording options: Sound: System sound, "),
            "{said}"
        );
        assert!(
            said.contains("Counts 3, 2, 1 first: 3 s (selected), Format: HEVC, "),
            "{said}"
        );
        assert!(
            !said.contains("HDR") && said.ends_with("Record, Close"),
            "{said}"
        );
        options.sound = Sound::Off;
        let said = words(&options, true);
        assert!(
            said.contains(": Sound: No sound, ") && said.contains("Keep HDR, "),
            "{said}"
        );
    }

    #[test]
    fn a_menu_says_its_rows_and_where_the_arrow_keys_are() {
        let rows = vec![
            menu::Item::new(1, "Copy as a file"),
            menu::Item::new(2, "Pin").enabled(false),
            menu::Item::new(3, "Discard"),
        ];
        let mut open = menu::Menu::new(rows, 0., 0., false);
        assert_eq!(super::menu(&open), "mdcap menu: Copy as a file, Discard");
        open.highlight(2);
        assert_eq!(
            super::menu(&open),
            "mdcap menu: Copy as a file, Discard (selected)"
        );
    }

    #[test]
    fn a_bars_words_are_not_controls() {
        let parts = vec![
            Part::words("Text", Face::Semibold, 13., crate::bar::Ink::Text),
            Part::Button {
                key: 1,
                icon: None,
                label: "Done".into(),
                fill: Fill::Primary,
                tip: "Done \u{b7} Enter".into(),
            },
            Part::Cell {
                key: 2,
                icon: glyph::CLOSE,
                state: Cell::Off,
                tip: "Close".into(),
            },
        ];
        assert_eq!(
            bar(SCROLLING, &Bar::new(parts, measure)),
            format!("{SCROLLING}: Done")
        );
    }

    #[test]
    fn the_bars_of_a_scrolling_capture_say_what_they_show() {
        let measure = |_, _, text: &str| 7. * text.chars().count() as f32;
        assert_eq!(
            bar(PAGE, &crate::scroll::page_bar(false, measure)),
            "mdcap scrolled page actions: Edit in the main window, Copy text, Save, Copy, More, \
             Close"
        );
        assert_eq!(crate::scroll::size(480, 1800), "480 \u{d7} 1,800");
    }
}
