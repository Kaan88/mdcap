//! What a finished capture leaves on the desktop: a notice beside the pointer, or the quiet
//! flow's card in the corner. Neither takes the focus.

use std::path::Path;
use std::time::Instant;

use mdcap_capture::{Clock, EscapeKey, Event, Key, Notice, Tile, next_event};
use mdcap_draw::{
    Draw, Sprite,
    look::{AMBER, PLATE, RED},
    marks::{Bit, CornerCard, Plate, Tag, done, draw_quick},
    scene::Screen,
    spoken::sentences,
};
use mdcap_model::geom::{Pt, Rect};
use mdcap_model::overlay::{ThumbnailAction, ThumbnailGesture};
use mdshared_text::image::Image;
use mdshared_ui::glyph;
use mdshared_ui::platform::motion_reduced;

use super::{ResultBox, chrome::Arrival, staying::Staying};

/// How a notice behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// It goes by itself, and clicks go through it.
    Passing,
    /// Something was not done: it stays until it is pressed, and has the way on.
    Trouble,
}

/// The way on from a problem, and from a folder a capture was saved in.
pub(super) const OPEN: &str = "Open";

/// A quiet key over nothing. No picture anybody wanted is lost with it, so it goes by itself.
pub(super) const NO_WINDOW: &str = "No window under the pointer";

/// What a notice says, and how it behaves.
pub(super) type Words = (Kind, Vec<Bit>);

/// The words of a notice, from what the capture's worker reports. `opens` is that the capture is
/// in the library as it was taken, so that Open leads to it.
pub(super) fn words(message: &str, failure: Option<&str>, opens: bool) -> Words {
    let text = |s: &str| Bit::Text(s.into());
    let soft = |s: &str| Bit::Soft(s.into());
    if message == NO_WINDOW {
        return (
            Kind::Passing,
            vec![Bit::Icon(glyph::WARN, AMBER), text(message)],
        );
    }
    if let Some(reason) = failure {
        let mut bits = vec![Bit::Icon(glyph::WARN, RED), text(message)];
        // The first sentence; the log has the rest.
        let reason = reason.split(". ").next().unwrap_or(reason).trim();
        if !reason.is_empty() && reason != message {
            bits.push(Bit::Soft(short(reason)));
        }
        if opens {
            bits.push(Bit::Action(OPEN.into()));
        }
        return (Kind::Trouble, bits);
    }
    if message == crate::folder_copy::UNCERTAIN || message.contains("failed") {
        let mut parts = message.splitn(2, ". ");
        let mut bits = vec![
            Bit::Icon(glyph::WARN, AMBER),
            text(parts.next().unwrap_or(message)),
        ];
        bits.extend(parts.next().map(|rest| soft(rest.trim_end_matches('.'))));
        return (Kind::Passing, bits);
    }
    let bits = match message.split_once(' ') {
        Some(("Copied", size)) if size.contains('×') => vec![done(), text("Copied"), soft(size)],
        _ if message.starts_with("Copied") || message.starts_with("Saved") => {
            vec![done(), text(message)]
        }
        _ => vec![text(message)],
    };
    (Kind::Passing, bits)
}

/// As much of a reason as fits beside a pointer.
fn short(reason: &str) -> String {
    const MOST: usize = 60;
    if reason.chars().count() <= MOST {
        return reason.into();
    }
    let cut: String = reason.chars().take(MOST - 1).collect();
    format!("{}…", cut.trim_end())
}

pub(super) struct LiveNotice {
    window: Notice,
    sprite: Sprite,
    kind: Kind,
    /// Where the way on is pressed.
    action: Option<Rect>,
}

/// How a problem's notice ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Gone,
    Open,
}

impl LiveNotice {
    /// Shows a notice right of and under the pointer. `wait` is that a problem can stay: it
    /// takes presses then.
    pub fn show(
        draw: &mut Draw,
        screen: &Screen,
        pointer: Pt,
        (kind, bits): Words,
        wait: bool,
    ) -> ResultBox<Option<Self>> {
        let kind = if wait { kind } else { Kind::Passing };
        let bits = bits
            .into_iter()
            .filter(|bit| kind == Kind::Trouble || !matches!(bit, Bit::Action(_)));
        let bits: Vec<Bit> = bits.collect();
        let words = aloud(&bits);
        let (x, y) = screen.point(pointer);
        let tag = draw
            .plate(screen, Plate::Notice, bits)
            .beside(x, y, screen.work());
        let Some(sprite) = draw.own(screen, tag.bounds(), |p, _| tag.draw(p)) else {
            return Ok(None);
        };
        let tile = tile(&sprite);
        let window = if kind == Kind::Trouble {
            Notice::interactive(&tile)?
        } else {
            Notice::new(&tile)?
        };
        window.says(&words);
        Ok(Some(Self {
            window,
            action: tag.action().map(|r| screen.device(r)),
            sprite,
            kind,
        }))
    }

