//! The windows round the region while its page is joined: the frame, the plate with the size,
//! the strip and the bar. They are small windows of their own, because the overlay is hidden,
//! and only the bar takes the pointer.

use mdcap_capture::{Display, Notice, Tile, work_area};
use mdcap_draw::{
    Draw, Sprite, bar,
    look::AMBER,
    scene::{Frame, Screen, frame_strips},
    scroll::{Scroll, Scrolling, Small, size},
    spoken::{SCROLLING, sentences},
};
use mdcap_model::{
    geom::{Pt, Rect},
    join::Part,
    scroll::{Phase, strip_place},
};

use super::watch::Seen;

/// How thick the frame is on the live desktop.
const FRAME: f32 = 2.;
/// The room the plate with the size takes over the region.
const TAG: f32 = 31.;

/// What the bar shows, apart from the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bar {
    pub words: &'static str,
    /// Nothing is wrong and nothing has happened.
    pub usual: bool,
    /// The place is lost.
    pub trouble: bool,
    /// The automatic mode is on.
    pub auto: bool,
    /// Nothing can be pressed: the page is being stored.
    pub busy: bool,
}

/// How far the page got, as it is shown. It is copied from what the watcher keeps, which
/// must not wait until the windows are drawn.
pub(super) struct Shown {
    pub phase: Phase,
    /// See [`Seen::moved`].
    pub moved: u64,
    rows: usize,
    place: i64,
    /// What the strip shows, when that is something new.
    part: Option<Part>,
}

/// Where everything is on the display.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Places {
    screen: Screen,
    region: Rect,
    /// The strip, or none where neither side has room.
    strip: Option<Rect>,
}

impl Places {
    fn new(screen: Screen, region: Rect) -> Self {
        Self {
            screen,
            region,
            strip: strip_place(screen.work, region, screen.dpi),
        }
    }

    /// The bar in the dock's place: under region and strip, or over them and the plate.
    fn bar(&self, draw: &mut Draw, bar: Bar) -> bar::Bar<Scroll> {
        let Self { screen, region, .. } = *self;
        let work = screen.work();
        let laid = Scrolling {
            words: bar.words,
            usual: bar.usual,
            trouble: bar.trouble,
            auto: bar.auto,
            busy: bar.busy,
        }
        .layout(work.w - 16., |face, size, words| {
            draw.measure(screen.dpi, face, size, words)
        });
        let both = self.strip.map_or(region, |strip| region.union(strip));
        let mut on = screen.logical(both.intersect(screen.rect).unwrap_or(both));
        on.y -= TAG;
        on.h += TAG;
        laid.on(on, work, FRAME)
    }
}

pub(super) struct View<'a> {
    draw: &'a mut Draw,
    places: Places,
    frame: [Option<Notice>; 4],
    tag: Option<Notice>,
    strip: Option<Notice>,
    /// The bar's shadow, in a window of its own that lets the mouse through.
    shade: Option<Notice>,
    bar: Option<Notice>,
    tip: Option<Notice>,
    /// What each of them shows now, so that only what changed is drawn again.
    trouble: Option<bool>,
    size: Option<usize>,
    page: Option<(u64, usize, i64, bool)>,
    shaded: Option<Rect>,
    said: Option<(Bar, Option<Scroll>, Option<Scroll>)>,
    /// The bar as it is on the screen: the pointer is matched against it.
    laid: Option<bar::Bar<Scroll>>,
    pointer: Pt,
    pressed: Option<Scroll>,
}

impl<'a> View<'a> {
    pub fn new(draw: &'a mut Draw, region: Rect, display: Display) -> Self {
        let screen = Screen {
            rect: display.rect,
            work: work_area(display.rect),
            dpi: display.dpi,
        };
        Self {
            draw,
            places: Places::new(screen, region),
            frame: Default::default(),
            tag: None,
            strip: None,
            shade: None,
            bar: None,
            tip: None,
            trouble: None,
            size: None,
            page: None,
            shaded: None,
            said: None,
            laid: None,
            pointer: Pt::new(i32::MIN, i32::MIN),
            pressed: None,
        }
    }

    /// The width of the small picture the strip shows.
    pub fn small_width(&self) -> usize {
        self.places.strip.map_or(1, |strip| {
            Draw::scroll_strip_inside(strip, self.places.screen.dpi) as usize
        })
    }

