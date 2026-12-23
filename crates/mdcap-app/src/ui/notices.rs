//! Info bars at the top of a view's content: what needs reading or a decision, in place of words
//! in the title row. Every bar the window has to say is stacked, worst first; none is dropped.
//!
//! A bar's height depends on its wrapped text, so bars are laid out once, when what they say or
//! their room changes ([`Notices::place`]), and drawing, hit tests and the accessibility tree
//! read that layout. A view lays its content out under [`Notices::room`].

use super::{commands::Command, look::*};
use mdshared_ui::{
    gfx::{Painter, Rect},
    infobar::{self, ActionKind, Hit, InfoBar, Parts, Severity},
    overlay::{RichToast, Toast, ToastHit},
};
use std::time::{Duration, Instant};

/// What a bar is about. One bar a topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Topic {
    /// The edits on screen could not be saved.
    Save,
    /// The capture can be looked at and nothing more.
    ViewOnly,
    /// A copy, a save or a drag that failed.
    Delivery,
    /// An edit that was refused.
    Edit,
    /// A star or a deletion that failed.
    Library,
    /// A capture asked for from the Capture menu that could not be started.
    Capture,
    /// The resident is another build.
    Restart,
    /// The library's journal is damaged, was repaired or could not be read again.
    History,
    Cleanup,
    /// Recordings that still owe a copy to the user's folder.
    FolderCopies,
    /// Something done in Settings that failed and has no row of its own to say so.
    Settings,
    /// The settings file is missing, damaged or holds something this version does not know.
    SettingsFile,
    /// The open capture cannot be shown or played.
    Open,
    /// The recording's trim was not saved.
    Trim,
    /// How the last export ended.
    Export,
    /// The saved trim could not be read.
    Cuts,
    Playback,
    Sound,
    /// The recording's file is cut short.
    Damage,
}

/// What a bar's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Repair,
    Settings,
    /// Save the edits again, or give them up.
    Retry,
    Discard,
    /// Show the copy of the capture in the user's own folder.
    ShowCopy,
    SettingsFile,
    /// Show the file an export wrote.
    ShowExport,
    /// Save the trim again.
    SaveTrim,
}

impl Act {
    const ALL: [Self; 8] = [
        Self::Repair,
        Self::Settings,
        Self::Retry,
        Self::Discard,
        Self::ShowCopy,
        Self::SettingsFile,
        Self::ShowExport,
        Self::SaveTrim,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Repair => "Repair library",
            Self::Settings => "Open Settings",
            Self::Retry => Command::Retry.face().label,
            Self::Discard => Command::Discard.face().label,
            Self::ShowCopy => "Show the copy",
            Self::SettingsFile => "Open the file",
            Self::ShowExport => Command::ShowInFolder.face().label,
            Self::SaveTrim => Command::Retry.face().label,
        }
    }

    /// Giving something up is the quieter of two buttons.
    fn kind(self) -> ActionKind {
        match self {
            Self::Discard => ActionKind::Subtle,
            _ => ActionKind::Secondary,
        }
    }
}

/// One thing to say.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Notice {
    pub topic: Topic,
    pub severity: Severity,
    pub title: String,
    pub text: String,
    /// Its buttons, first to last.
    pub acts: Vec<Act>,
    /// Whether the user can put it away. It comes back when its words change.
    pub closable: bool,
}

impl Notice {
    pub fn new(topic: Topic, severity: Severity, title: &str, text: impl Into<String>) -> Self {
        Self {
            topic,
            severity,
            title: title.into(),
            text: text.into(),
            acts: Vec::new(),
            closable: true,
        }
    }

    pub fn act(mut self, act: Act) -> Self {
        self.acts.push(act);
        self
    }

    pub fn stays(mut self) -> Self {
        self.closable = false;
        self
    }

    fn bar(&self) -> InfoBar {
        let mut bar = InfoBar::new(self.severity, &self.title, &self.text)
            .side_actions(true)
            .closable(self.closable);
        for act in &self.acts {
            bar = bar.action_with(*act as u32, act.label(), act.kind());
        }
        bar
    }

    /// The bar's words in one line, for a screen reader.
    pub fn words(&self) -> String {
        match (self.title.as_str(), self.text.as_str()) {
            ("", text) => text.into(),
            (title, "") => title.into(),
            (title, text) => format!("{title}. {text}"),
        }
    }
}

/// A bar where it is drawn.
pub(super) struct Placed {
    pub notice: Notice,
    pub rect: Rect,
    bar: InfoBar,
    parts: Parts,
}

