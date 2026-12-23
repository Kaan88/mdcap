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
};
use mdcap_model::geom::{Pt, Rect};
use mdcap_model::overlay::{ThumbnailAction, ThumbnailGesture};
use mdshared_text::image::Image;
use mdshared_ui::glyph;
use mdshared_ui::platform::motion_reduced;

use super::ResultBox;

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

/// The words of a notice, from what the capture's worker reports.
pub(super) fn words(message: &str, failure: Option<&str>) -> (Kind, Vec<Bit>) {
    let text = |s: &str| Bit::Text(s.into());
    let soft = |s: &str| Bit::Soft(s.into());
    if let Some(reason) = failure {
        let mut bits = vec![Bit::Icon(glyph::WARN, RED), text(message)];
        // The first sentence; the log has the rest.
        let reason = reason.split(". ").next().unwrap_or(reason).trim();
        if !reason.is_empty() && reason != message {
            bits.push(Bit::Soft(short(reason)));
        }
        bits.push(Bit::Action(OPEN.into()));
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
        (kind, bits): (Kind, Vec<Bit>),
        wait: bool,
    ) -> ResultBox<Option<Self>> {
        let kind = if wait { kind } else { Kind::Passing };
        let bits = bits
            .into_iter()
            .filter(|bit| kind == Kind::Trouble || !matches!(bit, Bit::Action(_)));
        let (x, y) = screen.point(pointer);
        let tag = draw
            .plate(screen, Plate::Notice, bits.collect())
            .beside(x, y, screen.area());
        let Some(sprite) = draw.own(screen, tag.bounds(), |p, _| tag.draw(p)) else {
            return Ok(None);
        };
        let tile = tile(&sprite);
        let window = if kind == Kind::Trouble {
            Notice::interactive(&tile)?
        } else {
            Notice::new(&tile)?
        };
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
    /// other programs only for the first seconds.
    pub fn hold(self) -> ResultBox<Ended> {
        const KEY: std::time::Duration = std::time::Duration::from_secs(10);
        let start = Instant::now();
        let mut key = Some(EscapeKey::register());
        let mut pressed = false;
        loop {
            let wait = key.as_ref().map(|_| KEY.saturating_sub(start.elapsed()));
            let event = next_event(wait.map(|left| left.as_millis() as u32))?;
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

fn tile(sprite: &Sprite) -> Tile<'_> {
    Tile {
        rect: sprite.rect,
        bgra: &sprite.bgra,
        serial: sprite.serial,
    }
}

// ---- The card ----------------------------------------------------------------------------------

/// A quick action on the card. A pin gets its place after Edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quick {
    Edit,
    Delete,
    Close,
}

pub(super) const QUICK: [Quick; 3] = [Quick::Edit, Quick::Delete, Quick::Close];

impl Quick {
    fn icon(self) -> &'static str {
        match self {
            Self::Edit => glyph::EDIT,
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
    /// The capture is to be deleted for good.
    Delete,
    Drag,
}

/// How long the card stays by itself, and after a Delete that can be taken back.
const STAYS_MS: u32 = 3000;
const UNDO_MS: u32 = 5000;
const RISE_MS: u32 = 160;

/// Shows the card until it is used or its time is up. The time starts again when the pointer
/// leaves it.
pub(super) fn card(
    draw: &mut Draw,
    screen: &Screen,
    picture: &Image,
    said: &str,
    scripted: bool,
    clock: Clock,
) -> ResultBox<CardEnd> {
    let size = (picture.width, picture.height);
    let mut card = Card::default();
    let mut laid = card.lay(draw, screen, size, said);
    let Some(mut sprite) = card.paint(draw, screen, &laid, picture) else {
        return Ok(CardEnd::Gone);
    };
    let window = if scripted {
        Notice::new(&tile(&sprite))?
    } else {
        Notice::interactive(&tile(&sprite))?
    };
    if scripted {
        eprintln!("thumbnail_ready=true");
    }
    let start = clock.now();
    let rises = !scripted && !motion_reduced();
    let whole = screen.device(laid.card.picture);
    let short = scripted && std::env::var_os("MDCAP_STANDBY_SPACING_MS").is_none();
    let mut since = start;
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
        let limit = match (short, card.deleting) {
            (true, _) => 80,
            (_, true) => UNDO_MS,
            _ => STAYS_MS,
        };
        let left = limit.saturating_sub(clock.ms(since, clock.now()));
        if left == 0 && !card.under_pointer {
            break;
        }
        // Under the pointer its time does not run, so only the pointer's leaving is looked for.
        let least = if card.under_pointer { 32 } else { 1 };
        let wait = if risen { left.clamp(least, 32) } else { 16 };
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
        if let Some(at) = at {
            card.under_pointer = whole.contains(at);
            if before.under_pointer && !card.under_pointer {
                since = clock.now();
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
                    since = clock.now();
                } else if let Some(action) = pressed.take().filter(|a| card.hot == Some(*a)) {
                    match action {
                        Quick::Edit => end = Some(CardEnd::Edit),
                        Quick::Close => end = Some(CardEnd::Gone),
                        Quick::Delete => {
                            card.deleting = true;
                            since = clock.now();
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
        let (kind, bits) = words(message, failure);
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
        let long = "x".repeat(200);
        let (_, bits) = said("Not saved", Some(&long));
        assert!(bits[1].chars().count() <= 60 && bits[1].ends_with('…'));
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
        card.deleting = true;
        let laid = card.lay(&mut draw, &screen, (800, 600), "Copied");
        assert_eq!(card.at(&screen, &laid, edit), None);
        let undo = on(laid.tag.action().unwrap());
        assert!(card.undo(&screen, &laid, undo) && picture.contains(undo));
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
