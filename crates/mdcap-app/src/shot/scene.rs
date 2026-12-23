//! What the overlay shows over the frozen picture, as sprites from the state of the aiming, the
//! annotation and the controls. Nothing here opens a window, so the pictures of
//! `scene_tests.rs` are made by this very code.

use std::rc::Rc;

use mdcap_capture::{PointerShape as Cursor, Tile};
use mdcap_draw::{
    Draw, Sprite, bar, dock,
    look::RED,
    marks::{Bit, LOUPE_N, Plate, Tag},
    scene::{Frame, Screen, covers},
};
use mdcap_model::{
    geom::{Pt, Rect},
    outline::Outline,
    overlay::Rounded,
    select::{Handle, Hit},
};
use mdshared_ui::gfx::Rect as BoxRect;
use mdshared_ui::overlay::Side as TipSide;

use super::{
    aim::{Aim, HoverTarget},
    annotate::Edit,
    chrome::{Body, Chrome, Host, Shows, Stage},
};
use crate::annotation::Tool;

/// What the rest of the shot says about the picture.
#[derive(Clone, Copy)]
pub(super) struct View {
    /// The desktop itself shows: only the frame does then, and thicker.
    pub live: bool,
    /// The capture ends with the selection, so nothing hangs on it.
    pub quiet: bool,
    /// Marks can be put on the picture.
    pub annotation: bool,
}

/// The countdown before a recording: the digit, and how much of it is left, 1 to 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Count {
    pub digit: u32,
    pub left: f32,
}

/// What stays bright in the dimming.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Bright {
    Pieces(Vec<Rect>, Option<Rounded>),
    /// A freeform line so far, which leaves everything dimmed.
    Line(Vec<Pt>),
    Outline(Outline),
}

/// One paint of the overlay.
pub(super) struct Scene {
    /// None on the live desktop, which is not dimmed.
    pub bright: Option<Bright>,
    pub sprites: Vec<Rc<Sprite>>,
    pub cursor: Cursor,
    /// What a click would take, for [`Aim::presented`].
    pub outline: Option<HoverTarget>,
}

impl Scene {
    /// The sprites as the overlay's windows take them.
    pub fn tiles(&self) -> Vec<Tile<'_>> {
        self.sprites
            .iter()
            .map(|sprite| Tile {
                rect: sprite.rect,
                bgra: &sprite.bgra,
                serial: sprite.serial,
            })
            .collect()
    }
}

/// How far a snapped edge is drawn past the corners.
const SNAP: f32 = 40.;

