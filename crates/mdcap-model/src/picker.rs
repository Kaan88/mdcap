//! The recording picker's pure decisions: the options bar's choices, the countdown, the saved
//! choices, and the decision handed to the recorder. No windows, clocks or files.

use crate::{
    geom::{Pt, Rect},
    overlay::RegionDisplay,
    recording::{Codec, ControlError, FrameRate, Options, ProcessIdentity, Sound, Target},
};

/// The smallest region side the recorder is offered, in physical pixels.
pub const MIN_SIDE: i32 = 16;

/// Seconds shown by the countdown (3, 2, 1).
pub const COUNTDOWN_SECONDS: u32 = 3;

/// What the user picked on the overlay, before it is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    /// A rectangle on the virtual desktop, in physical pixels.
    Region(Rect),
    /// A window, with its process identity read when the pick is confirmed.
    Window {
        handle: u64,
        process: ProcessIdentity,
    },
}

/// The picker's result, ready for the recorder's Accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub target: Target,
    pub options: Options,
}

/// Why a pick is refused. `hint` is the short line the overlay shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// The options include something version 1 cannot record.
    Options,
    /// Keep HDR with H.264, which has 8 bits.
    HdrNeedsCodec,
    /// Keep HDR for a followed window, which is captured in SDR.
    HdrNeedsDisplay,
    /// Empty, or a side under `MIN_SIDE`.
    TooSmall,
    /// The region lies on no display.
    NoDisplay,
    /// The selected display has no usable identity.
    DisplayUnavailable,
    /// The region crosses a display edge or a gap; one display at a time.
    SpansDisplays,
    /// The window is gone or its handle now belongs to another process.
    WindowGone,
    ApplicationSoundNeedsWindowOrRegion,
}

impl Reject {
    /// Every reason, so that whatever shows hints can show each of them as it is.
    pub const ALL: [Reject; 9] = [
        Reject::Options,
        Reject::HdrNeedsCodec,
        Reject::HdrNeedsDisplay,
        Reject::TooSmall,
        Reject::NoDisplay,
        Reject::DisplayUnavailable,
        Reject::SpansDisplays,
        Reject::WindowGone,
        Reject::ApplicationSoundNeedsWindowOrRegion,
    ];

    pub fn hint(self) -> &'static str {
        match self {
            Reject::Options => "Option not available yet",
            Reject::HdrNeedsCodec => "Keep HDR needs AV1 or HEVC",
            Reject::HdrNeedsDisplay => "Keep HDR needs a display or a region",
            Reject::TooSmall => "Selection too small",
            Reject::NoDisplay => "Selection is off screen",
            Reject::DisplayUnavailable => "Display not available",
            Reject::SpansDisplays => "One display at a time",
            Reject::WindowGone => "Window is gone",
            Reject::ApplicationSoundNeedsWindowOrRegion => {
                "One application needs a window or a smaller region"
            }
        }
    }
}

/// Checks a pick against the displays and the options and produces the recorder's target.
pub fn decide(
    picked: Picked,
    displays: &[RegionDisplay],
    options: Options,
) -> Result<Decision, Reject> {
    options
        .validate_for(matches!(picked, Picked::Window { .. }))
        .map_err(|error| match error {
            ControlError::HdrNeedsCodec => Reject::HdrNeedsCodec,
            ControlError::HdrNeedsDisplay => Reject::HdrNeedsDisplay,
            _ => Reject::Options,
        })?;
    let target = match picked {
        Picked::Window { handle, process } => {
            if handle == 0 {
                return Err(Reject::WindowGone);
            }
            Target::Window { handle, process }
        }
        Picked::Region(rect) => {
            if rect.w < MIN_SIDE || rect.h < MIN_SIDE {
                return Err(Reject::TooSmall);
            }
            let area = |d: &RegionDisplay| {
                d.bounds
                    .intersect(rect)
                    .map_or(0, |r| i64::from(r.w) * i64::from(r.h))
            };
            let display = displays
                .iter()
                .max_by_key(|d| (area(d), std::cmp::Reverse(d.bounds.x)))
                .filter(|d| area(d) > 0)
                .ok_or(Reject::NoDisplay)?;
            if display.id == 0 {
                return Err(Reject::DisplayUnavailable);
            }
            if display.bounds.intersect(rect) != Some(rect) {
                return Err(Reject::SpansDisplays);
            }
            if rect == display.bounds {
                Target::Display(display.id)
            } else {
                Target::Region {
                    display: display.id,
                    rect: rect.translate(-display.bounds.x, -display.bounds.y),
                }
            }
        }
    };
    if matches!(target, Target::Display(_)) && options.sound == Sound::RegionApplication {
        return Err(Reject::ApplicationSoundNeedsWindowOrRegion);
    }
    Ok(Decision { target, options })
}

