//! The course of a scrolling capture: what it says while the page is joined, where its
//! windows go, and the wheel turns of the automatic mode. Joining itself is [`crate::join`].

use crate::{
    geom::{Pt, Rect},
    join::Step,
};

/// What the capture is doing, for its frame, its strip and its bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nothing has moved yet.
    Ready,
    Joining,
    /// The region shows a part that is already joined.
    Back,
    /// The region shows nothing that is joined.
    Lost,
    /// It cannot be told where in the page the region is.
    Unsure,
    /// The page is as large as it may get.
    Full,
    /// The rows could not be stored. What was joined before is kept.
    NotStored,
}

impl Phase {
    /// The page's end is marked, and the user has something to do.
    pub fn trouble(self) -> bool {
        matches!(self, Self::Lost | Self::Unsure)
    }

    /// No more rows are taken.
    pub fn over(self) -> bool {
        matches!(self, Self::Full | Self::NotStored)
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::Ready | Self::Joining => "Scroll the page \u{b7} Enter when done",
            Self::Back => "Already taken \u{b7} Scroll on",
            Self::Lost => "Lost the place \u{b7} Scroll back up a little",
            Self::Unsure => "It all looks alike here \u{b7} Scroll back up a little",
            Self::Full => "This is as long as it gets \u{b7} Enter to finish",
            Self::NotStored => "No more fits on the disk \u{b7} Enter to finish",
        }
    }
}

/// How long pictures must go unplaced before that is called trouble. Fast scrolling passes
/// pictures by that the next one makes up for.
const PATIENCE_MS: u64 = 300;

/// Follows the outcome of each picture.
#[derive(Clone, Copy, Debug)]
pub struct Watch {
    phase: Phase,
    unplaced_since: Option<u64>,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            phase: Phase::Ready,
            unplaced_since: None,
        }
    }
}

impl Watch {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Takes the outcome of the picture of this moment.
    pub fn step(&mut self, step: Step, now_ms: u64) {
        if self.phase.over() {
            return;
        }
        let trouble = match step {
            Step::Lost => Some(Phase::Lost),
            Step::Unsure => Some(Phase::Unsure),
            _ => None,
        };
        if let Some(phase) = trouble {
            let since = *self.unplaced_since.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= PATIENCE_MS {
                self.phase = phase;
            }
            return;
        }
        self.unplaced_since = None;
        self.phase = match step {
            Step::Full => Phase::Full,
            Step::Joined(_) => Phase::Joining,
            Step::Back => Phase::Back,
            // Where the page's end is on screen the user has not scrolled back.
            Step::Started | Step::Still if self.phase == Phase::Ready => Phase::Ready,
            _ => Phase::Joining,
        };
    }

    /// The rows could not be stored.
    pub fn not_stored(&mut self) {
        self.phase = Phase::NotStored;
    }
}

/// Why the automatic mode stopped by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Nothing moved after several turns: the page's end, or a window that takes no turns.
    End,
    /// The user moved the mouse.
    Mouse,
    /// The place was lost, or the page is full.
    Trouble,
    /// The window under the region is another one now.
    Window,
    /// The window belongs to a program with more rights, which takes nothing from mdcap.
    Refused,
}

impl Stopped {
    pub fn words(self) -> &'static str {
        match self {
            Self::End => "Nothing moves any more \u{b7} Enter when done",
            Self::Mouse => "Stopped by the mouse \u{b7} Scroll on, or Enter",
            Self::Trouble => "Stopped",
            Self::Window => "Stopped: another window is in front",
            Self::Refused => "This window takes no turns from mdcap \u{b7} Scroll it yourself",
        }
    }
}

/// What the automatic mode wants next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// Nothing for this many milliseconds at most.
    Wait(u32),
    /// Turn the wheel by one notch, down.
    Down,
    Stop(Stopped),
}