impl Placed {
    /// The bar's buttons and where they are.
    pub fn buttons(&self) -> impl Iterator<Item = (Act, Rect)> + '_ {
        self.parts.actions.iter().filter_map(|(id, rect)| {
            let act = Act::ALL.into_iter().find(|act| *act as u32 == *id)?;
            Some((act, *rect))
        })
    }

    pub fn close(&self) -> Option<Rect> {
        self.parts.close
    }
}

/// What a press on a bar asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Press {
    Act(Act),
    Close(Topic),
}

/// The bars of the window.
#[derive(Default)]
pub(super) struct Notices {
    placed: Vec<Placed>,
    /// What [`Notices::place`] was last given, so an event that changes nothing costs nothing.
    given: Option<(Vec<Notice>, Rect, f32)>,
    put_away: Vec<Notice>,
    room: f32,
    hover: Option<(Topic, Hit)>,
    pressed: Option<(Topic, Hit)>,
}

/// The widest a bar gets.
const WIDEST: f32 = 760.;

impl Notices {
    /// Lays out `notices` at the top of `area`, the content under a view's bar, at `scale`.
    /// Returns whether anything changed. `painter` is asked for only when something did.
    pub fn place(
        &mut self,
        notices: Vec<Notice>,
        area: Rect,
        scale: f32,
        measure: impl FnOnce(&mut dyn FnMut(&mut Painter)),
    ) -> bool {
        self.put_away.retain(|old| notices.contains(old));
        let given = (notices, area, scale);
        if self.given.as_ref() == Some(&given) {
            return false;
        }
        let shown: Vec<Notice> = given
            .0
            .iter()
            .filter(|notice| !self.put_away.contains(notice))
            .cloned()
            .collect();
        self.given = Some(given);
        let w = (area.w - 2. * S3).clamp(0., WIDEST);
        let stack = Rect::new(
            (area.cx() - w / 2.).round(),
            area.y + S3,
            w,
            (area.h - S3).max(0.),
        );
        let mut placed = Vec::new();
        if !shown.is_empty() {
            measure(&mut |p| {
                let bars: Vec<InfoBar> = shown.iter().map(Notice::bar).collect();
                let rects = infobar::stack_layout(p, stack, &bars);
                placed = shown
                    .iter()
                    .zip(bars)
                    .zip(rects)
                    .map(|((notice, bar), rect)| Placed {
                        notice: notice.clone(),
                        parts: bar.parts(p, rect),
                        rect,
                        bar,
                    })
                    .collect();
            });
        }
        self.room = placed
            .last()
            .map_or(0., |last| (last.rect.bottom() - area.y).round());
        self.placed = placed;
        // What was under the pointer may have moved from under it.
        self.hover = None;
        self.pressed = None;
        true
    }

    /// The bars as they are drawn, first to last.
    pub fn placed(&self) -> &[Placed] {
        &self.placed
    }

    /// How much of the content's top the bars take: 0 without any.
    pub fn room(&self) -> f32 {
        self.room
    }

    /// Whether a point lies on a bar, so that what is under it does not get the pointer.
    pub fn over(&self, x: f32, y: f32) -> bool {
        self.placed.iter().any(|bar| bar.rect.contains(x, y))
    }

    fn at(&self, x: f32, y: f32) -> Option<(Topic, Hit)> {
        self.placed.iter().find_map(|bar| {
            if !bar.rect.contains(x, y) {
                return None;
            }
            let on = |r: Rect| r.contains(x, y);
            let hit = if bar.parts.close.is_some_and(on) {
                Hit::Close
            } else {
                let (id, _) = bar.parts.actions.iter().find(|(_, r)| on(*r))?;
                Hit::Action(*id)
            };
            Some((bar.notice.topic, hit))
        })
    }

    /// The pointer moved, or left with `None`. Returns whether a button's look changed.
    pub fn pointer(&mut self, at: Option<(f32, f32)>) -> bool {
        let hover = at.and_then(|(x, y)| self.at(x, y));
        std::mem::replace(&mut self.hover, hover) != hover
    }

    /// A press at a point. Returns whether it was a bar's.
    pub fn press(&mut self, x: f32, y: f32) -> bool {
        self.pressed = self.at(x, y);
        self.hover = self.pressed;
        self.over(x, y)
    }

    /// Whether a press on a bar's button is held.
    pub fn held(&self) -> bool {
        self.pressed.is_some()
    }

