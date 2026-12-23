//! What a recording is made with, in the bar under its selection (`docs/ui-design-overlay.md`,
//! "Recording").

use mdcap_model::{
    picker::frame_rate_label,
    recording::{Codec, FrameRate, Options, Sound},
};
use mdshared_ui::gfx::Face;
use mdshared_ui::glyph;
use mdshared_ui::menu::Item;

use crate::bar::{Bar, Fill, Part};
use crate::icons;
use crate::look::Cell;

/// A control of the bar. Sound, rate and format open a menu of [`Choice`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choose {
    Sound,
    /// The pointer in the recording, on or off.
    Pointer,
    Rate,
    /// The 3-2-1 countdown, on or off.
    Countdown,
    Codec,
    /// Keep HDR, on or off. Only there where it can be kept.
    Hdr,
    /// Start recording.
    Record,
    Close,
}

/// A row of one of the menus.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    Sound(Sound),
    Rate(FrameRate),
    Codec(Codec),
}

/// The sound's name on the bar and in its menu.
fn sound_name(sound: Sound) -> &'static str {
    match sound {
        Sound::Off => "No sound",
        Sound::System => "System sound",
        Sound::Application(_) | Sound::RegionApplication => "One program",
    }
}

/// How the bar is squeezed on a narrow display.
#[derive(Clone, Copy, PartialEq)]
enum Fit {
    Words,
    /// Toggles show their icons alone.
    Icons,
    /// The sound too.
    Least,
}

/// Lays the bar out no wider than `room`; none where even its least form does not fit, and the
/// keys still work then. `hdr` is whether Keep HDR can be chosen for the present pick.
pub fn chooser(
    options: &Options,
    hdr: bool,
    room: f32,
    mut measure: impl FnMut(Face, f32, &str) -> f32,
) -> Option<Bar<Choose>> {
    [Fit::Words, Fit::Icons, Fit::Least]
        .into_iter()
        .map(|fit| Bar::new(parts(options, hdr, fit), &mut measure))
        .find(|bar| bar.rect().w <= room)
}

fn parts(options: &Options, hdr: bool, fit: Fit) -> Vec<Part<Choose>> {
    let menu = |key, icon, label: &str, tip: &str| Part::Value {
        key,
        icon,
        label: label.into(),
        chevron: true,
        state: Cell::Rest,
        tip: tip.into(),
    };
    let toggle = |key, icon: &'static str, label: &str, on: bool, tip: &str| {
        let state = if on { Cell::On } else { Cell::Rest };
        let tip = tip.into();
        if fit == Fit::Words {
            Part::Value {
                key,
                icon: Some(icon),
                label: label.into(),
                chevron: false,
                state,
                tip,
            }
        } else {
            Part::Cell {
                key,
                icon,
                state,
                tip,
            }
        }
    };
    let speaker = if options.sound == Sound::Off {
        glyph::MUTED
    } else {
        glyph::SPEAKER
    };
    let mut parts = vec![Part::Space(2.)];
    parts.push(if fit == Fit::Least {
        let state = Cell::Rest;
        let tip = format!("{} · S", sound_name(options.sound));
        Part::Cell {
            key: Choose::Sound,
            icon: speaker,
            state,
            tip,
        }
    } else {
        menu(
            Choose::Sound,
            Some(speaker),
            sound_name(options.sound),
            "Sound · S",
        )
    });
    let space = || Part::Space(2.);
    let pointer = if options.cursor {
        "The pointer is recorded · P"
    } else {
        "The pointer is left out · P"
    };
    let countdown = if options.countdown {
        "Counts 3, 2, 1 first · T"
    } else {
        "Starts at once · T"
    };
    parts.extend([
        space(),
        toggle(
            Choose::Pointer,
            icons::POINTER,
            "Pointer",
            options.cursor,
            pointer,
        ),
        space(),
        menu(
            Choose::Rate,
            None,
            &rate_name(options.frame_rate),
            "Frames a second · R",
        ),
        space(),
        toggle(
            Choose::Countdown,
            glyph::CLOCK,
            "3 s",
            options.countdown,
            countdown,
        ),
        Part::Divider,
        menu(Choose::Codec, None, options.codec.name(), "Format · V"),
    ]);
    if hdr {
        parts.push(space());
        parts.push(Part::Value {
            key: Choose::Hdr,
            icon: None,
            label: "HDR".into(),
            chevron: false,
            state: if options.keep_hdr {
                Cell::On
            } else {
                Cell::Rest
            },
            tip: "Keep HDR · H".into(),
        });
    }
    parts.extend([
        Part::Divider,
        Part::Space(6.),
        Part::Button {
            key: Choose::Record,
            icon: None,
            label: "Record".into(),
            fill: Fill::Record,
            tip: "Record · Enter".into(),
        },
        Part::Space(6.),
        Part::Cell {
            key: Choose::Close,
            icon: glyph::CLOSE,
            state: Cell::Rest,
            tip: "Close · Esc".into(),
        },
    ]);
    parts
}

/// "60 fps", or that the display's own rate is taken.
fn rate_name(rate: FrameRate) -> String {
    match rate {
        FrameRate::Display => "Display's rate".into(),
        rate => format!("{} fps", frame_rate_label(rate)),
    }
}

/// The rows of the menu a control opens; none for the others.
pub fn choices(key: Choose, options: &Options) -> Vec<Item<Choice>> {
    let row = |choice, label: String, on| Item::new(choice, label).checked(on);
    match key {
        Choose::Sound => [Sound::System, Sound::RegionApplication, Sound::Off]
            .into_iter()
            .map(|sound| {
                let name = sound_name(sound);
                let label = if sound == Sound::RegionApplication {
                    "The selected program only"
                } else {
                    name
                };
                row(
                    Choice::Sound(sound),
                    label.into(),
                    sound_name(options.sound) == name,
                )
            })
            .collect(),
        Choose::Rate => [
            FrameRate::Fps30,
            FrameRate::Fps60,
            FrameRate::Fps120,
            FrameRate::Display,
        ]
        .into_iter()
        .map(|rate| {
            row(
                Choice::Rate(rate),
                rate_name(rate),
                options.frame_rate == rate,
            )
        })
        .collect(),
        Choose::Codec => [Codec::H264, Codec::Hevc, Codec::Av1]
            .into_iter()
            .map(|codec| {
                let item = row(
                    Choice::Codec(codec),
                    codec.name().into(),
                    options.codec == codec,
                );
                if codec == Codec::H264 {
                    item.hint("plays anywhere")
                } else {
                    item
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}