/// The display holding the pointer, or the first; the recorder is armed on it.
pub fn arm_monitor(displays: &[RegionDisplay], pointer: Pt) -> u64 {
    displays
        .iter()
        .find(|d| d.bounds.contains(pointer))
        .or(displays.first())
        .map_or(0, |d| d.id)
}

/// 30, 60, 120, display, then 30 again.
pub fn next_frame_rate(rate: FrameRate) -> FrameRate {
    match rate {
        FrameRate::Fps30 => FrameRate::Fps60,
        FrameRate::Fps60 => FrameRate::Fps120,
        FrameRate::Fps120 => FrameRate::Display,
        FrameRate::Display => FrameRate::Fps30,
    }
}

pub fn frame_rate_label(rate: FrameRate) -> &'static str {
    match rate {
        FrameRate::Fps30 => "30",
        FrameRate::Fps60 => "60",
        FrameRate::Fps120 => "120",
        FrameRate::Display => "Display",
    }
}

/// H.264, HEVC, AV1, then H.264 again.
pub fn next_codec(codec: Codec) -> Codec {
    match codec {
        Codec::H264 => Codec::Hevc,
        Codec::Hevc => Codec::Av1,
        Codec::Av1 => Codec::H264,
    }
}

/// Whether Keep HDR can be chosen for this pick. H.264 has 8 bits and a followed window is
/// captured in SDR. `hdr` is the display's HDR mode; while it is unknown the choice stays
/// open, because the recorder reads the display itself and says so when it records SDR.
pub fn hdr_offered(codec: Codec, window: bool, hdr: Option<bool>) -> bool {
    codec != Codec::H264 && !window && hdr != Some(false)
}

/// Cycle the three sound choices shown by the picker.
pub fn toggle_sound(sound: Sound) -> Sound {
    match sound {
        Sound::Off => Sound::System,
        Sound::System => Sound::RegionApplication,
        Sound::Application(_) | Sound::RegionApplication => Sound::Off,
    }
}

/// The digit to show `elapsed_ms` after the countdown began, or `None` once it is over.
pub fn countdown_digit(elapsed_ms: u64) -> Option<u32> {
    let step = u32::try_from(elapsed_ms / 1000).ok()?;
    COUNTDOWN_SECONDS.checked_sub(step).filter(|d| *d > 0)
}

/// Milliseconds until the digit changes or the countdown ends.
pub fn countdown_wait_ms(elapsed_ms: u64) -> u64 {
    1000 - elapsed_ms % 1000
}

/// The choices kept between recordings, as the text of one small file.
pub fn choices_to_text(options: &Options) -> String {
    format!(
        "frame_rate={}\nsound={}\ncursor={}\ncountdown={}\ncodec={}\nkeep_hdr={}\n",
        match options.frame_rate {
            FrameRate::Display => "display",
            other => frame_rate_label(other),
        },
        if options.sound == Sound::System {
            "system"
        } else {
            "off"
        },
        if options.cursor { "on" } else { "off" },
        if options.countdown { "on" } else { "off" },
        match options.codec {
            Codec::Av1 => "av1",
            Codec::Hevc => "hevc",
            Codec::H264 => "h264",
        },
        if options.keep_hdr { "on" } else { "off" },
    )
}

