//! A question that has to be answered before anything else: a card over the window, dimmed
//! behind it, with what is asked, what a yes means and two buttons. "No" has the keyboard, and
//! Esc, a press beside the card and closing the window are a no as well.
//!
//! Whoever asks waits on its own thread ([`ask`]), as it would on a system message box; the
//! window's thread never does.

use std::{
    collections::VecDeque,
    sync::mpsc,
    time::{Duration, Instant},
};

use mdshared_ui::{
    a11y::{
        self,
        accesskit::{Action, ActionRequest, NodeId},
    },
    anim::{fluent, pop},
    controls::button::{self, Kind},
    gfx::{Face, Painter, Rect},
    host::{Button, Cx, Event},
    keys::KeyName,
    overlay::{self, DIALOG_FOOTER_H, DIALOG_PAD, DIALOG_RISE},
    scroll::scrollbar,
};

use super::{Msg, Shell, access::add, look::*, parts, text::wrap};

/// The widest the card gets.
const W: f32 = 460.;
const T_HEAD: f32 = 16.;
const HEAD_LINE: f32 = 22.;
const LINE: f32 = 19.;
/// Between two paragraphs, and before a list's lines.
const GAP: f32 = 10.;
const INDENT: f32 = 14.;
/// How long a question stands before a yes counts: it comes when a worker is done, and a press
/// on its way to something else must not answer it.
const YES_AFTER: Duration = Duration::from_millis(500);

/// What is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Question {
    pub title: String,
    /// Paragraphs with an empty line between them. Lines that begin with spaces are a list.
    pub text: String,
    /// The buttons' words.
    pub yes: &'static str,
    pub no: &'static str,
    /// A yes deletes something for good.
    pub deletes: bool,
}

/// A question on its way to the window, with where the answer goes. One that is dropped
/// unanswered is a no.
pub(super) struct Asked {
    question: Question,
    answer: mpsc::Sender<bool>,
}

/// Asks the user in the window and waits for the answer. Not for the window's own thread. A
/// window that is gone answers no.
pub(super) fn ask(send: impl FnOnce(Msg) -> bool, question: Question) -> bool {
    let (answer, wait) = mpsc::channel();
    // One that is not taken is dropped, and answers no by that.
    let _ = send(Msg::Ask(Asked { question, answer }));
    wait.recv().unwrap_or(false)
}

/// The questions of the window: the first one is open, the rest wait.
#[derive(Default)]
pub(super) struct Dialogs {
    open: VecDeque<Asked>,
    /// The answered question, until it has faded.
    leaving: Option<Question>,
    /// The keyboard is on the yes.
    on_yes: bool,
    hover: Option<bool>,
    pressed: Option<bool>,
    scroll: f32,
    since: Option<Instant>,
}

impl Dialogs {
    pub fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    fn push(&mut self, asked: Asked) {
        self.open.push_back(asked);
        if self.open.len() == 1 {
            self.begin();
        }
    }

    fn begin(&mut self) {
        self.on_yes = false;
        self.hover = None;
        self.pressed = None;
        self.scroll = 0.;
        self.since = Some(Instant::now());
    }

    fn answer(&mut self, yes: bool) {
        if let Some(asked) = self.open.pop_front() {
            // Whoever asked may have given up.
            let _ = asked.answer.send(yes);
            self.leaving = Some(asked.question);
            self.begin();
        }
    }

    /// The window closes: every question is answered no.
    pub fn close(&mut self) {
        self.open.clear();
        self.leaving = None;
    }
}

/// A line of the text where it stands.
#[derive(Clone, Debug, PartialEq)]
struct Line {
    text: String,
    y: f32,
    indent: f32,
    /// The first of a list's entry.
    dot: bool,
}

/// A question laid out in a window.
#[derive(Clone, Debug)]
struct Laid {
    card: Rect,
    title: Vec<String>,
    /// The part between the title and the footer, which scrolls when it is too low.
    body: Rect,
    lines: Vec<Line>,
    height: f32,
    /// No, then yes.
    buttons: [Rect; 2],
}

