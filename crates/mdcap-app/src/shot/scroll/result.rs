//! The finished page, shown whole over the dimmed desktop, and what can be done with it. It
//! is already in the library, so closing this loses nothing. It is not marked up here: a page
//! several screens high does not fit one, and the main window's editor has it at full size.

use std::sync::Arc;

use mdcap_capture::{
    Display, Event, HINT_PIN, Key, Overlay, RegionCopy, Spoken, Tile, Wake, work_area,
};
use mdcap_draw::{
    Draw, Sprite, icons,
    spoken::{PAGE, panel},
    toolbar::{Group, Item, ROW, Row, Strip},
};
use mdcap_library::annotations::Document;
use mdcap_model::{
    geom::{Pt, Rect},
    scroll::{TAG_H, fitted},
};
use mdshared_ui::{gfx::Rect as BoxRect, glyph};

use super::{Action, Host, Input, Ready, Request, ResultBox, finish::Cut};
use crate::recognise::{Finished, TextMode};

/// Room round the page at 96 dots per inch: at the sides, over it for the plate, and under it
/// for the bar.
const SIDE: f32 = 32.;
const OVER: f32 = 20. + TAG_H;
const UNDER: f32 = ROW + 28.;
const GAP: f32 = 12.;
const BAR_W: f32 = 622.;
/// The longest note the bar has room for beside its buttons. A longer one, as the reader of the
/// text can give, is on a plate over the bar.
const NOTE: usize = 40;
const STORED: &str = "In the library";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Edit,
    Text,
    Pin,
    Save,
    Copy,
    Close,
}

fn px(display: Display, v: f32) -> i32 {
    (v * display.dpi as f32 / 96.).round() as i32
}

/// Where the page may be shown on a display.
fn space(display: Display) -> Rect {
    let area = work_area(display.rect);
    let (side, over, under) = (px(display, SIDE), px(display, OVER), px(display, UNDER));
    Rect::new(
        area.x + side,
        area.y + over,
        (area.w - 2 * side).max(1),
        (area.h - over - under).max(1),
    )
}

/// The largest size a page is shown in on a display.
pub(super) fn room(display: Display) -> (u32, u32) {
    let space = space(display);
    (space.w as u32, space.h as u32)
}

fn items(rect: Rect, dpi: u32, note: &str, reading: bool) -> Strip<Choice> {
    let scale = dpi as f32 / 96.;
    Strip::layout(
        BoxRect::new(0., 0., rect.w as f32 / scale, rect.h as f32 / scale),
        Row {
            left: vec![Group::new(vec![Item::caption(note)])],
            right: vec![
                Group::new(vec![
                    Item::button(
                        Choice::Edit,
                        None,
                        "Edit",
                        false,
                        "Edit in the main window \u{b7} Ctrl+E",
                    ),
                    Item::icon(
                        Choice::Text,
                        icons::RECOGNISE,
                        "Copy the text \u{b7} Ctrl+T",
                    )
                    .enabled(!reading),
                    Item::icon(Choice::Pin, glyph::PIN, "Pin to the screen \u{b7} Ctrl+P"),
                    Item::icon(Choice::Save, glyph::SAVE, "Save \u{b7} Ctrl+S"),
                ]),
                Group::new(vec![
                    Item::button(
                        Choice::Copy,
                        Some(glyph::COPY),
                        "Copy",
                        true,
                        "Copy \u{b7} Ctrl+C",
                    ),
                    Item::icon(Choice::Close, glyph::CLOSE, "Close \u{b7} Esc"),
                ]),
            ],
        },
    )
}

fn hit(rect: Rect, dpi: u32, items: &Strip<Choice>, at: Pt) -> Option<Choice> {
    let scale = dpi as f32 / 96.;
    rect.contains(at).then(|| {
        items.hit(
            (at.x - rect.x) as f32 / scale,
            (at.y - rect.y) as f32 / scale,
        )
    })?
}

/// What a key asks for. Enter does what it does on the overlay.
fn meant(event: Event, open_editor: bool) -> Option<Result<Action, Choice>> {
    let Event::Key(key) = event else {
        return None;
    };
    Some(match key {
        Key::Enter if open_editor => Ok(Action::Edit),
        Key::Enter | Key::Copy => Ok(Action::Copy),
        Key::CopyFile => Ok(Action::CopyFile),
        Key::Save => Ok(Action::Save),
        Key::Edit => Ok(Action::Edit),
        Key::Discard => Ok(Action::Discard),
        Key::Escape | Key::Close => Ok(Action::Keep),
        Key::Unavailable(HINT_PIN) => Ok(Action::Pin),
        Key::Unavailable("Recognise text") => Err(Choice::Text),
        _ => return None,
    })
}

