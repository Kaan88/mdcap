//! The windows round the region while its page is joined: four lines, the plate with the
//! size, the strip and the bar. They are small windows of their own, because the overlay is
//! hidden, and only the bar takes the pointer.

use mdcap_capture::{Display, Notice, Tile, work_area};
use mdcap_draw::{
    Draw, Sprite,
    scroll::Page,
    spoken::{SCROLLING, panel, sentences},
    toolbar::{Group, Item, Row, Strip},
};
use mdcap_model::{
    geom::{Pt, Rect},
    join::Part,
    scroll::{Layout, Phase},
};
use mdshared_ui::{gfx::Rect as BoxRect, glyph};

use super::watch::Seen;

/// What the bar offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BarKey {
    Auto,
    Done,
    Close,
}

/// The bar's size at 96 dots per inch: wide enough for the longest thing it says.
const BAR: (f32, f32) = (590., mdcap_draw::toolbar::ROW);

/// What the bar shows, apart from the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bar {
    pub words: &'static str,
    /// The automatic mode is on.
    pub auto: bool,
    /// Nothing can be pressed: the page is being stored.
    pub busy: bool,
}

/// Lays the bar out in its own logical px.
fn strip(rect: Rect, dpi: u32, bar: Bar) -> Strip<BarKey> {
    let scale = dpi as f32 / 96.;
    let on = !bar.busy;
    Strip::layout(
        BoxRect::new(0., 0., rect.w as f32 / scale, rect.h as f32 / scale),
        Row {
            left: vec![Group::new(vec![Item::caption(bar.words)])],
            right: vec![
                Group::new(vec![
                    Item::text(BarKey::Auto, "Auto", "Let mdcap turn the wheel \u{b7} A")
                        .on(bar.auto)
                        .enabled(on),
                ]),
                Group::new(vec![
                    Item::button(BarKey::Done, None, "Done", true, "Done \u{b7} Enter").enabled(on),
                    Item::icon(BarKey::Close, glyph::CLOSE, "Cancel \u{b7} Esc").enabled(on),
                ]),
            ],
        },
    )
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

pub(super) struct View<'a> {
    draw: &'a mut Draw,
    region: Rect,
    display: Display,
    layout: Layout,
    frame: [Option<Notice>; 4],
    tag: Option<Notice>,
    strip: Option<Notice>,
    bar: Option<Notice>,
    tip: Option<Notice>,
    /// What each of them shows now, so that only what changed is drawn again.
    trouble: Option<bool>,
    size: Option<usize>,
    page: Option<(u64, usize, i64, bool)>,
    said: Option<(Bar, Option<BarKey>, Option<BarKey>)>,
    pointer: Pt,
    pressed: Option<BarKey>,
}

impl<'a> View<'a> {
    pub fn new(draw: &'a mut Draw, region: Rect, display: Display) -> Self {
        let px = |v: f32| (v * display.dpi as f32 / 96.).round() as i32;
        let layout = Layout::new(
            display.rect,
            work_area(display.rect),
            region,
            display.dpi,
            (px(BAR.0), px(BAR.1)),
        );
        Self {
            draw,
            region,
            display,
            layout,
            frame: Default::default(),
            tag: None,
            strip: None,
            bar: None,
            tip: None,
            trouble: None,
            size: None,
            page: None,
            said: None,
            pointer: Pt::new(i32::MIN, i32::MIN),
            pressed: None,
        }
    }

    /// The width of the small picture the strip shows.
    pub fn small_width(&self) -> usize {
        self.layout.strip.map_or(1, |strip| {
            Draw::scroll_strip_inside(strip, self.display.dpi) as usize
        })
    }