    /// The press was let go at a point: what it asks for when it is still on its button.
    pub fn release(&mut self, x: f32, y: f32) -> Option<Press> {
        let (topic, hit) = self.pressed.take()?;
        if self.at(x, y) != Some((topic, hit)) {
            return None;
        }
        match hit {
            Hit::Close => Some(Press::Close(topic)),
            Hit::Action(id) => Act::ALL
                .into_iter()
                .find(|act| *act as u32 == id)
                .map(Press::Act),
        }
    }

    /// Lets go of a held press without acting on it.
    pub fn cancel(&mut self) -> bool {
        self.pressed.take().is_some()
    }

    /// Puts a topic's bar away until its words change. The next [`Notices::place`] lays the
    /// rest out again.
    pub fn close(&mut self, topic: Topic) {
        if let Some(bar) = self
            .placed
            .iter()
            .find(|bar| bar.notice.topic == topic && bar.notice.closable)
        {
            self.put_away.push(bar.notice.clone());
            self.given = None;
        }
    }

    pub fn draw(&self, p: &mut Painter, look: &Look) {
        for bar in &self.placed {
            let own = |hit: Option<(Topic, Hit)>| {
                hit.filter(|(topic, _)| *topic == bar.notice.topic)
                    .map(|(_, hit)| hit)
            };
            let state = infobar::Look {
                hover: own(self.hover),
                pressed: own(self.pressed),
                high_contrast: look.high_contrast,
                ..Default::default()
            };
            infobar::draw_infobar_with(p, &look.pal, bar.rect, &bar.bar, state);
        }
    }
}

/// What a toast's link does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Link {
    /// Take the last deletion back.
    Undo,
}

/// How long a toast without a link stays.
const SAID: Duration = Duration::from_millis(2_600);

/// Something that went well, said for a moment over the view's foot. What went wrong is an info
/// bar, which stays.
pub(super) struct Said {
    toast: Toast,
    pub link: Option<Link>,
    /// When it goes; `None` once it is going.
    pub until: Option<Instant>,
    placed: Option<RichToast>,
    hover: Option<ToastHit>,
}

impl Said {
    pub fn new(text: impl Into<String>, now: Instant) -> Self {
        Self {
            toast: Toast::new(text),
            link: None,
            until: Some(now + SAID),
            placed: None,
            hover: None,
        }
    }

    /// The same with a link, until `until`.
    pub fn link(mut self, link: Link, until: Instant) -> Self {
        let label = match link {
            Link::Undo => "Undo",
        };
        self.toast = self.toast.action(label);
        self.link = Some(link);
        self.until = Some(until);
        self
    }

    pub fn text(&self) -> &str {
        self.toast.text()
    }

    /// Whether it is still there to be read and pressed.
    pub fn live(&self) -> bool {
        self.until.is_some()
    }

    /// Whether a point is on one with a link, and whether on the link itself.
    pub fn at(&self, x: f32, y: f32) -> Option<bool> {
        // Words alone are in nobody's way.
        let placed = self
            .placed
            .as_ref()
            .filter(|_| self.live() && self.link.is_some())?;
        placed.hit(x, y).map(|hit| hit == ToastHit::Action)
    }

    /// Where it is, and its link.
    pub fn places(&self) -> (Rect, Option<Rect>) {
        self.placed
            .as_ref()
            .map_or((Rect::default(), None), |placed| {
                (placed.rect, placed.action)
            })
    }

    /// The pointer moved or left. Whether the link's look changed.
    pub fn pointer(&mut self, at: Option<(f32, f32)>) -> bool {
        let placed = self.placed.as_ref();
        let hover = at.and_then(|(x, y)| placed?.hit(x, y));
        std::mem::replace(&mut self.hover, hover) != hover
    }