impl Laid {
    fn new(
        question: &Question,
        (w, h): (f32, f32),
        measure: &mut dyn FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let inner = W.min(w - 32.) - 2. * DIALOG_PAD;
        // The title is bolder than what it is measured in.
        let title = wrap(&question.title, T_HEAD, inner * 0.94, measure);
        let mut lines = Vec::new();
        let mut y = 0.;
        for part in question.text.split("\n\n") {
            if y > 0. {
                y += GAP;
            }
            let entries: Vec<&str> = part
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            let list = entries.len() > 1;
            for entry in entries {
                let indent = if entry.starts_with(' ') { INDENT } else { 0. };
                for (i, text) in wrap(entry, T_BODY, inner - indent, measure)
                    .into_iter()
                    .enumerate()
                {
                    let dot = i == 0 && indent > 0. && list;
                    lines.push(Line {
                        text,
                        y,
                        indent,
                        dot,
                    });
                    y += LINE;
                }
            }
        }
        let head = DIALOG_PAD + title.len() as f32 * HEAD_LINE + S2;
        let foot = DIALOG_FOOTER_H + 1. + S4;
        let card = overlay::dialog_card(W, head + y + foot, w, h);
        let body = Rect::new(
            card.x + DIALOG_PAD,
            card.y + head,
            card.w - 2. * DIALOG_PAD,
            (card.h - head - foot).max(0.),
        );
        let by = card.bottom() - 1. - DIALOG_FOOTER_H / 2. - button::HEIGHT / 2.;
        let mut width = |label: &str| (measure(Face::Semibold, T_BODY, label) + 40.).max(96.);
        let (no_w, yes_w) = (width(question.no).round(), width(question.yes).round());
        let no = Rect::new(card.right() - DIALOG_PAD - no_w, by, no_w, button::HEIGHT);
        let yes = Rect::new(no.x - S2 - yes_w, by, yes_w, button::HEIGHT);
        Self {
            card,
            title,
            body,
            lines,
            height: y,
            buttons: [no, yes],
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<bool> {
        let at = self.buttons.iter().position(|r| r.contains(x, y))?;
        Some(at == 1)
    }

    /// How far the text can scroll.
    fn over(&self) -> f32 {
        (self.height - self.body.h).max(0.)
    }

    fn draw(&self, p: &mut Painter, look: &Look, question: &Question, on: &Dialogs) {
        let pal = &look.pal;
        overlay::draw_dialog_card(p, pal, self.card);
        let x = self.body.x;
        for (i, line) in self.title.iter().enumerate() {
            let cy = self.card.y + DIALOG_PAD + (i as f32 + 0.5) * HEAD_LINE - 2.;
            p.text(Face::Semibold, T_HEAD, x, cy, line, pal.text, self.body.w);
        }
        let old = p.clip(self.body);
        for line in &self.lines {
            let cy = self.body.y + line.y + LINE / 2. - on.scroll;
            if line.dot {
                parts::dot(p, x + 4., cy, 1.75, pal.muted);
            }
            let w = self.body.w - line.indent + 2.;
            p.text(
                Face::Ui,
                T_BODY,
                x + line.indent,
                cy,
                &line.text,
                pal.text,
                w,
            );
        }
        p.restore(old);
        let room = Rect::new(self.body.x, self.body.y, self.body.w + S4, self.body.h);
        if let Some((track, thumb)) = scrollbar(room, self.height, self.body.h, on.scroll) {
            mdshared_ui::scroll::draw_scrollbar(p, pal, track, thumb, false);
        }
        let kinds = [
            Kind::Secondary,
            if question.deletes {
                Kind::Destructive
            } else {
                Kind::Primary
            },
        ];
        for (i, (r, label)) in self
            .buttons
            .iter()
            .zip([question.no, question.yes])
            .enumerate()
        {
            let yes = i == 1;
            let state = button::Look {
                hovered: on.hover == Some(yes),
                pressed: on.pressed == Some(yes) && on.hover == Some(yes),
                focused: on.is_open() && on.on_yes == yes,
                high_contrast: look.high_contrast,
                ..Default::default()
            };
            button::draw(p, pal, *r, label, kinds[i], state);
        }
    }
}

const YES: &str = "dialog-yes";
const NO: &str = "dialog-no";

impl Shell {
    /// Someone asks something.
    pub(super) fn asked(&mut self, cx: &mut Cx<'_, Msg>, asked: Asked) {
        // What is open or held in the window gives way.
        self.capture_menu = None;
        self.menu = None;
        self.library.menu = None;
        self.leave_view(cx);
        self.dialogs.push(asked);
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    fn dialog(&self, cx: &mut Cx<'_, Msg>) -> Option<Laid> {
        let question = &self.dialogs.open.front()?.question;
        let (size, scale) = (cx.size(), cx.scale());
        let mut bitmap = mdshared_text::bitmap::Bitmap::new(1, 1);
        let mut p = Painter::new(&mut bitmap, cx.gfx()?, scale);
        Some(Laid::new(question, size, &mut |face, size, text| {
            p.measure(face, size, text)
        }))
    }

    /// Gives an event to the open question. While there is one the pointer and the keyboard are
    /// its alone; only the window's own buttons go on working.
    pub(super) fn dialog_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        if !self.dialogs.is_open() {
            return false;
        }
        let Some(laid) = self.dialog(cx) else {
            return false;
        };
        let rects = self.rects(cx);
        let caption = |x, y| matches!(rects.hit(x, y), Some(super::Part::Caption(_)));
        let on = &mut self.dialogs;
        let mut answer = None;
        match event {
            Event::PointerMove { x, y }
            | Event::Press { x, y, .. }
            | Event::Release { x, y, .. }
                if on.pressed.is_none() && caption(*x, *y) =>
            {
                on.hover = None;
                return false;
            }
            Event::PointerMove { x, y } => on.hover = laid.hit(*x, *y),
            Event::PointerLeave => {
                on.hover = None;
                cx.request_redraw_all();
                return false;
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                on.hover = laid.hit(*x, *y);
                on.pressed = on.hover;
                if !laid.card.contains(*x, *y) {
                    answer = Some(false);
                }
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                let pressed = on.pressed.take();
                answer = pressed.filter(|_| laid.hit(*x, *y) == pressed);
            }
            Event::PressLost { .. } => on.pressed = None,
            Event::Wheel { dy, .. } => on.scroll = (on.scroll - dy).clamp(0., laid.over()),
            Event::Key(k) => match k.name {
                Some(KeyName::Escape) => answer = Some(false),
                Some(KeyName::Enter | KeyName::Space) if !k.repeat => answer = Some(on.on_yes),
                Some(KeyName::Tab | KeyName::Left | KeyName::Right) => on.on_yes = !on.on_yes,
                Some(KeyName::Down) => on.scroll = (on.scroll + 2. * LINE).min(laid.over()),
                Some(KeyName::Up) => on.scroll = (on.scroll - 2. * LINE).max(0.),
                _ => {}
            },
            Event::Action(action) => answer = dialog_action(action),
            Event::Press { .. } | Event::Release { .. } | Event::MenuKey { .. } => {}
            // The window's own: its size, its theme, its end.
            _ => return false,
        }
        let stood = on.since.is_some_and(|since| since.elapsed() >= YES_AFTER);
        if let Some(yes) = answer.filter(|yes| !yes || stood) {
            on.answer(yes);
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
        true
    }

    /// Draws the open question over the window, or the last one while it goes.
    pub(super) fn draw_dialog(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter) {
        let size = cx.size();
        let open = self.dialogs.is_open();
        let t = cx.anim().toggle("dialog", open, fluent::MOVE);
        if !open && t <= 0. {
            self.dialogs.leaving = None;
        }
        let on = &self.dialogs;
        let asked = on.open.front().map(|asked| &asked.question);
        let Some(question) = asked.or(on.leaving.as_ref()) else {
            return;
        };
        let look = self.look;
        let laid = Laid::new(question, size, &mut |face, size, text| {
            p.measure(face, size, text)
        });
        overlay::draw_backdrop_presence(p, &look.pal, size.0, size.1, t);
        let bounds = overlay::dialog_bounds(laid.card);
        pop(p, bounds, t, (0., DIALOG_RISE), |p| {
            laid.draw(p, &look, question, on);
        });
    }

    /// The question for a screen reader, which finds nothing else in the window while it is
    /// open: the node of the card and of the button the keyboard is on.
    pub(super) fn dialog_nodes(
        &self,
        cx: &mut Cx<'_, Msg>,
        tree: &mut a11y::Tree,
    ) -> Option<(NodeId, NodeId)> {
        let laid = self.dialog(cx)?;
        let question = &self.dialogs.open.front()?.question;
        let text = question.text.split_whitespace().collect::<Vec<_>>();
        let text = a11y::text(&text.join(" "), "dialog-text", laid.body);
        let said = add(tree, "dialog-text", text);
        let [no, yes] = laid.buttons;
        let yes = add(tree, YES, a11y::button(question.yes, YES, yes, false));
        let no = add(tree, NO, a11y::button(question.no, NO, no, false));
        let card = a11y::dialog(
            &question.title,
            "dialog",
            laid.card,
            true,
            vec![said, yes, no],
        );
        let card = add(tree, "dialog", card);
        Some((card, if self.dialogs.on_yes { yes } else { no }))
    }
}

/// The answer a screen reader gave.
fn dialog_action(request: &ActionRequest) -> Option<bool> {
    if request.action != Action::Click {
        return None;
    }
    let node = request.target_node;
    [(YES, true), (NO, false)]
        .into_iter()
        .find(|(name, _)| a11y::id(name) == node)
        .map(|(_, yes)| yes)
}

#[cfg(test)]
mod tests {
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    use super::*;

    fn question() -> Question {
        Question {
            title: "Clean the library with these limits?".into(),
            text: "mdcap then deletes these for good, by itself, while it is idle:\n\n    \
                   captures older than 90 days\n    the oldest captures while the library is \
                   larger than 20 GB\n\nNow that is 12 captures (1.30 GB).\n\nA deleted capture \
                   can't be brought back."
                .into(),
            yes: "Use these limits",
            no: "Cancel",
            deletes: true,
        }
    }

    fn even(_: Face, size: f32, text: &str) -> f32 {
        text.chars().count() as f32 * size * 0.5
    }

    #[test]
    fn a_question_shows_all_of_its_words_in_any_window() {
        let question = question();
        for size in [(1120., 740.), (560., 360.), (320., 240.)] {
            let laid = Laid::new(&question, size, &mut even);
            let window = Rect::new(0., 0., size.0, size.1);
            assert!(window.contains(laid.card.x, laid.card.y));
            assert!(laid.card.right() <= size.0 && laid.card.bottom() <= size.1);
            let said: Vec<&str> = laid.lines.iter().map(|line| line.text.as_str()).collect();
            let words =
                |text: &str| -> Vec<String> { text.split_whitespace().map(Into::into).collect() };
            assert_eq!(words(&said.join(" ")), words(&question.text));
            // What does not fit is reached by scrolling.
            let last = laid.lines.last().unwrap();
            assert!(last.y + LINE - laid.over() <= laid.body.h + 0.5);
            for (yes, r) in [(false, laid.buttons[0]), (true, laid.buttons[1])] {
                assert_eq!(laid.hit(r.cx(), r.cy()), Some(yes));
                assert!(laid.card.contains(r.x, r.y) && r.y >= laid.body.bottom());
            }
        }
        let laid = Laid::new(&question, (1120., 740.), &mut even);
        assert_eq!(laid.over(), 0.);
        assert_eq!(laid.lines.iter().filter(|line| line.dot).count(), 2);
    }

    /// Whoever asks gets one answer; a window that closes or is gone answers no.
    #[test]
    fn only_a_yes_is_a_yes() {
        let asked = |dialogs: &mut Dialogs| {
            let (answer, wait) = mpsc::channel();
            dialogs.push(Asked {
                question: question(),
                answer,
            });
            wait
        };
        let mut dialogs = Dialogs::default();
        let (first, second, third) = (
            asked(&mut dialogs),
            asked(&mut dialogs),
            asked(&mut dialogs),
        );
        assert!(dialogs.is_open() && !dialogs.on_yes);
        dialogs.on_yes = true;
        dialogs.answer(true);
        // The next question starts on its own no.
        assert!(dialogs.is_open() && !dialogs.on_yes);
        dialogs.answer(false);
        dialogs.close();
        assert!(!dialogs.is_open());
        assert_eq!((first.recv(), second.recv()), (Ok(true), Ok(false)));
        assert!(third.recv().is_err());
        assert!(!ask(
            |msg| {
                drop(msg);
                false
            },
            question()
        ));
        assert!(ask(
            |msg| {
                let Msg::Ask(asked) = msg else { panic!() };
                asked.answer.send(true).is_ok()
            },
            question()
        ));
    }

    /// Draws a question into PNGs in the folder `MDCAP_SPECIMEN` names.
    #[test]
    #[ignore = "draws pictures to look at"]
    fn specimen_of_the_question() {
        let out = std::env::var("MDCAP_SPECIMEN").unwrap();
        for (w, h) in [(1120., 740.), (560., 360.)] {
            for dark in [false, true] {
                let look = Look::new(dark);
                let mut bitmap = Bitmap::new(w as u32, h as u32);
                let mut gfx = Gfx::new();
                let mut p = Painter::new(&mut bitmap, &mut gfx, 1.);
                p.fill(Rect::new(0., 0., w, h), look.card());
                overlay::draw_backdrop(&mut p, &look.pal, w, h);
                let mut dialogs = Dialogs::default();
                dialogs.push(Asked {
                    question: question(),
                    answer: mpsc::channel().0,
                });
                let question = question();
                let laid = Laid::new(&question, (w, h), &mut |f, s, t| p.measure(f, s, t));
                laid.draw(&mut p, &look, &question, &dialogs);
                let theme = if dark { "dark" } else { "light" };
                let name = format!("question-{w}x{h}-{theme}.png");
                bitmap
                    .write_png(&std::path::Path::new(&out).join(name))
                    .unwrap();
            }
        }
    }
}