    /// Copies what is to be shown of how far the watcher got.
    pub fn take(&self, seen: &Seen) -> Shown {
        let phase = seen.watch.phase();
        let trouble = phase.trouble();
        let new = self.page != Some((seen.moved, seen.rows, seen.place, trouble));
        let part = self.layout.strip.filter(|_| new).map(|strip| {
            let room = Draw::scroll_strip_rows(strip, self.display.dpi) as usize;
            let region = seen.place..seen.place + i64::from(self.region.h);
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
        let dpi = self.display.dpi;
        if self.trouble != Some(trouble) {
            for (window, edge) in self.frame.iter_mut().zip(self.layout.frame) {
                let line = self.draw.scroll_edge(edge, dpi, trouble);
                present(window, line, false);
            }
            self.trouble = Some(trouble);
        }
        if self.size != Some(seen.rows) {
            let words = format!("{} \u{d7} {}", self.region.w, seen.rows);
            let bounds = work_area(self.display.rect);
            let plate = self.draw.scroll_tag(bounds, self.layout.tag, dpi, &words);
            present(&mut self.tag, plate, false);
            if let Some(tag) = &self.tag {
                tag.called(&format!("mdcap: the page so far is {words}"), |_| false);
            }
            self.size = Some(seen.rows);
        }
        if let (Some(strip), Some(part)) = (self.layout.strip, &seen.part) {
            let picture = self.draw.scroll_strip(
                strip,
                dpi,
                &Page {
                    width: part.width,
                    pixels: &part.pixels,
                    place: part.place,
                    from: 0,
                    trouble,
                },
            );
            present(&mut self.strip, picture, false);
            self.page = Some((seen.moved, seen.rows, seen.place, trouble));
        }
        self.say(bar);
    }

    /// Draws the bar, and the tip of the item under the pointer.
    pub fn say(&mut self, bar: Bar) {
        let (rect, dpi) = (self.layout.bar, self.display.dpi);
        let items = strip(rect, dpi, bar);
        let hover = self.hit_in(&items);
        let said = (bar, hover, self.pressed);
        if self.said == Some(said) {
            return;
        }
        let bounds = work_area(self.display.rect);
        let picture = self.draw.panel_row(bounds, rect, dpi, |p, pal, _| {
            items.draw(p, pal, hover, said.2);
        });
        present(&mut self.bar, picture, true);
        if let Some(window) = &self.bar {
            let controls = panel(SCROLLING, items.items().map(|(item, _)| item));
            let state = sentences(bar.words);
            // What to do next is spoken when it changes, the controls are not.
            window.called(&format!("{controls}. {state}"), |before| {
                !before.ends_with(&state)
            });
        }
        let tip = hover
            .and_then(|key| items.item(key))
            .and_then(|(item, at)| {
                let scale = dpi as f32 / 96.;
                let high = (mdcap_draw::TIP_H * scale).round() as i32;
                let x = rect.x + (at.x * scale).round() as i32;
                let below = rect.bottom() + 4;
                let y = if below + high <= bounds.bottom() {
                    below
                } else {
                    rect.y - high - 4
                };
                self.draw.tip(bounds, x, y, &item.tip, dpi)
            });
        if tip.is_none() {
            self.tip = None;
        }
        present(&mut self.tip, tip, false);
        self.said = Some(said);
    }

    fn hit_in(&self, items: &Strip<BarKey>) -> Option<BarKey> {
        let (rect, at) = (self.layout.bar, self.pointer);
        let scale = self.display.dpi as f32 / 96.;
        rect.contains(at).then(|| {
            items.hit(
                (at.x - rect.x) as f32 / scale,
                (at.y - rect.y) as f32 / scale,
            )
        })?
    }

    /// The pointer moved over the bar.
    pub fn moved(&mut self, at: Pt) {
        self.pointer = at;
    }

    pub fn down(&mut self, at: Pt, bar: Bar) {
        self.pointer = at;
        self.pressed = self.hit_in(&strip(self.layout.bar, self.display.dpi, bar));
    }

    /// The item a press that ends here was on from its start.
    pub fn up(&mut self, at: Pt, bar: Bar) -> Option<BarKey> {
        self.pointer = at;
        let hit = self.hit_in(&strip(self.layout.bar, self.display.dpi, bar));
        self.pressed.take().filter(|&key| Some(key) == hit)
    }

    /// The pointer is somewhere else. The bar is told only of what happens over it.
    pub fn pointer_at(&mut self, at: Option<Pt>) {
        if let Some(at) = at.filter(|at| !self.layout.bar.contains(*at)) {
            self.pointer = at;
        }
    }
}

/// Shows a picture in its window, which is made with the first one. A window that cannot be
/// shown is not worth the capture: the keys work without it.
fn present(window: &mut Option<Notice>, sprite: Option<Sprite>, takes_pointer: bool) {
    let Some(sprite) = sprite else { return };
    let tile = Tile {
        rect: sprite.rect,
        bgra: &sprite.bgra,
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