    pub fn stays(&self) -> bool {
        self.kind == Kind::Trouble
    }

    /// Holds a passing notice and fades it.
    pub fn fade(self, clock: Clock, scripted: bool) -> ResultBox<()> {
        let tile = tile(&self.sprite);
        let start = clock.now();
        let (hold, fade) = if scripted { (25, 55) } else { (1600, 160) };
        let fade = if motion_reduced() { 0 } else { fade };
        loop {
            let elapsed = clock.ms(start, clock.now());
            if elapsed >= hold + fade {
                break;
            }
            if elapsed >= hold {
                self.window
                    .opacity(&tile, (255 * (hold + fade - elapsed) / fade) as u8)?;
            }
            next_event(Some(if elapsed < hold { hold - elapsed } else { 16 }))?;
        }
        Ok(())
    }

    /// Leaves a problem up until it is pressed. `Esc` ends it as well, but is kept from the
    /// other programs only for the first seconds, and not while there is work left: a capture
    /// taken then has its overlay beside this child, and needs the key.
    ///
    /// The resident has been told how the capture ended before this: nothing may wait for a
    /// notice. Once `settled` says that the child's work is done, the resident hears that too,
    /// and may end the notice for the next capture or a quit.
    pub fn hold(self, staying: &mut Staying, settled: impl Fn() -> bool) -> ResultBox<Ended> {
        const KEY: std::time::Duration = std::time::Duration::from_secs(10);
        const LOOK: std::time::Duration = std::time::Duration::from_millis(100);
        let mut key = None;
        let mut pressed = false;
        if !settled() {
            staying.in_use();
        }
        let mut works = true;
        loop {
            if works && settled() {
                works = false;
                staying.notice();
                key = Some((EscapeKey::register(), Instant::now()));
            }
            let wait = key
                .as_ref()
                .map(|(_, since)| KEY.saturating_sub(since.elapsed()));
            let look = works.then_some(LOOK);
            let next = wait.into_iter().chain(look).min();
            let event = next_event(next.map(|left| left.as_millis() as u32))?;
            if wait.is_some_and(|left| left.is_zero()) {
                key = None;
            }
            match event {
                Event::Close | Event::Right | Event::Key(Key::Escape) => return Ok(Ended::Gone),
                Event::Down(at, _) => pressed = self.sprite.rect.contains(at),
                Event::Up(at, _) if pressed => {
                    return Ok(match self.action {
                        Some(action) if action.contains(at) => Ended::Open,
                        _ => Ended::Gone,
                    });
                }
                _ => {}
            }
        }
    }
}

/// A notice's words as a screen reader speaks them, each part a sentence.
fn aloud(bits: &[Bit]) -> String {
    let words = bits.iter().filter_map(|bit| match bit {
        Bit::Text(s) | Bit::Soft(s) | Bit::Mono(s) | Bit::Action(s) => Some(sentences(s)),
        _ => None,
    });
    words.collect::<Vec<_>>().join(". ")
}

fn tile(sprite: &Sprite) -> Tile<'_> {
    Tile {
        rect: sprite.rect,
        bgra: &sprite.bgra,
        serial: sprite.serial,
    }
}

// ---- The card ----------------------------------------------------------------------------------

/// A quick action on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quick {
    Edit,
    Pin,
    Delete,
    Close,
}

pub(super) const QUICK: [Quick; 4] = [Quick::Edit, Quick::Pin, Quick::Delete, Quick::Close];

impl Quick {
    fn icon(self) -> &'static str {
        match self {
            Self::Edit => glyph::EDIT,
            Self::Pin => glyph::PIN,
            Self::Delete => glyph::DELETE,
            Self::Close => glyph::CLOSE,
        }
    }
}

/// What the card shows now.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Card {
    /// The pointer is on it: it stays, and has its actions.
    pub under_pointer: bool,
    pub hot: Option<Quick>,
    /// Delete was pressed. It can be taken back for as long as the card is up.
    pub deleting: bool,
}