pub(super) fn scene(
    draw: &mut Draw,
    aim: &Aim<'_>,
    host: &Host<'_>,
    chrome: &mut Chrome,
    (view, count, said): (View, Option<Count>, Option<String>),
    pixel: impl Fn(Pt) -> Option<u32>,
) -> Scene {
    let words = chrome.stage >= Stage::Words;
    let shows = Shows {
        modes: !view.live && words,
        dock: !view.live && !view.quiet && words && count.is_none(),
    };
    let edit = host.edit();
    chrome.lay(aim, host, draw, shows);
    let selected = aim.selection.rect();
    let on_chrome = chrome.covers(aim.pointer) || chrome.open.is_some();
    let aiming = selected.is_none() && !aim.dragging() && !aim.armed();
    let outline = (aiming && !view.live && !on_chrome)
        .then(|| aim.outline())
        .flatten();
    let proposed = outline
        .map(|target| target.rect)
        .or_else(|| aim.armed_frame().filter(|_| !on_chrome));
    let rounded = if selected.is_some() {
        aim.rounded
    } else {
        outline.and_then(|target| target.rounded)
    };
    let pieces = aim.repeat.as_ref().map(|region| region.pieces.as_slice());
    let shown = selected.or(proposed);
    let cut = aim.cut();
    let stroke = aim.stroke();
    let bright = (!view.live).then(|| {
        if let Some(stroke) = stroke {
            Bright::Line(stroke.to_vec())
        } else if let Some(cut) = &cut {
            Bright::Outline(cut.clone())
        } else {
            Bright::Pieces(pieces.unwrap_or(shown.as_slice()).to_vec(), rounded)
        }
    });

    let mut sprites = Vec::new();
    if view.annotation {
        sprites.extend(edit.and_then(Edit::pointer_sprite));
    }
    // What a recording takes is red from the start.
    let marks = if edit.is_some() || draw.high_contrast() {
        draw.frame_colour()
    } else {
        RED
    };
    let screens: Vec<_> = aim.screens().collect();
    // The frame, on each display it reaches.
    let thick = if view.live || outline.is_some() || count.is_some() {
        2.
    } else {
        1.
    };
    for (i, screen) in screens.iter().enumerate() {
        let holds = |r: &Rect| r.intersect(screen.rect).is_some();
        if let Some(cut) = cut.as_ref().filter(|cut| holds(&cut.bounds())) {
            sprites.extend(draw.stroke(screen, cut.points(), true, marks));
            sprites.extend(draw.freeform_box(screen, cut.bounds()));
            continue;
        }
        if let Some(stroke) = stroke {
            sprites.extend(draw.stroke(screen, stroke, false, marks));
            continue;
        }
        let parts = pieces.unwrap_or(shown.as_slice());
        for (k, &rect) in parts.iter().enumerate().filter(|(_, r)| holds(r)) {
            let whole = covers(screen, rect);
            let frame = Frame {
                rounded: rounded.filter(|_| !whole),
                ..Frame::new(rect, if whole { 2. } else { thick }, marks)
            };
            sprites.extend(draw.frame(screen, (i * 16 + k) as i32, &frame));
        }
    }
    let at = aim.pointer;
    let pointed = aim.screen_at(at);
    let home = shown
        .and_then(|rect| aim.control_display(rect))
        .map(|display| aim.screen(&display));
    if let (Some(rect), Some(screen)) = (selected, &home)
        && !view.live
        && !aim.dragging()
        && count.is_none()
        && !edit.is_some_and(Edit::locked)
        && !covers(screen, rect)
    {
        sprites.extend(draw.handles(screen, rect, marks, cut.is_some()));
    }
    if let Some(rect) = selected
        && let Some((points, frame)) = edit.and_then(|edit| edit.object_marks(rect))
    {
        for screen in &screens {
            if let Some(frame) = frame.filter(|r| r.intersect(screen.rect).is_some()) {
                sprites.extend(draw.object_box(screen, frame));
            }
            let own: Vec<_> = points
                .iter()
                .copied()
                .filter(|&p| screen.rect.contains(p))
                .collect();
            sprites.extend(draw.object_handles(screen, &own));
        }
    }

    if let (Some(count), Some(rect), Some(screen)) = (count, selected, &home) {
        let on = rect.intersect(screen.rect).unwrap_or(rect);
        sprites.extend(draw.countdown(screen, on, count.digit, count.left));
    }
    let on_chrome = on_chrome || count.is_some();
    let crosshair = !view.live && !on_chrome && !aim.armed() && (aiming || aim.drawing_region());
    let small = !view.live && !on_chrome && aim.armed();
    if let Some(screen) = &pointed {
        if crosshair {
            for line in aim.snapped() {
                let r = shown.unwrap_or_default();
                let past = (SNAP * screen.scale()) as i32;
                let line = match line {
                    super::aim::Snapped::X(x) => Rect::new(x, r.y - past, 1, r.h + 2 * past),
                    super::aim::Snapped::Y(y) => Rect::new(r.x - past, y, r.w + 2 * past, 1),
                };
                sprites.extend(draw.snapped(screen, line, marks));
            }
            sprites.extend(draw.crosshair(screen, at));
        } else if small {
            sprites.extend(draw.small_cross(screen, at));
        }
    }
    // A reason that belongs to a panel stands at it, wherever the pointer is.
    let (note, said) = match (edit, said) {
        (None, said) if chrome.panel.is_some() => (said, None),
        (Some(edit), said) => (edit.note().map(Into::into), said),
        (None, said) => (None, said),
    };
    if words && count.is_none() {
        let dot = edit.is_none().then_some(marks);
        let quiet = said.is_none();
        tags(
            draw,
            aim,
            view,
            &mut sprites,
            (&pointed, &home),
            (outline, dot, said),
        );
        if aiming
            && crosshair
            && quiet
            && let Some(screen) = &pointed
        {
            let samples = mdcap_model::overlay::loupe_pixels(at, &pixel);
            let samples: [u32; LOUPE_N * LOUPE_N] = samples;
            sprites.extend(draw.loupe(screen, at, &samples));
        }
    }
    panels(draw, aim, edit, chrome, &mut sprites, note.as_deref());
    Scene {
        bright,
        sprites,
        cursor: cursor(
            aim,
            edit,
            chrome,
            view,
            crosshair || small || count.is_some(),
        ),
        outline,
    }
}

