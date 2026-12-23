//! The finished page, shown whole over the dimmed desktop, and what can be done with it. It
//! is already in the library, so closing this loses nothing. It is not marked up here: a page
//! several screens high does not fit one, and the main window's editor has it at full size.

use std::sync::Arc;

use mdcap_capture::{
    Display, Event, HINT_PIN, Key, Overlay, RegionCopy, Spoken, Tile, Wake, work_area,
};
use mdcap_draw::{
    Draw, Sprite, bar, dock, icons,
    scene::{Frame, Screen},
    scroll::{Page, page_bar, size},
    spoken::{self, PAGE},
};
use mdcap_library::annotations::Document;
use mdcap_model::{
    geom::{Pt, Rect},
    scroll::fitted,
};
use mdshared_ui::{
    glyph,
    menu::{self, Menu},
    overlay::Side,
};

use super::{super::chrome::menu_on, Action, Host, Input, Ready, Request, ResultBox, finish::Cut};
use crate::recognise::{Finished, TextMode};

/// Room round the page at 96 dots per inch: at the sides, over it for the plate, and under it
/// for the bar.
const SIDE: f32 = 32.;
const OVER: f32 = 44.;
const UNDER: f32 = dock::HANG + bar::HEIGHT + 22.;
const STORED: &str = "In the library";

fn screen(display: Display) -> Screen {
    Screen {
        rect: display.rect,
        work: work_area(display.rect),
        dpi: display.dpi,
    }
}

/// Where the page may be shown on a display.
fn space(screen: &Screen) -> Rect {
    let px = |v: f32| (v * screen.scale()).round() as i32;
    let (area, side) = (screen.work, px(SIDE));
    Rect::new(
        area.x + side,
        area.y + px(OVER),
        (area.w - 2 * side).max(1),
        (area.h - px(OVER) - px(UNDER)).max(1),
    )
}

/// The largest size a page is shown in on a display.
pub(super) fn room(display: Display) -> (u32, u32) {
    let space = space(&screen(display));
    (space.w as u32, space.h as u32)
}

/// What is asked for here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Page(Action),
    /// Read the page's text and copy it.
    Text,
}

/// What a key asks for. Enter does what it does on the overlay.
fn meant(event: Event, open_editor: bool) -> Option<Asked> {
    let Event::Key(key) = event else {
        return None;
    };
    Some(match key {
        Key::Enter if open_editor => Asked::Page(Action::Edit),
        Key::Enter | Key::Copy => Asked::Page(Action::Copy),
        Key::CopyFile => Asked::Page(Action::CopyFile),
        Key::Save => Asked::Page(Action::Save),
        Key::Edit => Asked::Page(Action::Edit),
        Key::Discard => Asked::Page(Action::Discard),
        Key::Escape | Key::Close => Asked::Page(Action::Keep),
        Key::Unavailable(HINT_PIN) => Asked::Page(Action::Pin),
        Key::Unavailable("Recognise text") => Asked::Text,
        _ => return None,
    })
}

/// What is done with a page less often than the bar's own buttons.
fn more() -> Vec<menu::Item<Action>> {
    vec![
        menu::Item::new(Action::CopyFile, "Copy as a file")
            .icon(icons::COPY_FILE)
            .hint("Ctrl+Shift+C"),
        menu::Item::new(Action::Pin, "Pin to the screen")
            .icon(glyph::PIN)
            .hint("Ctrl+P"),
        menu::Item::new(Action::Discard, "Discard")
            .icon(glyph::DELETE)
            .hint("Shift+Esc")
            .sep(),
    ]
}

/// What an event came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heard {
    Nothing,
    /// Something looks different now.
    Paint,
    Asked(Asked),
}

/// The bar under the page and its menu, with the pointer's part in them.
struct Controls {
    screen: Screen,
    bar: bar::Bar<Page>,
    menu: Option<Menu<Action>>,
    pointer: Pt,
    hover: Option<Page>,
    pressed: Option<Page>,
    /// Counts the changes of the menu's highlight.
    turn: u32,
}

impl Controls {
    /// The bar as it hangs on `page`.
    fn lay(draw: &mut Draw, screen: &Screen, page: Rect, reading: bool) -> bar::Bar<Page> {
        page_bar(reading, |face, size, words| {
            draw.measure(screen.dpi, face, size, words)
        })
        .on(screen.logical(page), screen.work(), 0.)
    }