/// Turns without any movement before the page counts as ended.
const TRIES: u32 = 3;
/// How long the page may take to begin to move after a turn.
const ANSWER_MS: u64 = 700;
/// How long it must stand still before the next turn. Smooth scrolling goes on for a while.
const REST_MS: u64 = 120;
/// How far the mouse may be pushed before that is the user's hand.
const NUDGE: u32 = 6;

/// The automatic mode while it is on: it turns the wheel, waits until the page has moved and
/// come to rest, and turns it again.
#[derive(Clone, Copy, Debug)]
pub struct Auto {
    mouse: Pt,
    turned: Option<u64>,
    /// When the page last grew or moved.
    moved: Option<u64>,
    tries: u32,
}

impl Auto {
    /// Begins with the mouse where it is.
    pub fn start(mouse: Pt) -> Self {
        Self {
            mouse,
            turned: None,
            moved: None,
            tries: 0,
        }
    }

    /// The region showed something new at this moment.
    pub fn moved(&mut self, now_ms: u64) {
        self.moved = Some(now_ms);
        self.tries = 0;
    }

    /// What to do now. After [`Turn::Down`] the turn counts as made.
    pub fn next(&mut self, now_ms: u64, mouse: Pt, phase: Phase) -> Turn {
        if mouse
            .x
            .abs_diff(self.mouse.x)
            .max(mouse.y.abs_diff(self.mouse.y))
            > NUDGE
        {
            return Turn::Stop(Stopped::Mouse);
        }
        if phase.trouble() || phase.over() {
            return Turn::Stop(Stopped::Trouble);
        }
        if let Some(turned) = self.turned {
            let wait = match self.moved.filter(|&moved| moved >= turned) {
                Some(moved) => moved + REST_MS,
                None => turned + ANSWER_MS,
            };
            if now_ms < wait {
                return Turn::Wait((wait - now_ms) as u32);
            }
            if self.tries >= TRIES {
                return Turn::Stop(Stopped::End);
            }
        }
        self.turned = Some(now_ms);
        self.tries += 1;
        Turn::Down
    }
}

/// The strip's sizes at 96 dots per inch: the small picture, the panel round it, and the
/// picture's distance from the region.
const STRIP: f32 = 92.;
const STRIP_PAD: f32 = 4.;
const STRIP_GAP: f32 = 14.;
/// The least height of a small picture that shows anything.
const STRIP_LEAST: f32 = 96.;

/// Where the strip with the small picture of the page goes: right of the region, or left of it,
/// or nowhere when neither side has room. `area` is the display's work area.
pub fn strip_place(area: Rect, region: Rect, dpi: u32) -> Option<Rect> {
    let px = |v: f32| (v * dpi as f32 / 96.).round() as i32;
    let (pad, gap) = (px(STRIP_PAD), px(STRIP_GAP));
    let wide = px(STRIP) + 2 * pad;
    let high = (region.h.max(px(STRIP_LEAST)) + 2 * pad).min(area.h);
    let top = (region.y - pad).clamp(area.y, area.bottom() - high);
    [region.right() + gap - pad, region.x - gap + pad - wide]
        .into_iter()
        .map(|x| Rect::new(x, top, wide, high))
        .find(|strip| area.intersect(*strip) == Some(*strip))
}

/// Which part of a small picture `rows` high a strip of `room` rows shows, so that the row
/// `focus` is in it: the first row shown.
pub fn strip_from(rows: i64, room: i64, focus: i64) -> i64 {
    (focus - room / 2).clamp(0, (rows - room).max(0))
}

/// Where a finished page is shown: as large as `area` allows, and never larger than it is.
pub fn fitted(area: Rect, width: u32, height: u32) -> Rect {
    if area.is_empty() || width == 0 || height == 0 {
        return Rect::default();
    }
    let scale = (f64::from(area.w) / f64::from(width))
        .min(f64::from(area.h) / f64::from(height))
        .min(1.);
    let side = |n: u32, most: i32| ((f64::from(n) * scale).round() as i32).clamp(1, most);
    let (w, h) = (side(width, area.w), side(height, area.h));
    Rect::new(area.x + (area.w - w) / 2, area.y + (area.h - h) / 2, w, h)
}