/// The plates: what is outlined, how large the selection is, and what there is to say.
fn tags(
    draw: &mut Draw,
    aim: &Aim<'_>,
    view: View,
    sprites: &mut Vec<Rc<Sprite>>,
    (pointed, home): (&Option<Screen>, &Option<Screen>),
    (outline, dot, said): (Option<HoverTarget>, Option<[u8; 3]>, Option<String>),
) {
    let at = aim.pointer;
    let size = |r: Rect| format!("{} × {}", r.w, r.h);
    aim.show_size_at(None);
    let mut put = |draw: &mut Draw, screen: &Screen, slot, bits, place: &dyn Fn(Tag) -> Tag| {
        let tag = place(draw.plate(screen, Plate::Tag, bits));
        sprites.extend(draw.tag(screen, slot, &tag));
        screen.device(tag.rect())
    };
    let typed = (!aim.size.is_empty() || aim.sizing).then(|| {
        vec![
            Bit::Mono(format!("{}|", aim.size)),
            Bit::Soft("Enter".into()),
        ]
    });
    let bits = match (aim.selection.rect(), outline) {
        (Some(r), _) if !view.live => typed.clone().or_else(|| {
            let mut bits: Vec<_> = dot.map(Bit::Dot).into_iter().collect();
            bits.push(Bit::Text(size(r)));
            if aim.cut().is_some() {
                bits.push(Bit::Soft("outside transparent".into()));
            } else if let Some(ratio) = aim.ratio() {
                bits.push(Bit::Soft(ratio));
            } else if home.as_ref().is_some_and(|screen| covers(screen, r)) {
                bits.push(Bit::Soft("Whole screen".into()));
            }
            Some(bits)
        }),
        (None, Some(target)) => Some(match aim.program(&target) {
            Some(name) => vec![Bit::Text(name), Bit::Soft(size(target.rect))],
            None => vec![Bit::Text(size(target.rect))],
        }),
        (None, None) => aim
            .armed_frame()
            .map(|r| vec![Bit::Text(size(r)), Bit::Soft("Click to place".into())]),
        _ => None,
    };
    let shown = aim
        .selection
        .rect()
        .or(outline.map(|target| target.rect))
        .or_else(|| aim.armed_frame());
    // While dragging the size goes with the pointer, which is where the eyes are.
    let beside = aim.dragging() || typed.is_some() && aim.selection.rect().is_none();
    if beside && let Some(screen) = pointed {
        let bits = match aim.stroke().and_then(bounds) {
            Some(r) => Some(vec![Bit::Text(size(r))]),
            None => bits.or(typed),
        };
        if let Some(bits) = bits {
            let (x, y) = screen.point(at);
            let area = screen.area();
            put(draw, screen, "size", bits, &|tag| tag.beside(x, y, area));
        }
    } else if let (Some(bits), Some(r), Some(screen)) = (bits, shown, home) {
        let (mut on, area) = (screen.logical(r), screen.area());
        if covers(screen, r) {
            on = on.inset(8.);
        }
        let place = put(draw, screen, "size", bits, &|tag| tag.over(on, area));
        aim.show_size_at(aim.selection.rect().map(|_| place));
    }
    if let Some(words) = said
        && let Some(screen) = pointed
    {
        let (x, y) = screen.point(at);
        // Over the pointer: under it is what the pointer is about to do.
        let spot = BoxRect::new(x + 15., y - 7., 0., 0.);
        let area = screen.area();
        let bits = vec![Bit::Text(words)];
        put(draw, screen, "said", bits, &|tag| tag.over(spot, area));
    }
}