/// Shows the page and waits for the choice.
pub(super) fn choose(
    overlay: &mut Overlay<'_>,
    draw: &mut Draw,
    host: &Host<'_>,
    (display, displays): (Display, &[Rect]),
    ready: Ready,
    input: Input<'_>,
) -> ResultBox<Action> {
    let request = host.request;
    // The desktop as it is now lies under the dimming, not as it was at the key. Where that
    // cannot be had the picture from the key stays.
    let now: Vec<_> = displays
        .iter()
        .filter_map(|&display| {
            let mut copy = RegionCopy::new(display).ok()?;
            let bytes: Vec<u8> = copy
                .take()
                .ok()?
                .iter()
                .flat_map(|pixel| (pixel | 0xff00_0000).to_le_bytes())
                .collect();
            let bytes: mdcap_capture::Raster = std::rc::Rc::new(bytes);
            Some((display, bytes))
        })
        .collect();
    if let Err(error) = overlay.present(now) {
        request.log(format!("Scrolling capture: {error}"));
    }
    overlay.selection(None)?;

    let (dpi, area) = (display.dpi, work_area(display.rect));
    let page = fitted(space(display), ready.small.width, ready.small.height);
    let picture = sprite(page, &ready.small);
    let line = px(display, 1.).max(1);
    let frame: Vec<Sprite> = [
        Rect::new(page.x - line, page.y - line, line, page.h + 2 * line),
        Rect::new(page.x - line, page.y - line, page.w + 2 * line, line),
        Rect::new(page.right(), page.y - line, line, page.h + 2 * line),
        Rect::new(page.x - line, page.bottom(), page.w + 2 * line, line),
    ]
    .into_iter()
    .filter_map(|edge| draw.scroll_edge(edge, dpi, false))
    .collect();
    let size = format!("{} \u{d7} {}", ready.picture.width, ready.picture.height);
    let tag = draw.scroll_tag(
        area,
        Pt::new(page.x - line, page.y - px(display, 7.)),
        dpi,
        &size,
    );
    let wide = px(display, BAR_W).min(area.w);
    let bar = Rect::new(
        page.x + (page.w - wide) / 2,
        page.bottom() + px(display, GAP),
        wide,
        px(display, ROW),
    )
    .clamp_into(area);

    // It stays there when a longer note is on the plate over it.
    let stored = match &ready.cut {
        Some(cut) => {
            if let Cut::NotStored(error) = cut {
                request.log(format!("Scrolling capture: {error}"));
            }
            cut.words()
        }
        None => STORED,
    };
    let mut note = stored.to_owned();
    let mut pointer = Pt::new(i32::MIN, i32::MIN);
    let mut pressed = None;
    let mut reading: Option<TextMode> = None;
    let nothing = Document::default();
    loop {
        let long = note.chars().count() > NOTE;
        let strip = items(
            bar,
            dpi,
            if long { stored } else { &note },
            reading.is_some(),
        );
        let hover = hit(bar, dpi, &strip, pointer);
        let row = draw.panel_row(area, bar, dpi, |p, pal, _| {
            strip.draw(p, pal, hover, pressed);
        });
        let over = bar.y - px(display, mdcap_draw::TIP_H) - 4;
        let tip = match hover.and_then(|key| strip.item(key)) {
            Some((item, at)) => {
                let x = bar.x + (at.x * dpi as f32 / 96.).round() as i32;
                draw.tip(area, x, over, &item.tip, dpi)
            }
            None if long => draw.tip(area, bar.x, over, &note, dpi),
            None => None,
        };
        let tiles: Vec<Tile<'_>> = std::iter::once(&picture)
            .chain(&frame)
            .chain(&tag)
            .chain(&row)
            .chain(&tip)
            .map(|sprite| Tile {
                rect: sprite.rect,
                bgra: &sprite.bgra,
            })
            .collect();
        overlay.controls(&tiles, 255)?;
        let words = panel(PAGE, strip.items().map(|(item, _)| item));
        overlay.spoken(&Spoken {
            title: "mdcap scrolled page",
            stage: "ready",
            detail: size.clone(),
            said: Some(note.clone()),
            panels: vec![(bar, words)],
        });

        // Wait for something that changes the picture or ends it.
        let chosen = loop {
            let event = input(None)?;
            if let Some(mode) = &mut reading
                && let Some(finished) = mode.poll(&nothing)
            {
                note = match finished {
                    Finished::Ended(why) => why,
                    Finished::Shown(_) => match mode.copy_item() {
                        Ok(text) => {
                            let _ = request.sender.send(Request::Text(text));
                            "Copying the text\u{2026}".into()
                        }
                        Err(why) => why.into(),
                    },
                };
                reading = None;
                break None;
            }
            if let Ok((said, _)) = host.deliveries.try_recv() {
                note = said;
                break None;
            }
            if let Some(action) = meant(event, host.open_editor) {
                break Some(action);
            }
            match event {
                Event::Close => return Ok(Action::Keep),
                Event::Move(at, ..) => {
                    let before = hit(bar, dpi, &strip, pointer);
                    pointer = at;
                    if hit(bar, dpi, &strip, at) != before {
                        break None;
                    }
                }
                Event::Down(at, _) => {
                    pointer = at;
                    pressed = hit(bar, dpi, &strip, at);
                    break None;
                }
                Event::Up(at, _) => {
                    pointer = at;
                    let key = pressed
                        .take()
                        .filter(|&key| hit(bar, dpi, &strip, at) == Some(key));
                    break key.map(|key| match key {
                        Choice::Edit => Ok(Action::Edit),
                        Choice::Pin => Ok(Action::Pin),
                        Choice::Save => Ok(Action::Save),
                        Choice::Copy => Ok(Action::Copy),
                        Choice::Close => Ok(Action::Keep),
                        Choice::Text => Err(key),
                    });
                }
                _ => {}
            }
        };
        match chosen {
            Some(Ok(action)) => return Ok(action),
            Some(Err(_)) if reading.is_none() => {
                let wake = Wake::current();
                note = "Reading the text\u{2026}".into();
                reading = Some(TextMode::start(
                    Arc::clone(&ready.picture),
                    &nothing,
                    move || wake.post(),
                ));
            }
            _ => {}
        }
    }
}