/// Why a selection cannot be scrolled, or `None` when it can. `displays` are the displays'
/// rectangles.
pub fn refusal(region: Rect, displays: &[Rect]) -> Option<&'static str> {
    let area = |r: Rect| i64::from(r.w) * i64::from(r.h);
    if region.w < crate::join::MIN_WIDTH as i32 || region.h < crate::join::MIN_HEIGHT as i32 {
        return Some("The selection is too small for a scrolling capture");
    }
    let shown: i64 = displays
        .iter()
        .filter_map(|display| display.intersect(region))
        .map(area)
        .sum();
    (shown < area(region)).then_some("Part of the selection is on no display")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0, 0, 1440, 900);
    const AREA: Rect = Rect::new(0, 0, 1440, 852);

    #[test]
    fn trouble_is_said_after_a_while_and_taken_back_at_once() {
        let mut watch = Watch::default();
        watch.step(Step::Started, 0);
        watch.step(Step::Still, 30);
        assert_eq!(watch.phase(), Phase::Ready);
        watch.step(Step::Joined(40), 60);
        assert_eq!(watch.phase(), Phase::Joining);
        watch.step(Step::Lost, 100);
        assert_eq!(watch.phase(), Phase::Joining);
        watch.step(Step::Unsure, 350);
        assert_eq!(watch.phase(), Phase::Joining);
        watch.step(Step::Lost, 400);
        assert_eq!(watch.phase(), Phase::Lost);
        assert!(watch.phase().trouble());
        watch.step(Step::Unsure, 430);
        assert_eq!(watch.phase(), Phase::Unsure);
        watch.step(Step::Back, 460);
        assert_eq!(watch.phase(), Phase::Back);
        watch.step(Step::Lost, 500);
        assert_eq!(watch.phase(), Phase::Back);
        watch.step(Step::Still, 520);
        assert_eq!(watch.phase(), Phase::Joining);
    }

    #[test]
    fn a_full_page_and_a_full_disk_are_the_end() {
        let mut watch = Watch::default();
        watch.step(Step::Full, 10);
        watch.step(Step::Lost, 900);
        watch.step(Step::Lost, 1900);
        assert_eq!(watch.phase(), Phase::Full);
        watch.not_stored();
        assert_eq!(watch.phase(), Phase::NotStored);
        assert!(watch.phase().over() && !watch.phase().trouble());
        for phase in [
            Phase::Ready,
            Phase::Joining,
            Phase::Back,
            Phase::Lost,
            Phase::Unsure,
            Phase::Full,
            Phase::NotStored,
        ] {
            assert!(!phase.words().is_empty());
        }
    }

    #[test]
    fn it_turns_waits_for_the_page_to_rest_and_turns_again() {
        let mouse = Pt::new(50, 50);
        let mut auto = Auto::start(mouse);
        let next = |auto: &mut Auto, now| auto.next(now, mouse, Phase::Joining);
        assert_eq!(next(&mut auto, 0), Turn::Down);
        assert_eq!(next(&mut auto, 10), Turn::Wait(690));
        auto.moved(80);
        assert_eq!(next(&mut auto, 100), Turn::Wait(100));
        auto.moved(150);
        assert_eq!(next(&mut auto, 200), Turn::Wait(70));
        assert_eq!(next(&mut auto, 270), Turn::Down);
        // What moved before the turn is no answer to it.
        assert_eq!(next(&mut auto, 271), Turn::Wait(699));
    }

    #[test]
    fn it_stops_at_the_end_by_the_mouse_and_in_trouble() {
        let mouse = Pt::new(-5, 9);
        let mut auto = Auto::start(mouse);
        for turn in 0..3 {
            assert_eq!(auto.next(turn * 700, mouse, Phase::Joining), Turn::Down);
        }
        assert_eq!(
            auto.next(2100, mouse, Phase::Joining),
            Turn::Stop(Stopped::End)
        );
        // A turn that was answered begins the count again.
        auto.moved(2110);
        assert_eq!(auto.next(2300, mouse, Phase::Joining), Turn::Down);

        let mut auto = Auto::start(mouse);
        assert_eq!(auto.next(0, Pt::new(1, 9), Phase::Ready), Turn::Down);
        assert_eq!(
            auto.next(1, Pt::new(2, 9), Phase::Ready),
            Turn::Stop(Stopped::Mouse)
        );
        for phase in [Phase::Lost, Phase::Unsure, Phase::Full, Phase::NotStored] {
            assert_eq!(
                Auto::start(mouse).next(0, mouse, phase),
                Turn::Stop(Stopped::Trouble)
            );
        }
        for stopped in [
            Stopped::End,
            Stopped::Mouse,
            Stopped::Trouble,
            Stopped::Window,
            Stopped::Refused,
        ] {
            assert!(!stopped.words().is_empty());
        }
    }

    #[test]
    fn the_strip_stands_beside_the_region_and_on_the_display() {
        for dpi in [96, 144] {
            for (region, right) in [
                (Rect::new(300, 200, 400, 300), true),
                // At the right edge it goes to the left.
                (Rect::new(1000, 100, 440, 300), false),
                (Rect::new(300, 560, 400, 290), true),
                (Rect::new(300, 0, 400, 852), true),
            ] {
                let strip = strip_place(AREA, region, dpi).unwrap();
                assert_eq!(strip.intersect(region), None);
                assert_eq!(strip.x > region.x, right);
                assert_eq!(AREA.intersect(strip), Some(strip));
            }
        }
        let strip = strip_place(AREA, Rect::new(300, 200, 400, 300), 96);
        assert_eq!(strip, Some(Rect::new(710, 196, 100, 308)));
        // A whole display has no room for one.
        assert_eq!(strip_place(AREA, SCREEN, 96), None);
        // A low region gets one that still shows something.
        let low = strip_place(AREA, Rect::new(300, 800, 400, 64), 96).unwrap();
        assert_eq!((low.h, AREA.intersect(low)), (104, Some(low)));
    }

    #[test]
    fn the_strip_follows_the_place() {
        assert_eq!(strip_from(80, 100, 40), 0);
        assert_eq!(strip_from(500, 100, 480), 400);
        assert_eq!(strip_from(500, 100, 250), 200);
        assert_eq!(strip_from(500, 100, -30), 0);
    }

    #[test]
    fn a_page_is_fitted_and_never_enlarged() {
        let area = Rect::new(-100, 50, 800, 600);
        assert_eq!(fitted(area, 400, 1200), Rect::new(200, 50, 200, 600));
        assert_eq!(fitted(area, 400, 300), Rect::new(100, 200, 400, 300));
        // Thinner than a pixel is still a pixel.
        assert_eq!(fitted(area, 64, 60_000).w, 1);
        assert_eq!(fitted(area, 0, 10), Rect::default());
        assert_eq!(fitted(Rect::default(), 10, 10), Rect::default());
    }

    #[test]
    fn small_selections_and_gaps_between_displays_are_refused() {
        let displays = [SCREEN, Rect::new(1440, 100, 800, 600)];
        assert_eq!(refusal(Rect::new(1300, 200, 400, 300), &displays), None);
        assert!(refusal(Rect::new(1300, 20, 400, 300), &displays).is_some());
        assert!(refusal(Rect::new(0, 0, 63, 300), &displays).is_some());
        assert!(refusal(Rect::new(0, 0, 300, 63), &displays).is_some());
    }
}