    fn new(screen: Screen, bar: bar::Bar<Page>) -> Self {
        Self {
            screen,
            bar,
            menu: None,
            pointer: Pt::new(i32::MIN, i32::MIN),
            hover: None,
            pressed: None,
            turn: 0,
        }
    }

    fn event(&mut self, event: Event, draw: &mut Draw, open_editor: bool) -> Heard {
        if let Event::Move(at, ..) | Event::Down(at, _) | Event::Up(at, _) = event {
            self.pointer = at;
        }
        let (x, y) = self.screen.point(self.pointer);
        if self.menu.is_some()
            && let Some(heard) = self.menu_event(event, (x, y))
        {
            return heard;
        }
        if let Some(asked) = meant(event, open_editor) {
            return Heard::Asked(asked);
        }
        match event {
            Event::Move(..) => {
                let before = std::mem::replace(&mut self.hover, self.bar.over(x, y));
                if self.hover == before {
                    Heard::Nothing
                } else {
                    Heard::Paint
                }
            }
            Event::Down(..) => {
                self.hover = self.bar.over(x, y);
                self.pressed = self.bar.hit(x, y);
                Heard::Paint
            }
            Event::Up(..) => {
                let hit = self.bar.hit(x, y);
                match self.pressed.take().filter(|&key| Some(key) == hit) {
                    None => Heard::Paint,
                    Some(Page::More) => {
                        self.open(draw);
                        Heard::Paint
                    }
                    Some(Page::Text) => Heard::Asked(Asked::Text),
                    Some(Page::Edit) => Heard::Asked(Asked::Page(Action::Edit)),
                    Some(Page::Save) => Heard::Asked(Asked::Page(Action::Save)),
                    Some(Page::Copy) => Heard::Asked(Asked::Page(Action::Copy)),
                    Some(Page::Close) => Heard::Asked(Asked::Page(Action::Keep)),
                }
            }
            _ => Heard::Nothing,
        }
    }

    /// An event while the menu is open. None is for what lies under it.
    fn menu_event(&mut self, event: Event, (x, y): (f32, f32)) -> Option<Heard> {
        let menu = self.menu.as_mut()?;
        let on_menu = menu.contains(x, y);
        let chosen = |menu: Option<Action>| {
            menu.map_or(Heard::Nothing, |action| Heard::Asked(Asked::Page(action)))
        };
        match event {
            Event::Move(..) if menu.pointer(x, y) => self.turn += 1,
            Event::Move(..) => return Some(Heard::Nothing),
            Event::Down(..) if on_menu => {}
            Event::Down(..) => {
                // A press on another control goes on to it.
                self.menu = None;
                let hit = self.bar.hit(x, y).filter(|&key| key != Page::More);
                return hit.is_none().then_some(Heard::Paint);
            }
            Event::Up(..) if on_menu => {
                menu.pointer(x, y);
                return Some(chosen(menu.chosen()));
            }
            Event::Up(..) => {}
            Event::Key(Key::Nudge(_, dy, false)) if dy != 0 => {
                menu.step(dy > 0);
                self.turn += 1;
            }
            Event::Key(Key::Enter) => return Some(chosen(menu.chosen())),
            Event::Key(Key::Escape) | Event::Right => self.menu = None,
            Event::Wake | Event::Key(Key::Swallow) => return Some(Heard::Nothing),
            // A key that does something else does it, and the menu goes.
            _ => {
                self.menu = None;
                return None;
            }
        }
        Some(Heard::Paint)
    }

    fn open(&mut self, draw: &mut Draw) {
        let Some(item) = self.bar.item(Page::More) else {
            return;
        };
        let up = self.bar.opens_up();
        let mut menu = menu_on(more(), item, self.bar.rect(), self.screen.work(), up);
        draw.place_menu(&self.screen, &mut menu);
        self.menu = Some(menu);
    }

    /// What a screen reader finds here: the bar, and over it the menu.
    fn panels(&self) -> Vec<(Rect, String)> {
        let device = |r| self.screen.device(r);
        let bar = (device(self.bar.rect()), spoken::bar(PAGE, &self.bar));
        let menu = self.menu.as_ref();
        let menu = menu.map(|menu| (device(menu.rect()), spoken::menu(menu)));
        std::iter::once(bar).chain(menu).collect()
    }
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