/// The card's rectangles: the picture, and where Undo is pressed while it is there.
pub(super) struct Laid {
    pub card: CornerCard,
    tag: Tag,
}

impl Card {
    pub fn lay(&self, draw: &mut Draw, screen: &Screen, size: (u32, u32), said: &str) -> Laid {
        let card = CornerCard::place(size, screen.work());
        let bits = if self.deleting {
            vec![
                Bit::Icon(glyph::DELETE, [255; 3]),
                Bit::Text("Deleted".into()),
                Bit::Action("Undo".into()),
            ]
        } else {
            vec![done(), Bit::Text(said.into())]
        };
        let tag = card.tag(draw.plate(screen, Plate::Tag, bits));
        Laid { card, tag }
    }

    /// The card as one picture, moved down by `drop` and `k` of its opacity.
    pub fn paint(
        &self,
        draw: &mut Draw,
        screen: &Screen,
        laid: &Laid,
        picture: &Image,
    ) -> Option<Sprite> {
        let quick = laid.card.actions(QUICK.len());
        draw.own(screen, laid.card.bounds(), |p, _| {
            laid.card.draw(p, |p, r, radius| {
                p.rbox(r, radius, PLATE);
                let (cut, at) = covering(picture, r);
                let radius = if at == r { radius } else { 0. };
                p.image(&cut.rgba, cut.width, cut.height, at, radius, 1.);
            });
            laid.tag.draw(p);
            if self.under_pointer && !self.deleting {
                for (r, action) in quick.iter().zip(QUICK) {
                    draw_quick(p, *r, action.icon(), self.hot == Some(action));
                }
            }
        })
    }

    /// What a screen reader is told of it. Its buttons are named although they show only under
    /// the pointer: that is how a reader's user finds them.
    fn words(&self, said: &str) -> String {
        if self.deleting {
            "mdcap: Deleted. Undo".into()
        } else {
            format!("mdcap: {said}. Edit, Pin to the screen, Delete, Close")
        }
    }

    /// The action at a point.
    pub fn at(&self, screen: &Screen, laid: &Laid, at: Pt) -> Option<Quick> {
        let (x, y) = screen.point(at);
        let quick = laid.card.actions(QUICK.len());
        (self.under_pointer && !self.deleting)
            .then(|| quick.iter().position(|r| r.contains(x, y)))
            .flatten()
            .map(|i| QUICK[i])
    }

    fn undo(&self, screen: &Screen, laid: &Laid, at: Pt) -> bool {
        let (x, y) = screen.point(at);
        self.deleting && laid.tag.action().is_some_and(|r| r.contains(x, y))
    }
}

/// The middle of a picture that fills `r`, and where it goes: all of `r`, or the picture's own
/// size in the middle of it when it is smaller.
fn covering(
    picture: &Image,
    r: mdshared_ui::gfx::Rect,
) -> (std::borrow::Cow<'_, Image>, mdshared_ui::gfx::Rect) {
    use std::borrow::Cow;
    let (w, h) = (picture.width, picture.height);
    let k = (r.w / w as f32).max(r.h / h as f32).min(1.);
    let part = |all: u32, room: f32| ((room / k).round() as u32).clamp(1, all);
    let (cw, ch) = (part(w, r.w), part(h, r.h));
    let (x, y) = ((w - cw) / 2, (h - ch) / 2);
    let cut = if (cw, ch) == (w, h) {
        Cow::Borrowed(picture)
    } else {
        let row = |y: u32| {
            let from = (y as usize * w as usize + x as usize) * 4;
            &picture.rgba[from..from + cw as usize * 4]
        };
        let rgba: Vec<u8> = (y..y + ch).flat_map(row).copied().collect();
        Image::new(cw, ch, rgba).map_or(Cow::Borrowed(picture), Cow::Owned)
    };
    let (dw, dh) = (
        (w as f32 * k).min(r.w).max(1.),
        (h as f32 * k).min(r.h).max(1.),
    );
    let at = if dw + 1. >= r.w && dh + 1. >= r.h {
        r
    } else {
        mdshared_ui::gfx::Rect::new(r.cx() - dw / 2., r.cy() - dh / 2., dw, dh)
    };
    (cut, at)
}

/// What the card came to.
pub(super) enum CardEnd {
    Gone,
    Edit,
    /// It goes on the screen as a pin.
    Pin,
    /// The capture is to be deleted for good.
    Delete,
    Drag,
}

