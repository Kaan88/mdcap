use mdcap_model::recording::{Codec, FrameRate, Options, Sound};
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::Gfx;

use super::*;
use crate::chooser::{Choice, Choose, choices, chooser};
use crate::modes::{Mode, Modes};
use crate::running::{Resting, Run, Running};

fn measure(_: Face, size: f32, s: &str) -> f32 {
    s.chars().count() as f32 * size * 0.55
}

fn at(r: Rect) -> (f32, f32) {
    (r.cx(), r.cy())
}

fn running() -> Running {
    Running {
        time: "0:41".into(),
        facts: "1280 × 720 · 60 fps · H.264 · 9.8 MB".into(),
        level: Some(60),
        pause: true,
        ..Default::default()
    }
}

fn keys(bar: &Bar<Run>) -> Vec<Run> {
    [
        Run::Time,
        Run::Pause,
        Run::Stop,
        Run::Discard,
        Run::Keep,
        Run::Throw,
    ]
    .into_iter()
    .filter(|&key| bar.item(key).is_some())
    .collect()
}

fn says(bar: &Bar<Run>, words: &str) -> bool {
    bar.parts()
        .iter()
        .any(|p| matches!(&p.part, Part::Words { text, .. } if text == words))
}

fn metered(bar: &Bar<Run>) -> bool {
    let level = |p: &Placed<Run>| matches!(p.part, Part::Level { .. });
    bar.parts().iter().any(level)
}

#[test]
fn a_bar_hangs_under_its_place_then_over_it_then_inside_it() {
    let work = Rect::new(0., 0., 1440., 766.);
    let (side, x, y) = hang(Rect::new(400., 200., 300., 200.), work, 500., 0.);
    assert_eq!((side, x, y), (Side::Under, 300., 410.));
    let (side, _, y) = hang(Rect::new(400., 200., 300., 560.), work, 500., 0.);
    assert_eq!((side, y), (Side::Over, 146.));
    let (side, _, y) = hang(Rect::new(0., 0., 1440., 810.), work, 500., 0.);
    // Over the taskbar, though the selection goes on under it.
    assert_eq!((side, y), (Side::Inside, 766. - 16. - 44.));
    // Kept on the display at its sides.
    let (_, x, _) = hang(Rect::new(1400., 200., 40., 40.), work, 500., 0.);
    assert_eq!(x, 1440. - 8. - 500.);
    let (_, x, _) = hang(Rect::new(0., 200., 40., 40.), work, 500., 0.);
    assert_eq!(x, 8.);
    // A thicker frame moves it away by as much.
    let (_, _, y) = hang(Rect::new(400., 200., 300., 200.), work, 500., 1.);
    assert_eq!(y, 411.);
}

#[test]
fn every_control_is_hit_where_it_is_drawn_and_nothing_between_them() {
    let bar = running().layout(900., measure).at(100., 50., false);
    for key in [Run::Pause, Run::Stop, Run::Discard] {
        let r = bar.item(key).unwrap();
        assert_eq!(bar.hit(r.cx(), r.cy()), Some(key));
        // To the bar's edge above and under it.
        assert_eq!(bar.hit(r.cx(), bar.rect().y), Some(key));
        assert_eq!(bar.hit(r.x - 0.5, r.cy()), None);
        assert_eq!(bar.hit(r.cx(), bar.rect().bottom()), None);
    }
    // The time answers with its facts and no press.
    let (x, y) = at(bar.item(Run::Time).unwrap());
    assert_eq!((bar.hit(x, y), bar.over(x, y)), (None, Some(Run::Time)));
    assert!(bar.tip(Run::Time).unwrap().text.contains("60 fps"));
    assert!(bar.contains(101., 51.) && !bar.contains(99., 51.));
}

