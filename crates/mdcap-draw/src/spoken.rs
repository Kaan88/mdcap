//! What a panel says of itself in words. The panels never take the focus, so a screen reader
//! has no controls to walk through: each panel is one window, and its name lists what is on it.
//!
//! The words come from the same [`Item`]s the panel is drawn from ([`toolbar::Strip::items`] and
//! whatever else lays them out), so a name cannot say something the panel does not show.
//!
//! [`toolbar::Strip::items`]: crate::toolbar::Strip::items

use mdcap_model::recording::Options;

use crate::{
    BUTTONS, Cell, RecordBar,
    toolbar::{Art, Item},
};

/// The names of the panels, before the list of their controls.
pub const TOOLS: &str = "mdcap capture tools";
pub const OPTIONS: &str = "mdcap capture options";
/// The mode bar of the overlay's design; nothing draws it yet.
pub const MODES: &str = "mdcap capture modes";
pub const DELIVERY: &str = "mdcap capture actions";
pub const TEXT: &str = "mdcap text tools";
pub const CODE: &str = "mdcap code";
pub const RECORD_OPTIONS: &str = "mdcap recording options";
pub const SCROLLING: &str = "mdcap scrolling capture controls";
pub const PAGE: &str = "mdcap scrolled page actions";

/// Words of the screen as they are read out: what the dot parts are sentences of their own.
pub fn sentences(text: &str) -> String {
    text.replace(" \u{b7} ", ". ")
}

/// The part of a tip before its key: "Arrow · A" is "Arrow".
fn before_key(tip: &str) -> &str {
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

fn list<'a>(title: &str, words: impl IntoIterator<Item = (&'a str, bool)>) -> String {
    let words: Vec<String> = words
        .into_iter()
        .filter(|(word, _)| !word.is_empty())
        .map(|(word, on)| {
            if on {
                format!("{word} (selected)")
            } else {
                word.to_owned()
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
            .map(|item| (word(item), item.on)),
    )
}

/// The name of the three delivery buttons at the end of the overlay's tools.
pub fn delivery() -> String {
    list(
        DELIVERY,
        BUTTONS.map(|button| (before_key(button.hint()), false)),
    )
}

impl RecordBar {
    /// The bar's name with the options as they are.
    pub fn spoken(&self, options: &Options) -> String {
        list(
            RECORD_OPTIONS,
            self.cells
                .iter()
                .filter(|(cell, _)| *cell != Cell::Hdr || self.hdr)
                .map(|(cell, _)| (cell.words(options), cell.on(options))),
        )
    }
}

impl Cell {
    /// The label where it says enough by itself, and more where it is short to fit.
    fn words(self, options: &Options) -> &'static str {
        match self {
            Self::Hdr => "Keep HDR",
            Self::Countdown => "Countdown",
            cell => cell.label(options, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::{
        geom::Rect,
        recording::{Codec, Sound},
    };
    use mdshared_ui::glyph;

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
        assert_eq!(delivery(), "mdcap capture actions: Copy, Save, Close");
    }

    #[test]
    fn the_recording_options_say_what_is_on() {
        let bar = RecordBar::place(
            Rect::new(0, 0, 1920, 1080),
            Rect::new(100, 100, 800, 500),
            96,
        )
        .unwrap();
        let mut options = Options {
            sound: Sound::System,
            countdown: true,
            codec: Codec::Hevc,
            ..Options::default()
        };
        let words = bar.spoken(&options);
        assert!(words.starts_with("mdcap recording options: No sound, System sound (selected), "));
        assert!(
            words.contains("Countdown (selected), HEVC (selected)"),
            "{words}"
        );
        // Keep HDR is drawn faint where it cannot be chosen, and left out here.
        assert!(!words.contains("HDR,") && words.ends_with("Record"));
        options.sound = Sound::Off;
        let words = bar.with_hdr(true).spoken(&options);
        assert!(words.contains(": No sound (selected), System sound, "));
        assert!(words.ends_with("Keep HDR, Record"), "{words}");
    }
}