/// How long the card stays by itself, and after a Delete that can be taken back.
const STAYS_MS: u32 = 3000;
const UNDO_MS: u32 = 5000;
const RISE_MS: u32 = 160;
/// How long a pointer that does not move keeps it there. A hand left on the mouse is not a use,
/// and a quit and the library's cleanup wait for the card.
const PARKED_MS: u32 = 20_000;

/// How long the card is still up. The times are the caller's milliseconds.
#[derive(Clone, Copy, Debug, Default)]
struct Life {
    /// Since when its time runs.
    since: u32,
    /// Where and when the pointer last moved on it.
    seen: Option<(Pt, u32)>,
}

impl Life {
    /// Begins its time again.
    fn again(&mut self, now: u32) {
        *self = Self {
            since: now,
            seen: None,
        };
    }

    /// Takes in a pointer on the card.
    fn pointed(&mut self, at: Pt, now: u32) {
        if self.seen.is_none_or(|(before, _)| before != at) {
            self.seen = Some((at, now));
        }
    }

    /// What is left of its time, or `None` while the pointer on it stops that.
    fn left(&self, now: u32, deleting: bool) -> Option<u32> {
        let (from, long) = match self.seen {
            _ if deleting => (self.since, UNDO_MS),
            Some((_, moved)) if now < moved.saturating_add(PARKED_MS) => return None,
            Some((_, moved)) => (moved + PARKED_MS, STAYS_MS),
            None => (self.since, STAYS_MS),
        };
        Some(long.saturating_sub(now.saturating_sub(from)))
    }
}

/// Shows the card until it is used or its time is up. The time starts again when the pointer
/// leaves it. A card that comes up under a resting pointer lets its presses through until the
/// pointer has been elsewhere.
pub(super) fn card(
    draw: &mut Draw,
    screen: &Screen,
    picture: &Image,
    said: &str,
    scripted: bool,
    clock: Clock,
    staying: &mut Staying,
) -> ResultBox<CardEnd> {
    let size = (picture.width, picture.height);
    let mut card = Card::default();
    let mut laid = card.lay(draw, screen, size, said);
    let Some(mut sprite) = card.paint(draw, screen, &laid, picture) else {
        return Ok(CardEnd::Gone);
    };
    let window = Notice::new(&tile(&sprite))?;
    window.says(&card.words(said));
    if scripted {
        eprintln!("thumbnail_ready=true");
    }
    let start = clock.now();
    let rises = !scripted && !motion_reduced();
    let whole = screen.device(laid.card.picture);
    let short = scripted && std::env::var_os("MDCAP_STANDBY_SPACING_MS").is_none();
    let mut life = Life::default();
    let mut arrival = Arrival::default();
    let mut risen = !rises;
    let mut gesture = ThumbnailGesture::default();
    let mut pressed = None;
    loop {
        let age = clock.ms(start, clock.now());
        if !risen {
            // It comes up by 8 as it appears.
            let part = (age.min(RISE_MS) * 255 / RISE_MS) as u8;
            risen = part == 255;
            let away = (8. * screen.scale() * f32::from(255 - part) / 255.).round() as i32;
            let mut tile = tile(&sprite);
            tile.rect.y += away;
            window.opacity(&tile, part.max(1))?;
        }
        let left = if short {
            Some(80_u32.saturating_sub(age))
        } else {
            life.left(age, card.deleting)
        };
        if left == Some(0) {
            break;
        }
        if card.under_pointer || card.deleting {
            staying.in_use();
        }
        // While its time does not run, only the pointer's leaving is looked for.
        let wait = if risen {
            left.unwrap_or(32).min(32)
        } else {
            16
        };
        let event = next_event(Some(wait))?;
        if super::event_closed(event) {
            break;
        }
        if scripted {
            continue;
        }
        // The pointer can leave the card without a word: its window hears nothing outside it.
        let at = match event {
            Event::Down(at, _) | Event::Move(at, ..) | Event::Up(at, _) => Some(at),
            _ => mdcap_capture::pointer_position(),
        };
        let before = card.clone();
        let now = clock.ms(start, clock.now());
        if let Some(at) = at {
            let on_it = whole.contains(at);
            let clear = arrival.clear(on_it);
            window.let_through(!clear);
            card.under_pointer = on_it && clear;
            if card.under_pointer {
                life.pointed(at, now);
            } else if before.under_pointer {
                life.again(now);
            }
            card.hot = card.at(screen, &laid, at);
        }
        let mut end = None;
        match event {
            Event::Down(at, _) => {
                pressed = card.hot;
                if pressed.is_none() && !card.undo(screen, &laid, at) {
                    gesture.down(whole, at);
                }
                if whole.contains(at) {
                    window.capture_pointer(true);
                }
            }
            Event::Move(at, _, held) => {
                if gesture.moved(at, held) == Some(ThumbnailAction::Drag) && !card.deleting {
                    end = Some(CardEnd::Drag);
                }
            }
            Event::Up(at, _) => {
                window.capture_pointer(false);
                let clicked = gesture.up(whole, at) == Some(ThumbnailAction::Edit);
                if card.undo(screen, &laid, at) {
                    card.deleting = false;
                    life.again(now);
                } else if let Some(action) = pressed.take().filter(|a| card.hot == Some(*a)) {
                    match action {
                        Quick::Edit => end = Some(CardEnd::Edit),
                        Quick::Pin => end = Some(CardEnd::Pin),
                        Quick::Close => end = Some(CardEnd::Gone),
                        Quick::Delete => {
                            card.deleting = true;
                            life.again(now);
                        }
                    }
                } else if clicked && !card.deleting {
                    end = Some(CardEnd::Edit);
                }
            }
            _ => {}
        }
        if let Some(end) = end {
            window.capture_pointer(false);
            return Ok(end);
        }
        // A deleted capture's card goes under the pointer as well.
        card.under_pointer &= !card.deleting;
        if card != before {
            laid = card.lay(draw, screen, size, said);
            if let Some(next) = card.paint(draw, screen, &laid, picture) {
                sprite = next;
                window.opacity(&tile(&sprite), 255)?;
            }
            window.says(&card.words(said));
        }
    }
    Ok(if card.deleting {
        CardEnd::Delete
    } else {
        CardEnd::Gone
    })
}