    /// Copies what is to be shown of how far the watcher got.
    pub fn take(&self, seen: &Seen) -> Shown {
        let phase = seen.watch.phase();
        let trouble = phase.trouble();
        let new = self.page != Some((seen.moved, seen.rows, seen.place, trouble));
        let part = self.places.strip.filter(|_| new).map(|strip| {
            let room = Draw::scroll_strip_rows(strip, self.places.screen.dpi) as usize;
            let region = seen.place..seen.place + i64::from(self.places.region.h);
            seen.mini.part(room, region, trouble)
        });
        Shown {
            phase,
            moved: seen.moved,
            rows: seen.rows,
            place: seen.place,
            part,
        }
    }

    /// Shows how far the page got, and says so on the bar.
    pub fn show(&mut self, seen: &Shown, bar: Bar) {
        let trouble = seen.phase.trouble();
        let Places {
            screen,
            region,
            strip,
        } = self.places;
        if self.trouble != Some(trouble) {
            let colour = if trouble {
                AMBER
            } else {
                self.draw.frame_colour()
            };
            let frame = Frame::new(region, FRAME, colour);
            for (window, strip) in self.frame.iter_mut().zip(frame_strips(&screen, &frame)) {
                present(window, self.draw.frame_strip(&screen, &frame, strip), false);
            }
            self.trouble = Some(trouble);
        }
        if seen.rows != 0 && self.size != Some(seen.rows) {
            let words = size(region.w.into(), seen.rows as i64);
            let tag = self.draw.scroll_tag(&screen, region, &words, None);
            let plate = self.draw.own(&screen, tag.bounds(), |p, _| tag.draw(p));
            present(&mut self.tag, plate, false);
            if let Some(tag) = &self.tag {
                tag.called(&format!("mdcap: the page so far is {words}"), |_| false);
            }
            self.size = Some(seen.rows);
        }
        if let (Some(strip), Some(part)) = (strip, &seen.part) {
            let page = Small {
                width: part.width,
                pixels: &part.pixels,
                place: part.place,
                from: 0,
                trouble,
            };
            let picture = self.draw.scroll_strip(&screen, strip, &page);
            present(&mut self.strip, picture, false);
            self.page = Some((seen.moved, seen.rows, seen.place, trouble));
        }
        self.say(bar);
    }

    /// Draws the bar, and the tip of the item under the pointer.
    pub fn say(&mut self, bar: Bar) {
        let laid = self.places.bar(self.draw, bar);
        let hover = self.over(&laid);
        let said = (bar, hover, self.pressed);
        if self.said == Some(said) {
            return;
        }
        let screen = self.places.screen;
        // Its edge is part of its window, its shadow is not.
        let area = laid.rect().inset(-1.);
        let window = screen.device(area);
        if self.shaded != Some(window) {
            let shade = self.draw.shade(&screen, laid.bounds(), |p, pal, hc| {
                laid.draw_ground(p, pal, hc);
            });
            present(&mut self.shade, shade, false);
            self.shaded = Some(window);
        }
        let state = bar::State {
            hover,
            pressed: said.2,
            open: None,
            high_contrast: self.draw.high_contrast(),
        };
        let picture = self.draw.own(&screen, area, |p, pal| {
            laid.draw(p, pal, &state);
        });
        present(&mut self.bar, picture, true);
        if let Some(window) = &self.bar {
            let controls = mdcap_draw::spoken::bar(SCROLLING, &laid);
            let state = sentences(bar.words);
            // What to do next is spoken when it changes, the controls are not.
            window.called(&format!("{controls}. {state}"), |before| {
                !before.ends_with(&state)
            });
        }
        let tip = hover.filter(|_| said.2.is_none());
        match tip.and_then(|key| laid.tip(key)) {
            Some(tip) => {
                if let Some(tip) = self.draw.tip(&screen, tip) {
                    show(&mut self.tip, &tip, false);
                }
            }
            None => self.tip = None,
        }
        self.said = Some(said);
        self.laid = Some(laid);
    }

    fn over(&self, bar: &bar::Bar<Scroll>) -> Option<Scroll> {
        let (x, y) = self.places.screen.point(self.pointer);
        bar.hit(x, y)
    }

    /// The control under the pointer on the bar that is on the screen.
    fn hit(&self) -> Option<Scroll> {
        self.laid.as_ref().and_then(|bar| self.over(bar))
    }