#[test]
fn a_narrow_running_bar_shortens_its_state_then_drops_facts_before_buttons() {
    let mut state = running();
    state.state = "Sound was lost, the video goes on".into();
    state.warn = true;
    let whole = state.layout(2000., measure);
    assert!(says(&whole, &state.state) && metered(&whole));
    let mut last = whole.rect().w;
    let mut seen = (false, false, false);
    for room in (60..=last as i32).rev() {
        let bar = state.layout(room as f32, measure);
        let w = bar.rect().w;
        assert!(w <= last, "{room}");
        last = w;
        // The ways out are always there.
        assert!(keys(&bar).ends_with(&[Run::Pause, Run::Stop, Run::Discard]));
        let (time, state) = (bar.item(Run::Time).is_some(), says(&bar, &state.state));
        // Whatever is dropped, the rest that matters more is still there.
        if metered(&bar) {
            assert!(time && state);
        }
        if state {
            assert!(time);
        }
        seen.0 |= !metered(&bar) && state;
        seen.1 |= !state && time;
        seen.2 |= !time;
        assert!(w <= room as f32 || room < 170, "{room}: {w}");
    }
    assert_eq!(seen, (true, true, true));
}

#[test]
fn a_medium_running_bar_keeps_its_time_and_words() {
    let bar = running().layout(320., measure);
    assert!(bar.rect().w <= 320. && metered(&bar));
    assert!(says(&bar, "0:41"));
}

#[test]
fn the_discard_question_replaces_the_controls_and_fits_a_narrow_place() {
    let mut state = running();
    state.confirm = true;
    let bar = state.layout(900., measure);
    assert_eq!(keys(&bar), [Run::Keep, Run::Throw]);
    assert!(says(&bar, "Discard this recording?"));
    let narrow = state.layout(180., measure);
    assert_eq!(keys(&narrow), [Run::Keep, Run::Throw]);
    assert!(narrow.rect().w <= 180.);
}

#[test]
fn pause_is_faint_and_dead_while_it_cannot_be_used() {
    let mut state = running();
    state.pause = false;
    let bar = state.layout(900., measure);
    let (x, y) = at(bar.item(Run::Pause).unwrap());
    assert_eq!(bar.hit(x, y), None);
    state.pause = true;
    state.paused = true;
    let bar = state.layout(900., measure);
    assert_eq!(bar.hit(x, y), Some(Run::Pause));
    assert_eq!(bar.tip(Run::Pause).unwrap().text, "Resume");
}

#[test]
fn a_counting_time_does_not_move_the_controls() {
    let place = |time: &str| {
        let mut state = running();
        state.time = time.into();
        state.layout(900., measure).item(Run::Stop).unwrap()
    };
    assert_eq!(place("0:09"), place("9:59"));
}

#[test]
fn a_resting_bar_is_small_and_lies_at_the_top_middle() {
    let work = Rect::new(0., 0., 1440., 766.);
    let pill = Resting::new("0:41".into(), false, work, measure);
    assert_eq!((pill.rect.y, pill.rect.h), (8., 26.));
    assert!((pill.rect.cx() - work.cx()).abs() <= 0.5);
}

fn options() -> Options {
    Options {
        sound: Sound::System,
        frame_rate: FrameRate::Fps60,
        ..Options::default()
    }
}

#[test]
fn the_record_bar_hangs_below_and_hits_each_cell() {
    let sel = Rect::new(400., 100., 500., 300.);
    let work = Rect::new(0., 0., 1920., 1036.);
    let bar = chooser(&options(), false, 1900., measure)
        .unwrap()
        .on(sel, work, 1.);
    assert_eq!(bar.rect().y, 411.);
    for key in [
        Choose::Sound,
        Choose::Pointer,
        Choose::Rate,
        Choose::Countdown,
        Choose::Codec,
        Choose::Record,
        Choose::Close,
    ] {
        let (x, y) = at(bar.item(key).unwrap());
        assert_eq!(bar.hit(x, y), Some(key));
    }
}

#[test]
fn the_record_bar_shows_the_codec_and_has_hdr_only_when_told_to() {
    let mut options = options();
    options.codec = Codec::Hevc;
    let shows = |hdr| {
        let bar = chooser(&options, hdr, 1900., measure).unwrap();
        let hevc = bar.parts().iter().any(
            |p| matches!(&p.part, Part::Value { key: Choose::Codec, label, .. } if label == "HEVC"),
        );
        (hevc, bar.item(Choose::Hdr).is_some())
    };
    assert_eq!(shows(false), (true, false));
    assert_eq!(shows(true), (true, true));
}