/// The page's small picture as the overlay shows it.
fn sprite(rect: Rect, picture: &mdshared_text::image::Image) -> Sprite {
    // The two sizes are rounded apart and can differ by a pixel.
    let (w, h) = (rect.w as usize, rect.h as usize);
    let (width, height) = (picture.width as usize, picture.height as usize);
    let mut bgra = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let y = (y * height / h).min(height - 1);
        for x in 0..w {
            let at = (y * width + (x * width / w).min(width - 1)) * 4;
            let [r, g, b] = [0, 1, 2].map(|i| picture.rgba[at + i]);
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }
    Sprite { rect, bgra }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_note_leaves_the_buttons_their_words() {
        let bar = Rect::new(0, 0, BAR_W as i32, ROW as i32);
        let long = "Nothing was found here, so try it again.";
        assert_eq!(long.len(), NOTE);
        let (short, long) = (items(bar, 96, "", false), items(bar, 96, long, false));
        for key in [Choice::Edit, Choice::Copy, Choice::Close] {
            assert_eq!(short.item(key).unwrap().1.w, long.item(key).unwrap().1.w);
        }
        for cut in [
            Cut::NotStored(String::new()),
            Cut::Full,
            Cut::Lost,
            Cut::Unsure,
        ] {
            assert!(cut.words().len() <= NOTE, "{cut:?}");
        }
    }

    #[test]
    fn a_page_is_shown_between_the_plate_and_the_bar() {
        let display = Display {
            rect: Rect::new(-1920, 0, 1920, 1080),
            dpi: 144,
            id: 0,
        };
        let (w, h) = room(display);
        assert!(w < 1920 && h < 1080 - 144);
        assert!(space(display).x >= -1920 + 48);
    }

    #[test]
    fn enter_and_the_keys_of_the_overlay_choose_and_others_do_nothing() {
        let key = |key| meant(Event::Key(key), false);
        assert_eq!(key(Key::Enter), Some(Ok(Action::Copy)));
        assert_eq!(meant(Event::Key(Key::Enter), true), Some(Ok(Action::Edit)));
        assert_eq!(key(Key::Escape), Some(Ok(Action::Keep)));
        assert_eq!(key(Key::Discard), Some(Ok(Action::Discard)));
        assert_eq!(
            key(Key::Unavailable("Recognise text")),
            Some(Err(Choice::Text))
        );
        assert_eq!(key(Key::Unavailable(HINT_PIN)), Some(Ok(Action::Pin)));
        assert_eq!(key(Key::Full), None);
        assert_eq!(meant(Event::Wake, false), None);
    }

    #[test]
    fn the_small_page_is_opaque_and_keeps_its_colours() {
        let picture = mdshared_text::image::Image::new(2, 1, vec![1, 2, 3, 0, 4, 5, 6, 255]);
        let sprite = sprite(Rect::new(5, 5, 3, 2), &picture.unwrap());
        assert_eq!(sprite.bgra.len(), 24);
        assert_eq!(sprite.bgra[..4], [3, 2, 1, 255]);
        assert_eq!(sprite.bgra[20..], [6, 5, 4, 255]);
    }
}