    /// The pointer moved over the bar.
    pub fn moved(&mut self, at: Pt) {
        self.pointer = at;
    }

    pub fn down(&mut self, at: Pt) {
        self.pointer = at;
        self.pressed = self.hit();
    }

    /// The item a press that ends here was on from its start.
    pub fn up(&mut self, at: Pt) -> Option<Scroll> {
        self.pointer = at;
        let hit = self.hit();
        self.pressed.take().filter(|&key| Some(key) == hit)
    }

    /// The pointer is somewhere else. The bar is told only of what happens over it.
    pub fn pointer_at(&mut self, at: Option<Pt>) {
        let on_bar = |at: Pt| {
            let (x, y) = self.places.screen.point(at);
            self.laid.as_ref().is_some_and(|bar| bar.contains(x, y))
        };
        if let Some(at) = at.filter(|&at| !on_bar(at)) {
            self.pointer = at;
        }
    }
}

fn present(window: &mut Option<Notice>, sprite: Option<Sprite>, takes_pointer: bool) {
    if let Some(sprite) = sprite.filter(|sprite| !sprite.rect.is_empty()) {
        show(window, &sprite, takes_pointer);
    }
}

/// Shows a picture in its window, which is made with the first one. A window that cannot be
/// shown is not worth the capture: the keys work without it.
fn show(window: &mut Option<Notice>, sprite: &Sprite, takes_pointer: bool) {
    let tile = Tile {
        rect: sprite.rect,
        bgra: &sprite.bgra,
        serial: sprite.serial,
    };
    let result = match window {
        Some(window) => window.opacity(&tile, 255),
        None => if takes_pointer {
            Notice::interactive(&tile)
        } else {
            Notice::new(&tile)
        }
        .map(|made| *window = Some(made)),
    };
    if let Err(error) = result {
        eprintln!("scrolling capture window: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USUAL: Bar = Bar {
        words: mdcap_draw::scroll::USUAL,
        usual: true,
        trouble: false,
        auto: false,
        busy: false,
    };

    fn places(region: Rect, dpi: u32) -> Places {
        let screen = Screen {
            rect: Rect::new(0, 0, 1920, 1080),
            work: Rect::new(0, 0, 1920, 1032),
            dpi,
        };
        Places::new(screen, region)
    }

    #[test]
    fn nothing_lies_over_a_region_with_room_beside_it() {
        let mut draw = Draw::new(true);
        for dpi in [96, 144] {
            for region in [
                Rect::new(300, 200, 400, 300),
                // At the right edge the strip goes to the left, at the bottom the bar goes up.
                Rect::new(1480, 200, 440, 300),
                Rect::new(300, 700, 400, 300),
            ] {
                let places = places(region, dpi);
                let bar = places.bar(&mut draw, USUAL);
                let bar = places.screen.device(bar.rect());
                let strip = places.strip.unwrap();
                assert_eq!(bar.intersect(region), None);
                assert_eq!(bar.intersect(strip), None);
                assert_eq!(places.screen.work.intersect(bar), Some(bar));
                let tag = draw.scroll_tag(&places.screen, region, "400 \u{d7} 1,180", None);
                let tag = places.screen.device(tag.rect());
                assert_eq!(tag.intersect(bar), None);
                assert_eq!(tag.intersect(region), None);
            }
        }
    }

    #[test]
    fn a_whole_display_keeps_its_bar_inside_and_has_no_strip() {
        let mut draw = Draw::new(true);
        let places = places(Rect::new(0, 0, 1920, 1080), 96);
        assert_eq!(places.strip, None);
        let bar = places.bar(&mut draw, USUAL);
        let bar = places.screen.device(bar.rect());
        assert_eq!(places.screen.work.intersect(bar), Some(bar));
    }

    #[test]
    fn the_buttons_stay_where_they_are_while_the_words_change() {
        let mut draw = Draw::new(true);
        let places = places(Rect::new(300, 200, 400, 300), 96);
        let mut at = |phase: Phase| {
            let bar = Bar {
                words: phase.words(),
                usual: false,
                trouble: phase.trouble(),
                ..USUAL
            };
            let bar = places.bar(&mut draw, bar);
            bar.item(Scroll::Done).unwrap()
        };
        assert_eq!(at(Phase::Back), at(Phase::Lost));
    }
}