fn bounds(points: &[Pt]) -> Option<Rect> {
    let (first, rest) = points.split_first()?;
    let start = Rect::new(first.x, first.y, 1, 1);
    Some(
        rest.iter()
            .fold(start, |r, p| r.union(Rect::new(p.x, p.y, 1, 1))),
    )
}

/// The panel, the text mode's card, and over them the tooltip or the menu.
fn panels(
    draw: &mut Draw,
    aim: &Aim<'_>,
    edit: Option<&Edit>,
    chrome: &Chrome,
    sprites: &mut Vec<Rc<Sprite>>,
    note: Option<&str>,
) {
    let Some(panel) = &chrome.panel else {
        return;
    };
    let screen = &panel.screen;
    let open = chrome.open.as_ref().map(|open| open.from);
    let hover = chrome.hover.filter(|_| open.is_none());
    match &panel.body {
        Body::Bar(bar) => {
            let state = bar::State {
                hover,
                pressed: chrome.pressed,
                open,
                high_contrast: false,
            };
            let sprite = draw.bar(screen, "bar", bar, &state);
            sprites.extend(match chrome.stage {
                Stage::Bar(part) if part < 255 && aim.selection.rect().is_none() => {
                    sprite.map(|sprite| Rc::new(sprite.faded(part)))
                }
                _ => sprite,
            });
        }
        Body::Dock(dock) => {
            let state = dock::State {
                hover,
                pressed: chrome.pressed,
                ..Default::default()
            };
            sprites.extend(draw.dock(screen, dock, &state));
        }
    }
    sprites.extend(edit.and_then(|edit| edit.text_card_sprite(draw, aim)));
    if let Some(open) = &chrome.open {
        sprites.extend(draw.menu(&open.screen, &open.menu, &(open.from, open.turn)));
        return;
    }
    // A reason something could not be done stands where the tooltips do.
    let whole = panel.rect();
    let side = match &panel.body {
        Body::Dock(dock) => dock.side() == dock::Side::Under,
        Body::Bar(bar) => !bar.opens_up(),
    };
    let note = note.map(|text| dock::Tip {
        text,
        anchor: whole,
        side: if side { TipSide::Below } else { TipSide::Above },
    });
    let tip = hover
        .filter(|_| chrome.pressed.is_none())
        .and_then(|control| panel.tip(control));
    sprites.extend(note.or(tip).and_then(|tip| draw.tip(screen, tip)));
}

/// The pointer's shape. Where lines are drawn through it there is none: the cross of the system
/// would lie over the pixel that is aimed at.
fn cursor(
    aim: &Aim<'_>,
    edit: Option<&Edit>,
    chrome: &Chrome,
    view: View,
    crossed: bool,
) -> Cursor {
    if chrome.covers(aim.pointer) || chrome.held() {
        return Cursor::Arrow;
    }
    if crossed {
        return Cursor::Hidden;
    }
    if view.live || view.quiet {
        return Cursor::Cross;
    }
    let Some(rect) = aim.selection.rect() else {
        return Cursor::Cross;
    };
    let inside = rect.contains(aim.pointer);
    if edit.is_some_and(|edit| edit.text_view().is_some()) {
        return if inside { Cursor::Text } else { Cursor::Arrow };
    }
    if let Some(edit) = edit.filter(|edit| edit.locked()) {
        return match edit.tool() {
            _ if !inside => Cursor::Arrow,
            Tool::Select => Cursor::Arrow,
            Tool::Text => Cursor::Text,
            _ => Cursor::Cross,
        };
    }
    if aim.on_size(aim.pointer) {
        return Cursor::Text;
    }
    match aim.selection.hit(aim.pointer, 7) {
        Hit::Handle(Handle::N | Handle::S) => Cursor::Vertical,
        Hit::Handle(Handle::E | Handle::W) => Cursor::Horizontal,
        Hit::Handle(Handle::NW | Handle::SE) => Cursor::Falling,
        Hit::Handle(Handle::NE | Handle::SW) => Cursor::Rising,
        _ => Cursor::Cross,
    }
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