    let screen = screen(display);
    let page = fitted(space(&screen), ready.small.width, ready.small.height);
    let picture = sprite(page, &ready.small);
    let frame = Frame::new(page, 1., draw.frame_colour());
    let frame = draw.frame(&screen, 0, &frame);
    let pixels = size(ready.picture.width.into(), ready.picture.height.into());
    // What is missing stays on the plate, whatever is said at the bar.
    let wrong = ready.cut.as_ref().map(Cut::words);
    if let Some(Cut::NotStored(error)) = &ready.cut {
        request.log(format!("Scrolling capture: {error}"));
    }
    let tag = draw.scroll_tag(&screen, page, &pixels, wrong);
    let tag = draw.tag(&screen, "size", &tag);

    let bar = Controls::lay(draw, &screen, page, false);
    let mut controls = Controls::new(screen, bar);
    // What is said at the bar until the pointer goes on to something else.
    let mut note: Option<String> = None;
    let mut reading: Option<TextMode> = None;
    let nothing = Document::default();
    loop {
        controls.bar = Controls::lay(draw, &screen, page, reading.is_some());
        let open = controls.menu.is_some();
        let state = bar::State {
            hover: controls.hover.filter(|_| !open),
            pressed: controls.pressed,
            open: open.then_some(Page::More),
            high_contrast: false,
        };
        let row = draw.bar(&screen, "bar", &controls.bar, &state);
        let over = match (&controls.menu, &note) {
            (Some(menu), _) => draw.menu(&screen, menu, &controls.turn),
            (None, Some(text)) => {
                let side = if controls.bar.opens_up() {
                    Side::Above
                } else {
                    Side::Below
                };
                let anchor = controls.bar.rect();
                draw.tip(&screen, dock::Tip { text, anchor, side })
            }
            (None, None) => state
                .hover
                .filter(|_| state.pressed.is_none())
                .and_then(|key| controls.bar.tip(key))
                .and_then(|tip| draw.tip(&screen, tip)),
        };
        let pieces = frame.iter().chain(&tag).chain(&row).chain(&over);
        let tiles: Vec<Tile<'_>> = std::iter::once(&picture)
            .chain(pieces.map(AsRef::as_ref))
            .map(|sprite: &Sprite| Tile {
                rect: sprite.rect,
                bgra: &sprite.bgra,
                serial: sprite.serial,
            })
            .collect();
        overlay.controls(&tiles, 255)?;
        overlay.spoken(&Spoken {
            title: "mdcap scrolled page",
            stage: "ready",
            detail: pixels.clone(),
            said: Some(note.as_deref().or(wrong).unwrap_or(STORED).to_owned()),
            panels: controls.panels(),
        });

        // Wait for something that changes the picture or ends it.
        let asked = loop {
            let event = input(None)?;
            if let Some(mode) = &mut reading
                && let Some(finished) = mode.poll(&nothing)
            {
                note = Some(match finished {
                    Finished::Ended(why) => why,
                    Finished::Shown(_) => match mode.copy_item() {
                        Ok(text) => {
                            let _ = request.sender.send(Request::Text(text));
                            "Copying the text\u{2026}".into()
                        }
                        Err(why) => why.into(),
                    },
                });
                reading = None;
                break None;
            }
            if let Ok((said, _)) = host.deliveries.try_recv() {
                note = Some(said);
                break None;
            }
            if matches!(event, Event::Close) {
                return Ok(Action::Keep);
            }
            let hover = controls.hover;
            match controls.event(event, draw, host.open_editor) {
                Heard::Nothing => {}
                Heard::Paint => {
                    // A finished note makes room for the tip of the next control.
                    if controls.hover != hover && reading.is_none() {
                        note = None;
                    }
                    break None;
                }
                Heard::Asked(asked) => break Some(asked),
            }
        };
        match asked {
            Some(Asked::Page(action)) => return Ok(action),
            Some(Asked::Text) if reading.is_none() => {
                let wake = Wake::current();
                note = Some("Reading the text\u{2026}".into());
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
    Sprite::new(rect, bgra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_capture::Modifiers;

    fn big(dpi: u32) -> Screen {
        Screen {
            rect: Rect::new(-1920, 0, 1920, 1080),
            work: Rect::new(-1920, 0, 1920, 1032),
            dpi,
        }
    }

    #[test]
    fn a_page_is_shown_between_the_plate_and_the_bar() {
        let mut draw = Draw::new(true);
        for dpi in [96, 144] {
            let screen = big(dpi);
            for (w, h) in [(400, 12_000), (1800, 1000), (300, 90)] {
                let page = fitted(space(&screen), w, h);
                assert!(page.x >= -1920 + 32);
                let bar = Controls::lay(&mut draw, &screen, page, false);
                let bar = screen.device(bar.rect());
                assert_eq!(bar.intersect(page), None);
                assert_eq!(screen.work.intersect(bar), Some(bar));
                let tag = draw.scroll_tag(&screen, page, "400 \u{d7} 12,000", None);
                assert_eq!(screen.device(tag.rect()).intersect(page), None);
            }
        }
    }

    #[test]
    fn enter_and_the_keys_of_the_overlay_choose_and_others_do_nothing() {
        let key = |key| meant(Event::Key(key), false);
        let page = |action| Some(Asked::Page(action));
        assert_eq!(key(Key::Enter), page(Action::Copy));
        assert_eq!(meant(Event::Key(Key::Enter), true), page(Action::Edit));
        assert_eq!(key(Key::Escape), page(Action::Keep));
        assert_eq!(key(Key::Discard), page(Action::Discard));
        assert_eq!(key(Key::Unavailable("Recognise text")), Some(Asked::Text));
        assert_eq!(key(Key::Unavailable(HINT_PIN)), page(Action::Pin));
        assert_eq!(key(Key::Full), None);
        assert_eq!(meant(Event::Wake, false), None);
    }

    #[test]
    fn the_bar_and_its_menu_answer_the_pointer_and_the_keys() {
        let mut draw = Draw::new(true);
        let screen = big(96);
        let page = fitted(space(&screen), 400, 1180);
        let bar = Controls::lay(&mut draw, &screen, page, false);
        let mut controls = Controls::new(screen, bar);
        let mods = Modifiers::default();
        let centre = |r: mdshared_ui::gfx::Rect| {
            let r = screen.device(r);
            Pt::new(r.x + r.w / 2, r.y + r.h / 2)
        };
        let mut click = |controls: &mut Controls, at: Pt| {
            controls.event(Event::Move(at, mods, false), &mut draw, false);
            controls.event(Event::Down(at, mods), &mut draw, false);
            controls.event(Event::Up(at, mods), &mut draw, false)
        };
        let item = |controls: &Controls, key| centre(controls.bar.item(key).unwrap());
        for (key, asked) in [
            (Page::Edit, Asked::Page(Action::Edit)),
            (Page::Text, Asked::Text),
            (Page::Save, Asked::Page(Action::Save)),
            (Page::Copy, Asked::Page(Action::Copy)),
            (Page::Close, Asked::Page(Action::Keep)),
        ] {
            let at = item(&controls, key);
            assert_eq!(click(&mut controls, at), Heard::Asked(asked));
        }
        let more = item(&controls, Page::More);
        assert_eq!(click(&mut controls, more), Heard::Paint);
        assert_eq!(controls.panels().len(), 2);
        let menu = controls.menu.as_ref().unwrap().rect();
        assert_eq!(
            screen
                .device(menu)
                .intersect(screen.device(controls.bar.rect())),
            None
        );
        // Esc closes the menu and not the page.
        let escape = Event::Key(Key::Escape);
        assert_eq!(controls.event(escape, &mut draw, false), Heard::Paint);
        assert!(controls.menu.is_none());
        controls.open(&mut draw);
        let down = Event::Key(Key::Nudge(0, 1, false));
        controls.event(down, &mut draw, false);
        controls.event(down, &mut draw, false);
        let enter = Event::Key(Key::Enter);
        assert_eq!(
            controls.event(enter, &mut draw, false),
            Heard::Asked(Asked::Page(Action::Pin))
        );
        // A key that chooses does so with the menu open too.
        controls.open(&mut draw);
        assert_eq!(
            controls.event(Event::Key(Key::Save), &mut draw, false),
            Heard::Asked(Asked::Page(Action::Save))
        );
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