/// Deletes a capture the user threw away from its card. It asks for the library's own way, so a
/// starred or an open capture is refused as anywhere else.
pub(super) fn delete(root: &Path, id: &str) -> ResultBox<()> {
    let id = mdcap_model::ids::CaptureId::parse(id).ok_or("Invalid screenshot ID")?;
    Ok(mdcap_library::retention::delete(root, id)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(message: &str, failure: Option<&str>) -> (Kind, Vec<String>) {
        read(words(message, failure, true))
    }

    fn read((kind, bits): Words) -> (Kind, Vec<String>) {
        let text = |bit: Bit| match bit {
            Bit::Text(s) | Bit::Soft(s) | Bit::Mono(s) => Some(s),
            Bit::Action(s) => Some(format!("[{s}]")),
            _ => None,
        };
        (kind, bits.into_iter().filter_map(text).collect())
    }

    #[test]
    fn a_copy_says_its_size_apart_and_goes_by_itself() {
        let (kind, bits) = said("Copied 780 × 352", None);
        assert_eq!(kind, Kind::Passing);
        assert_eq!(bits, ["Copied", "780 × 352"]);
        assert_eq!(said("Copied as file", None).1, ["Copied as file"]);
        assert_eq!(said("Saved", None).1, ["Saved"]);
    }

    #[test]
    fn a_failure_stays_with_its_reason_and_a_way_on() {
        let (kind, bits) = said(
            "Clipboard busy",
            Some("Saved to the library. The clipboard is in use"),
        );
        assert_eq!(kind, Kind::Trouble);
        assert_eq!(bits, ["Clipboard busy", "Saved to the library", "[Open]"]);
        // A capture that is not in the library has nothing to open.
        let (kind, bits) = read(words("Discard failed", Some("The file is in use"), false));
        assert_eq!(kind, Kind::Trouble);
        assert_eq!(bits, ["Discard failed", "The file is in use"]);
        let long = "x".repeat(200);
        let (_, bits) = said("Not saved", Some(&long));
        assert!(bits[1].chars().count() <= 60 && bits[1].ends_with('…'));
    }

    #[test]
    fn a_quiet_key_over_nothing_says_so_and_goes() {
        for opens in [true, false] {
            let (kind, bits) = read(words(NO_WINDOW, Some(NO_WINDOW), opens));
            assert_eq!((kind, bits), (Kind::Passing, vec![NO_WINDOW.into()]));
        }
    }

    #[test]
    fn the_cards_time_runs_again_from_the_pointers_leaving_and_a_parked_pointer_does_not_stop_it() {
        let mut life = Life::default();
        assert_eq!(life.left(0, false), Some(STAYS_MS));
        assert_eq!(life.left(STAYS_MS, false), Some(0));
        let (a, b) = (Pt::new(5, 5), Pt::new(6, 5));
        life.pointed(a, 1_000);
        life.pointed(b, 9_000);
        life.pointed(b, 20_000);
        assert_eq!(life.left(9_000 + PARKED_MS - 1, false), None);
        assert_eq!(life.left(9_000 + PARKED_MS, false), Some(STAYS_MS));
        assert_eq!(life.left(9_000 + PARKED_MS + STAYS_MS, false), Some(0));
        life.again(12_000);
        assert_eq!(life.left(12_500, false), Some(STAYS_MS - 500));
        // A deletion's time runs whatever the pointer does.
        life.again(30_000);
        life.pointed(a, 30_100);
        assert_eq!(life.left(30_000, true), Some(UNDO_MS));
        assert_eq!(life.left(30_000 + UNDO_MS, true), Some(0));
    }

    #[test]
    fn a_copy_that_missed_its_folder_says_so_in_two_parts() {
        let (kind, bits) = said("Copied as file. Folder save failed", None);
        assert_eq!(kind, Kind::Passing);
        assert_eq!(bits, ["Copied as file", "Folder save failed"]);
        assert_eq!(said(crate::folder_copy::UNCERTAIN, None).1.len(), 2);
    }

    #[test]
    fn the_cards_actions_are_there_only_under_the_pointer_and_undo_after_a_delete() {
        let rect = Rect::new(-1920, 0, 1920, 1080);
        let screen = Screen {
            rect,
            work: Rect { h: 1032, ..rect },
            dpi: 96,
        };
        let mut draw = Draw::new(true);
        let mut card = Card::default();
        let laid = card.lay(&mut draw, &screen, (800, 600), "Copied");
        let picture = screen.device(laid.card.picture);
        assert_eq!(picture.right(), -16);
        assert_eq!(picture.bottom(), 1032 - 16);
        let on = |r: mdshared_ui::gfx::Rect| {
            let r = screen.device(r);
            Pt::new(r.x + r.w / 2, r.y + r.h / 2)
        };
        let edit = on(laid.card.actions(QUICK.len())[0]);
        assert_eq!(card.at(&screen, &laid, edit), None);
        card.under_pointer = true;
        assert_eq!(card.at(&screen, &laid, edit), Some(Quick::Edit));
        let pin = on(laid.card.actions(QUICK.len())[1]);
        assert_eq!(card.at(&screen, &laid, pin), Some(Quick::Pin));
        card.deleting = true;
        let laid = card.lay(&mut draw, &screen, (800, 600), "Copied");
        assert_eq!(card.at(&screen, &laid, edit), None);
        let undo = on(laid.tag.action().unwrap());
        assert!(card.undo(&screen, &laid, undo) && picture.contains(undo));
    }

    #[test]
    fn a_notice_and_a_card_are_spoken_with_what_can_be_done() {
        let (_, bits) = words("Copied 780 × 352", None, true);
        assert_eq!(aloud(&bits), "Copied. 780 × 352");
        let (_, bits) = words("Not saved", Some("The disk is full"), true);
        assert_eq!(aloud(&bits), "Not saved. The disk is full. Open");
        let mut card = Card::default();
        assert_eq!(
            card.words("Copied"),
            "mdcap: Copied. Edit, Pin to the screen, Delete, Close"
        );
        card.deleting = true;
        assert_eq!(card.words("Copied"), "mdcap: Deleted. Undo");
    }

    #[test]
    fn a_picture_fills_its_card_and_a_small_one_keeps_its_size() {
        let picture = |w: u32, h: u32| Image::new(w, h, vec![9; (w * h * 4) as usize]).unwrap();
        let r = mdshared_ui::gfx::Rect::new(10., 20., 232., 130.);
        for (w, h, cw, ch) in [
            (464, 260, 464, 260),
            (928, 260, 464, 260),
            (232, 900, 232, 130),
        ] {
            let wide = picture(w, h);
            let (cut, at) = covering(&wide, r);
            assert_eq!(((cut.width, cut.height), at), ((cw, ch), r));
        }
        let tiny = picture(20, 10);
        let (cut, at) = covering(&tiny, r);
        assert_eq!((cut.width, cut.height), (20, 10));
        assert_eq!((at.w, at.h, at.cx(), at.cy()), (20., 10., r.cx(), r.cy()));
    }
}