#[test]
fn a_narrow_display_gets_the_whole_record_bar_with_icons_for_words() {
    let whole = chooser(&options(), true, 1900., measure).unwrap();
    let mut widths = vec![whole.rect().w];
    while let Some(bar) = chooser(&options(), true, widths[widths.len() - 1] - 1., measure) {
        for key in [Choose::Sound, Choose::Pointer, Choose::Rate, Choose::Record] {
            assert!(bar.item(key).is_some());
        }
        widths.push(bar.rect().w);
    }
    assert_eq!(widths.len(), 3);
    assert!(widths[2] < 490., "{widths:?}");
}

#[test]
fn the_record_menus_offer_every_choice_and_mark_the_present_one() {
    let options = options();
    let rows = |key| choices(key, &options).len();
    assert_eq!(rows(Choose::Sound), 3);
    assert_eq!(rows(Choose::Rate), 4);
    assert_eq!(rows(Choose::Codec), 3);
    assert_eq!(rows(Choose::Record), 0);
    let sounds = choices(Choose::Sound, &options);
    assert_eq!(sounds[0].id, Choice::Sound(Sound::System));
}

fn modes() -> Modes {
    Modes {
        mode: Mode::Region,
        size: None,
        delay: None,
        video: false,
    }
}

#[test]
fn the_mode_bar_lies_at_the_top_middle_and_names_the_chosen_mode() {
    let area = Rect::new(0., 0., 1440., 810.);
    let bar = modes().layout(area, measure);
    assert_eq!(bar.rect().y, 12.);
    assert!((bar.rect().cx() - 720.).abs() <= 0.5);
    let wide = |key| bar.item(key).unwrap().w;
    assert!(wide(Mode::Region) > 80. && wide(Mode::Window) == 36.);
    for key in [
        Mode::Region,
        Mode::Window,
        Mode::Screen,
        Mode::Freeform,
        Mode::Size,
        Mode::Delay,
        Mode::Picture,
        Mode::Video,
    ] {
        let (x, y) = at(bar.item(key).unwrap());
        assert_eq!(bar.hit(x, y), Some(key));
    }
}

#[test]
fn the_mode_bar_of_a_recording_has_no_freeform_size_or_delay() {
    let mut modes = modes();
    modes.video = true;
    let bar = modes.layout(Rect::new(0., 0., 1440., 810.), measure);
    let (x, y) = at(bar.item(Mode::Freeform).unwrap());
    assert_eq!(
        (bar.hit(x, y), bar.over(x, y)),
        (None, Some(Mode::Freeform))
    );
    assert!(
        bar.tip(Mode::Freeform)
            .unwrap()
            .text
            .contains("screenshots")
    );
    assert!(bar.item(Mode::Size).is_none() && bar.item(Mode::Delay).is_none());
}

/// Every part is drawn inside its own rectangle, in both themes and under high contrast, and a
/// button is as wide as its words need.
#[test]
fn a_bar_draws_nothing_outside_its_bounds_and_cuts_no_label() {
    let mut gfx = Gfx::new();
    for (scale, dark, hc) in [(1., false, false), (1.5, true, false), (2., false, true)] {
        let mut bmp = Bitmap::new((900. * scale) as u32, (120. * scale) as u32);
        bmp.clear([1, 2, 3]);
        let before = bmp.pixels.clone();
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        let bar = chooser(&options(), true, 890., |face, size, s| {
            p.measure(face, size, s)
        })
        .unwrap()
        .at(20., 40., false);
        let record = bar.item(Choose::Record).unwrap();
        let words = p.measure(Face::Semibold, 13., "Record");
        assert!(record.w >= words + 18. + 20.);
        let pal = look::palette(dark);
        let state = State {
            hover: Some(Choose::Rate),
            high_contrast: hc,
            ..State::default()
        };
        bar.draw(&mut p, &pal, &state);
        let b = bar.bounds();
        for (i, (a, b4)) in bmp
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(before.as_chunks::<4>().0)
            .enumerate()
        {
            let (x, y) = (i % bmp.width as usize, i / bmp.width as usize);
            let (x, y) = ((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
            assert!(a == b4 || b.contains(x, y), "{x}, {y}");
        }
    }
}