    /// Draws it `there` (0 to 1), the middle of its bottom edge at `at` and at most `w` wide.
    pub fn draw(&mut self, p: &mut Painter, look: &Look, at: (f32, f32), w: f32, there: f32) {
        let placed = self.toast.place(p, at.0, at.1, w);
        placed.draw_presence(p, &look.pal, there, self.hover);
        self.placed = Some(placed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_text::bitmap::Bitmap;
    use mdshared_ui::gfx::Gfx;

    const AREA: Rect = Rect::new(129., 89., 991., 651.);

    fn place(notices: &mut Notices, wanted: &[Notice], area: Rect) -> bool {
        notices.place(wanted.to_vec(), area, 1., |lay| {
            let mut bitmap = Bitmap::new(1, 1);
            let mut gfx = Gfx::new();
            lay(&mut Painter::new(&mut bitmap, &mut gfx, 1.));
        })
    }

    fn history() -> Notice {
        Notice::new(
            Topic::History,
            Severity::Warning,
            "Some history could not be read",
            "3 damaged journal records.",
        )
        .act(Act::Repair)
    }

    fn failed(text: &str) -> Notice {
        Notice::new(Topic::Delivery, Severity::Error, "", text)
    }

    #[test]
    fn every_notice_is_shown_and_the_content_starts_under_the_last() {
        let mut notices = Notices::default();
        assert_eq!(notices.room(), 0.);
        assert!(place(
            &mut notices,
            &[failed("Copy failed"), history()],
            AREA
        ));
        let [first, last] = notices.placed() else {
            panic!("both are shown")
        };
        assert_eq!(first.rect.y, AREA.y + S3);
        assert!(last.rect.y > first.rect.bottom());
        assert_eq!(last.rect.w, WIDEST);
        assert_eq!(notices.room(), (last.rect.bottom() - AREA.y).round());
        // Nothing changed: nothing is laid out again.
        assert!(!place(
            &mut notices,
            &[failed("Copy failed"), history()],
            AREA
        ));
        assert!(place(&mut notices, &[], AREA));
        assert_eq!(notices.room(), 0.);
    }

    #[test]
    fn a_button_acts_where_it_is_drawn_and_only_when_let_go_on_it() {
        let mut notices = Notices::default();
        place(&mut notices, &[history()], AREA);
        let (act, r) = notices.placed()[0].buttons().next().unwrap();
        assert_eq!(act, Act::Repair);
        assert!(notices.press(r.cx(), r.cy()));
        assert_eq!(
            notices.release(r.cx(), r.cy()),
            Some(Press::Act(Act::Repair))
        );
        assert!(notices.press(r.cx(), r.cy()));
        assert_eq!(notices.release(0., 0.), None);
        assert!(!notices.held());
        // A press on the bar beside its buttons is the bar's and does nothing.
        let bar = notices.placed()[0].rect;
        assert!(notices.press(bar.x + 2., bar.y + 2.));
        assert_eq!(notices.release(bar.x + 2., bar.y + 2.), None);
        assert!(!notices.press(AREA.x, AREA.bottom() - 1.));
    }

    #[test]
    fn a_bar_can_have_two_buttons_and_each_does_its_own() {
        let mut notices = Notices::default();
        let save = Notice::new(Topic::Save, Severity::Error, "Changes not saved", "Full.")
            .act(Act::Retry)
            .act(Act::Discard)
            .stays();
        for area in [AREA, Rect::new(1., 89., 559., 271.)] {
            place(&mut notices, std::slice::from_ref(&save), area);
            let all: Vec<_> = notices.placed()[0].buttons().collect();
            assert_eq!(all.len(), 2, "{area:?}");
            for (act, r) in all {
                notices.press(r.cx(), r.cy());
                assert_eq!(notices.release(r.cx(), r.cy()), Some(Press::Act(act)));
            }
        }
    }

    #[test]
    fn a_notice_put_away_comes_back_only_with_other_words() {
        let mut notices = Notices::default();
        place(&mut notices, &[failed("Copy failed")], AREA);
        let close = notices.placed()[0].close().unwrap();
        notices.press(close.cx(), close.cy());
        let press = notices.release(close.cx(), close.cy());
        assert_eq!(press, Some(Press::Close(Topic::Delivery)));
        notices.close(Topic::Delivery);
        assert!(place(&mut notices, &[failed("Copy failed")], AREA));
        assert!(notices.placed().is_empty());
        place(&mut notices, &[failed("Copy failed: busy")], AREA);
        assert_eq!(notices.placed().len(), 1);
        // The same failure said again after it was over is news again.
        notices.close(Topic::Delivery);
        place(&mut notices, &[], AREA);
        place(&mut notices, &[failed("Copy failed: busy")], AREA);
        assert_eq!(notices.placed().len(), 1);
    }

    #[test]
    fn a_notice_that_stays_has_no_close_button_and_a_narrow_one_keeps_its_button() {
        let mut notices = Notices::default();
        let narrow = Rect::new(1., 89., 559., 271.);
        place(&mut notices, &[history().stays()], narrow);
        let bar = &notices.placed()[0];
        assert!(bar.close().is_none());
        assert!(bar.rect.x >= narrow.x + S3 - 1. && bar.rect.right() <= narrow.right() - S3 + 1.);
        let (_, button) = bar.buttons().next().unwrap();
        assert!(button.x >= bar.rect.x && button.right() <= bar.rect.right());
        assert!(button.y >= bar.rect.y && button.bottom() <= bar.rect.bottom());
        notices.close(Topic::History);
        place(&mut notices, &[history().stays()], narrow);
        assert_eq!(notices.placed().len(), 1);
    }
}