/// Reads saved choices over the defaults. Unreadable lines and values are ignored.
/// Keep HDR saved beside H.264, which cannot hold it, loads as off.
pub fn choices_from_text(text: &str) -> Options {
    let saved = saved_choices_from_text(text);
    let defaults = Options::default();
    let codec = saved.codec.unwrap_or(defaults.codec);
    Options {
        codec,
        keep_hdr: saved.keep_hdr.unwrap_or(defaults.keep_hdr) && codec != Codec::H264,
        frame_rate: saved.frame_rate.unwrap_or(defaults.frame_rate),
        sound: saved.sound.unwrap_or(defaults.sound),
        cursor: saved.cursor.unwrap_or(defaults.cursor),
        countdown: saved.countdown.unwrap_or(defaults.countdown),
        ..defaults
    }
}

/// Valid entries actually present in the legacy picker file.
#[derive(Default)]
pub struct SavedChoices {
    pub codec: Option<Codec>,
    pub keep_hdr: Option<bool>,
    pub frame_rate: Option<FrameRate>,
    pub sound: Option<Sound>,
    pub cursor: Option<bool>,
    pub countdown: Option<bool>,
}

pub fn saved_choices_from_text(text: &str) -> SavedChoices {
    let mut saved = SavedChoices::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let on = match value {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        match (key.trim(), value) {
            ("codec", "av1") => saved.codec = Some(Codec::Av1),
            ("codec", "hevc") => saved.codec = Some(Codec::Hevc),
            ("codec", "h264") => saved.codec = Some(Codec::H264),
            ("keep_hdr", _) if on.is_some() => saved.keep_hdr = on,
            ("frame_rate", "30") => saved.frame_rate = Some(FrameRate::Fps30),
            ("frame_rate", "60") => saved.frame_rate = Some(FrameRate::Fps60),
            ("frame_rate", "120") => saved.frame_rate = Some(FrameRate::Fps120),
            ("frame_rate", "display") => saved.frame_rate = Some(FrameRate::Display),
            ("sound", "system") => saved.sound = Some(Sound::System),
            ("sound", "off") => saved.sound = Some(Sound::Off),
            ("cursor", _) if on.is_some() => saved.cursor = on,
            ("countdown", _) if on.is_some() => saved.countdown = on,
            _ => {}
        }
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reason added to the enum must be added to `ALL`: this match stops compiling.
    #[test]
    fn all_holds_every_reason_once_with_a_hint_of_its_own() {
        for reject in Reject::ALL {
            match reject {
                Reject::Options
                | Reject::HdrNeedsCodec
                | Reject::HdrNeedsDisplay
                | Reject::TooSmall
                | Reject::NoDisplay
                | Reject::DisplayUnavailable
                | Reject::SpansDisplays
                | Reject::WindowGone
                | Reject::ApplicationSoundNeedsWindowOrRegion => {}
            }
        }
        let hints: std::collections::BTreeSet<_> =
            Reject::ALL.iter().map(|reject| reject.hint()).collect();
        assert_eq!(hints.len(), 9);
    }

    fn displays() -> [RegionDisplay; 2] {
        [
            RegionDisplay {
                id: 1,
                bounds: Rect::new(-1920, 0, 1920, 1080),
                dpi: 96,
            },
            RegionDisplay {
                id: 2,
                bounds: Rect::new(0, -200, 2560, 1440),
                dpi: 144,
            },
        ]
    }

    #[test]
    fn region_on_a_negative_origin_display_becomes_display_relative() {
        let d = decide(
            Picked::Region(Rect::new(-1000, 101, 333, 201)),
            &displays(),
            Options::default(),
        )
        .unwrap();
        assert_eq!(
            d.target,
            Target::Region {
                display: 1,
                rect: Rect::new(920, 101, 333, 201)
            }
        );
        let d = decide(
            Picked::Region(Rect::new(10, -190, 17, 33)),
            &displays(),
            Options::default(),
        )
        .unwrap();
        assert_eq!(
            d.target,
            Target::Region {
                display: 2,
                rect: Rect::new(10, 10, 17, 33)
            }
        );
    }

    #[test]
    fn a_whole_display_is_a_display_target() {
        let d = decide(
            Picked::Region(Rect::new(-1920, 0, 1920, 1080)),
            &displays(),
            Options::default(),
        )
        .unwrap();
        assert_eq!(d.target, Target::Display(1));
    }

    #[test]
    fn odd_selections_are_refused_with_a_reason() {
        let o = Options::default();
        let d = displays();
        let region = |r| decide(Picked::Region(r), &d, o);
        assert_eq!(region(Rect::new(0, 0, 15, 100)), Err(Reject::TooSmall));
        assert_eq!(region(Rect::new(0, 0, 0, 0)), Err(Reject::TooSmall));
        assert_eq!(region(Rect::new(5000, 0, 100, 100)), Err(Reject::NoDisplay));
        assert_eq!(
            region(Rect::new(-100, 100, 200, 100)),
            Err(Reject::SpansDisplays)
        );
        assert_eq!(
            region(Rect::new(-1920, -200, 4480, 1440)),
            Err(Reject::SpansDisplays)
        );
        assert_eq!(
            decide(Picked::Region(Rect::new(10, 10, 100, 100)), &[], o),
            Err(Reject::NoDisplay)
        );
    }

    #[test]
    fn a_display_without_an_identity_is_refused() {
        let unknown = [RegionDisplay {
            id: 0,
            bounds: Rect::new(0, 0, 800, 600),
            dpi: 96,
        }];
        for rect in [Rect::new(0, 0, 800, 600), Rect::new(10, 10, 100, 100)] {
            assert_eq!(
                decide(Picked::Region(rect), &unknown, Options::default()),
                Err(Reject::DisplayUnavailable)
            );
        }
        assert_eq!(Reject::DisplayUnavailable.hint(), "Display not available");
    }

    #[test]
    fn unsupported_options_are_rejected() {
        let d = displays();
        let pick = Picked::Region(Rect::new(0, 0, 100, 100));
        let base = Options::default();
        let window = Picked::Window {
            handle: 1,
            process: ProcessIdentity {
                pid: 1,
                created_at: 1,
            },
        };
        // Every codec records everything; Keep HDR needs ten bits and a display.
        for (codec, keep_hdr, region, followed) in [
            (Codec::H264, false, None, None),
            (Codec::Av1, false, None, None),
            (Codec::Hevc, false, None, None),
            (Codec::Av1, true, None, Some(Reject::HdrNeedsDisplay)),
            (Codec::Hevc, true, None, Some(Reject::HdrNeedsDisplay)),
            (
                Codec::H264,
                true,
                Some(Reject::HdrNeedsCodec),
                Some(Reject::HdrNeedsCodec),
            ),
        ] {
            for (picked, expected) in [(pick, region), (window, followed)] {
                let options = Options {
                    codec,
                    keep_hdr,
                    ..base
                };
                let decided = decide(picked, &d, options);
                assert_eq!(decided.err(), expected, "{codec:?} {keep_hdr}");
                if let Ok(decided) = decided {
                    assert_eq!(decided.options, options);
                }
            }
        }
        for bad in [
            Options {
                constant_frame_rate: true,
                ..base
            },
            Options {
                sound: Sound::Application(ProcessIdentity {
                    pid: 1,
                    created_at: 0,
                }),
                ..base
            },
        ] {
            assert_eq!(decide(pick, &d, bad), Err(Reject::Options));
        }
    }

    #[test]
    fn a_window_pick_keeps_its_identity_and_needs_a_handle() {
        let process = ProcessIdentity {
            pid: 7,
            created_at: 9,
        };
        let d = decide(
            Picked::Window {
                handle: 42,
                process,
            },
            &[],
            Options::default(),
        )
        .unwrap();
        assert_eq!(
            d.target,
            Target::Window {
                handle: 42,
                process
            }
        );
        assert_eq!(
            decide(
                Picked::Window { handle: 0, process },
                &[],
                Options::default()
            ),
            Err(Reject::WindowGone)
        );
    }

    #[test]
    fn the_default_codec_is_h264_and_the_bar_cycles_rates_and_sound() {
        assert_eq!(Options::default().codec, Codec::H264);
        let mut rate = FrameRate::Fps30;
        let seen: Vec<_> = (0..5)
            .map(|_| {
                let r = rate;
                rate = next_frame_rate(rate);
                r
            })
            .collect();
        assert_eq!(
            seen,
            [
                FrameRate::Fps30,
                FrameRate::Fps60,
                FrameRate::Fps120,
                FrameRate::Display,
                FrameRate::Fps30
            ]
        );
        assert_eq!(toggle_sound(Sound::Off), Sound::System);
        assert_eq!(toggle_sound(Sound::System), Sound::RegionApplication);
        assert_eq!(toggle_sound(Sound::RegionApplication), Sound::Off);
    }

    #[test]
    fn the_countdown_shows_3_2_1_then_ends() {
        let digits: Vec<_> = [0, 999, 1000, 1999, 2000, 2999, 3000, 9000]
            .map(countdown_digit)
            .to_vec();
        assert_eq!(
            digits,
            [
                Some(3),
                Some(3),
                Some(2),
                Some(2),
                Some(1),
                Some(1),
                None,
                None
            ]
        );
        assert_eq!(countdown_wait_ms(0), 1000);
        assert_eq!(countdown_wait_ms(2999), 1);
    }

    #[test]
    fn arming_uses_the_display_under_the_pointer() {
        let d = displays();
        assert_eq!(arm_monitor(&d, Pt::new(100, 100)), 2);
        assert_eq!(arm_monitor(&d, Pt::new(-5, 5)), 1);
        assert_eq!(arm_monitor(&d, Pt::new(9999, 9999)), 1);
        assert_eq!(arm_monitor(&[], Pt::new(0, 0)), 0);
    }

    #[test]
    fn saved_choices_round_trip_and_bad_text_falls_back() {
        let o = Options {
            frame_rate: FrameRate::Display,
            sound: Sound::System,
            cursor: false,
            countdown: false,
            ..Options::default()
        };
        assert_eq!(choices_from_text(&choices_to_text(&o)), o);
        assert_eq!(
            choices_from_text("garbage\nframe_rate=7\nsound=app\n"),
            Options::default()
        );
        assert_eq!(choices_from_text(""), Options::default());
    }

    #[test]
    fn a_saved_codec_and_keep_hdr_load_as_saved_and_h264_never_keeps_hdr() {
        for (text, codec, keep_hdr) in [
            ("codec=av1\nkeep_hdr=on\n", Codec::Av1, true),
            ("codec=hevc\nkeep_hdr=on\n", Codec::Hevc, true),
            ("codec=hevc\n", Codec::Hevc, false),
            ("codec=av1\nkeep_hdr=off\n", Codec::Av1, false),
            ("codec=h264\nkeep_hdr=on\n", Codec::H264, false),
            ("keep_hdr=on\n", Codec::H264, false),
            ("codec=vp9\nkeep_hdr=on\n", Codec::H264, false),
            ("", Codec::H264, false),
        ] {
            let loaded = choices_from_text(text);
            assert_eq!(
                (loaded.codec, loaded.keep_hdr),
                (codec, keep_hdr),
                "{text:?}"
            );
            assert_eq!(choices_from_text(&choices_to_text(&loaded)), loaded);
            let pick = Picked::Region(Rect::new(0, 0, 100, 100));
            assert!(decide(pick, &displays(), loaded).is_ok(), "{text:?}");
        }
        // The other saved choices still load.
        let loaded = choices_from_text("codec=av1\nframe_rate=120\nsound=system\n");
        assert_eq!(loaded.frame_rate, FrameRate::Fps120);
        assert_eq!(loaded.sound, Sound::System);
    }

    #[test]
    fn the_codec_key_reaches_all_three_and_hdr_is_offered_only_where_it_can_be_kept() {
        assert_eq!(next_codec(Codec::H264), Codec::Hevc);
        assert_eq!(next_codec(Codec::Hevc), Codec::Av1);
        assert_eq!(next_codec(Codec::Av1), Codec::H264);
        for codec in [Codec::Hevc, Codec::Av1] {
            assert!(hdr_offered(codec, false, Some(true)));
            assert!(hdr_offered(codec, false, None));
            assert!(!hdr_offered(codec, false, Some(false)));
            assert!(!hdr_offered(codec, true, Some(true)));
        }
        assert!(!hdr_offered(Codec::H264, false, Some(true)));
    }
}
