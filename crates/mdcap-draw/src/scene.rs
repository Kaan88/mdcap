//! What stands on one display of the overlay, each piece on a sprite of its own: the frame, its
//! handles, the crosshair, plates, the loupe, panels, tooltips and menus.
//!
//! A piece is given by what it shows and is painted in the display's own logical pixels. The
//! sprite of a piece that has not changed since the last call is given back as it was, with the
//! same [`Sprite::serial`], so that a pointer move costs the pieces it moves and no dock.

use std::fmt::{Debug, Write};
use std::hash::{DefaultHasher, Hasher};
use std::rc::Rc;

use mdcap_model::geom::{Pt, Rect};
use mdcap_model::overlay::Rounded;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Face, Painter, Path, Rect as BoxRect, Rgb, soft_bounds};
use mdshared_ui::menu::Menu;
use mdshared_ui::overlay::Bubble;
use mdshared_ui::theme::Palette;

use crate::bar::{self, Bar};
use crate::dock::{self, Dock, Tip};
use crate::marks::{self, Bit, LOUPE_N, Loupe, Plate, Tag};
use crate::pill::Pill;
use crate::running::{Resting, Run};
use crate::{Draw, Sprite, look};

const BLACK: Rgb = [0; 3];
const WHITE: Rgb = [255; 3];

/// A display: where it is and where its work area is, in desktop device pixels, and its dpi.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub rect: Rect,
    pub work: Rect,
    pub dpi: u32,
}

impl Screen {
    pub fn scale(&self) -> f32 {
        crate::scale(self.dpi)
    }

    /// A desktop rectangle in the display's logical pixels.
    pub fn logical(&self, r: Rect) -> BoxRect {
        let s = self.scale();
        BoxRect::new(
            (r.x - self.rect.x) as f32 / s,
            (r.y - self.rect.y) as f32 / s,
            r.w as f32 / s,
            r.h as f32 / s,
        )
    }

    pub fn point(&self, at: Pt) -> (f32, f32) {
        let s = self.scale();
        (
            (at.x - self.rect.x) as f32 / s,
            (at.y - self.rect.y) as f32 / s,
        )
    }

    /// The device pixels a logical rectangle touches.
    pub fn device(&self, r: BoxRect) -> Rect {
        let s = self.scale();
        let low = |v: f32| (v * s + 0.01).floor() as i32;
        let high = |v: f32| (v * s - 0.01).ceil() as i32;
        let (x, y) = (low(r.x), low(r.y));
        Rect::new(
            self.rect.x + x,
            self.rect.y + y,
            high(r.right()) - x,
            high(r.bottom()) - y,
        )
    }

    /// The whole display and its work area, in logical pixels.
    pub fn area(&self) -> BoxRect {
        self.logical(self.rect)
    }

    pub fn work(&self) -> BoxRect {
        self.logical(self.work)
    }
}

/// The frame round what is taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub rect: Rect,
    /// A window's own corners.
    pub rounded: Option<Rounded>,
    /// In logical pixels: 1 on the frozen overlay, 2 on a live desktop and round what the
    /// pointer is over.
    pub thick: f32,
    pub colour: Rgb,
    /// Something that rests: a paused recording.
    pub dashed: bool,
}

impl Frame {
    pub fn new(rect: Rect, thick: f32, colour: Rgb) -> Self {
        Self {
            rect,
            rounded: None,
            thick,
            colour,
            dashed: false,
        }
    }
}

/// Four strips round a rectangle `outer`, `deep` pixels deep, that never lie over each other.
fn strips(outer: Rect, deep: i32) -> [Rect; 4] {
    let deep = deep.min((outer.h + 1) / 2).min((outer.w + 1) / 2);
    let between = outer.h - 2 * deep;
    [
        Rect::new(outer.x, outer.y, outer.w, deep),
        Rect::new(outer.x, outer.bottom() - deep, outer.w, deep),
        Rect::new(outer.x, outer.y + deep, deep, between),
        Rect::new(outer.right() - deep, outer.y + deep, deep, between),
    ]
}

/// The strips of a frame that lies just outside `rect`, or inside it, and its painting. They
/// are what the recording's own edge windows are placed by, too.
pub fn frame_strips(screen: &Screen, frame: &Frame) -> [Rect; 4] {
    let px = |v: f32| (v * screen.scale() + 0.501).floor().max(1.) as i32;
    let out = px(frame.thick) + px(1.);
    let r = frame.rect;
    if covers(screen, r) {
        return strips(screen.rect, out);
    }
    let outer = Rect::new(r.x - out, r.y - out, r.w + 2 * out, r.h + 2 * out);
    let corner = frame.rounded.map_or(0, |round| round.radius);
    strips(outer, out + corner)
}

/// Whether a selection is the whole display, whose frame can only lie inside it.
pub fn covers(screen: &Screen, r: Rect) -> bool {
    r.intersect(screen.rect) == Some(screen.rect)
}

fn paint_frame(p: &mut Painter, screen: &Screen, frame: &Frame) {
    let mut r = screen.logical(frame.rect);
    if covers(screen, frame.rect) {
        // The line and its halo lie inside the display's edge.
        let area = screen.area();
        let line = look::whole(p, frame.thick);
        marks::border(
            p,
            area.inset(line + look::whole(p, 1.)),
            look::whole(p, 1.),
            BLACK,
            0.38,
        );
        marks::border(p, area.inset(line), line, frame.colour, 1.);
        return;
    }
    if let Some(round) = frame.rounded {
        r = screen.logical(round.frame);
        let radius = round.radius as f32 / screen.scale();
        let (line, halo) = (look::whole(p, frame.thick), look::whole(p, 1.));
        let path = |out: f32| round_path(r.inset(-out), radius + out);
        p.stroke_path(&path(line + halo / 2.), halo, BLACK, 0.38);
        p.stroke_path(&path(line / 2.), line, frame.colour, 1.);
    } else if frame.dashed {
        marks::frame_dashed(p, r, frame.thick, frame.colour);
    } else {
        marks::frame(p, r, frame.thick, frame.colour);
    }
}

fn round_path(r: BoxRect, k: f32) -> Path {
    let (l, t, rr, b) = (r.x, r.y, r.right(), r.bottom());
    // A quarter circle as one cubic.
    let c = k * 0.447_715;
    Path::new()
        .move_to(l + k, t)
        .line_to(rr - k, t)
        .curve_to((rr - c, t), (rr, t + c), rr, t + k)
        .line_to(rr, b - k)
        .curve_to((rr, b - c), (rr - c, b), rr - k, b)
        .line_to(l + k, b)
        .curve_to((l + c, b), (l, b - c), l, b - k)
        .line_to(l, t + k)
        .curve_to((l, t + c), (l + c, t), l + k, t)
        .close()
}

/// A model's words as a number, so that two pictures of the same thing are known without
/// comparing their pixels.
fn stamp(model: &dyn Debug) -> u64 {
    struct Hash(DefaultHasher);
    impl Write for Hash {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }
    let mut hash = Hash(DefaultHasher::new());
    let _ = write!(hash, "{model:?}");
    hash.0.finish()
}

/// How far a tooltip stands from its panel.
const TIP_GAP: f32 = 6.;
const TIP_WIDTH: f32 = 320.;
/// The side of the squares a freeform line is painted in: only those the line's end is in are
/// painted again as it grows.
const TILE: i32 = 256;
/// One of them: its column and row, and the parts of the line that go through it.
type Square = ((i32, i32), Vec<(Pt, Pt)>);

impl Draw {
    /// A piece over `area`, in `screen`'s logical pixels, as `model` describes it. `slot` names
    /// the piece among those on the display; `at` tells apart pieces of one name.
    pub fn piece(
        &mut self,
        screen: &Screen,
        (slot, at): (&'static str, i32),
        area: BoxRect,
        model: &dyn Debug,
        paint: impl Fn(&mut Painter<'_>, &Palette),
    ) -> Option<Rc<Sprite>> {
        self.piece_over(screen, (slot, at), screen.device(area), model, paint)
    }

    fn piece_over(
        &mut self,
        screen: &Screen,
        (slot, at): (&'static str, i32),
        rect: Rect,
        model: &dyn Debug,
        paint: impl Fn(&mut Painter<'_>, &Palette),
    ) -> Option<Rc<Sprite>> {
        let key = (slot, at, screen.rect.x, screen.rect.y);
        let stamp = stamp(&(screen, rect, self.high_contrast, model));
        if let Some((old, sprite)) = self.kept.get(&key)
            && *old == stamp
        {
            return Some(Rc::clone(sprite));
        }
        // Nothing of a session that has ended is worth its memory.
        if self.kept.len() > 512 {
            self.kept.clear();
        }
        let sprite = Rc::new(self.own_over(screen, rect, paint)?);
        self.kept.insert(key, (stamp, Rc::clone(&sprite)));
        Some(sprite)
    }

    /// A piece on a ground of its own (a panel with its shadow), which is much of the work and
    /// is the same while what lies on it changes, or while it only moves. `ground` may depend on
    /// nothing but the size of `area` and on `kind`; `content` stays on the ground's solid part.
    fn layered(
        &mut self,
        screen: &Screen,
        slot: &'static str,
        area: BoxRect,
        (kind, model): (u32, &dyn Debug),
        ground: impl Fn(&mut Painter<'_>, &Palette),
        content: impl Fn(&mut Painter<'_>, &Palette),
    ) -> Option<Rc<Sprite>> {
        let rect = screen.device(area);
        if rect.intersect(screen.rect) != Some(rect) {
            // It is cut at the display's edge.
            return self.piece(screen, (slot, 0), area, model, |p, pal| {
                ground(p, pal);
                content(p, pal);
            });
        }
        let key = (slot, 0, screen.rect.x, screen.rect.y);
        let new = stamp(&(screen, rect, self.high_contrast, model));
        if let Some((old, sprite)) = self.kept.get(&key)
            && *old == new
        {
            return Some(Rc::clone(sprite));
        }
        let s = screen.scale();
        // Where in its first pixel the area starts, in hundredths.
        let phase = |v: f32| ((v * s - (v * s + 0.01).floor()) * 100.).round() as i32;
        let base = (
            (area.w * s * 100.).round() as i32,
            (area.h * s * 100.).round() as i32,
            phase(area.x),
            phase(area.y),
        );
        let base = stamp(&(base, rect.w, rect.h, screen.dpi, self.high_contrast, kind));
        let old = self.grounds.get(slot).filter(|(old, _)| *old == base);
        let mut pixels = match old {
            Some((_, pixels)) => pixels.clone(),
            None => {
                let pixels = self.own_over(screen, rect, &ground)?.bgra;
                self.grounds.insert(slot, (base, pixels.clone()));
                pixels
            }
        };
        let alpha: Vec<u8> = pixels.iter().skip(3).step_by(4).copied().collect();
        let mut page = Bitmap {
            width: rect.w as u32,
            height: rect.h as u32,
            pixels: std::mem::take(&mut pixels),
        };
        let mut p = Painter::new(&mut page, &mut self.gfx, s);
        p.offset(
            -(rect.x - screen.rect.x) as f32 / s,
            -(rect.y - screen.rect.y) as f32 / s,
        );
        content(&mut p, &self.palette);
        for (pixel, a) in page.pixels.as_chunks_mut::<4>().0.iter_mut().zip(alpha) {
            pixel[3] = a;
        }
        let sprite = Rc::new(Sprite::new(rect, page.pixels));
        self.kept.insert(key, (new, Rc::clone(&sprite)));
        Some(sprite)
    }

    /// The colour of a screenshot's frame: the accent's light step, or the contrast theme's
    /// highlight.
    pub fn frame_colour(&self) -> Rgb {
        if self.high_contrast {
            self.palette.accent
        } else {
            look::FRAME
        }
    }

    pub fn high_contrast(&self) -> bool {
        self.high_contrast
    }

    pub fn frame(&mut self, screen: &Screen, at: i32, frame: &Frame) -> Vec<Rc<Sprite>> {
        frame_strips(screen, frame)
            .into_iter()
            .enumerate()
            .filter(|(_, strip)| !strip.is_empty())
            .filter_map(|(i, strip)| {
                let at = at * 4 + i as i32;
                self.piece_over(screen, ("frame", at), strip, frame, |p, _| {
                    paint_frame(p, screen, frame);
                })
            })
            .collect()
    }

    /// One strip of a frame for a window of the caller's own, wherever it was cut.
    pub fn frame_strip(&mut self, screen: &Screen, frame: &Frame, strip: Rect) -> Option<Sprite> {
        self.own_over(screen, strip, |p, _| paint_frame(p, screen, frame))
    }

    /// The handles of a selection; the four corners alone for a freeform one's box.
    pub fn handles(
        &mut self,
        screen: &Screen,
        rect: Rect,
        colour: Rgb,
        corners: bool,
    ) -> Vec<Rc<Sprite>> {
        let r = screen.logical(rect);
        let spots = marks::handles(r);
        let spots = spots
            .into_iter()
            .filter(|spot| !corners || spot.radius > 4.5);
        let spots: Vec<_> = spots.enumerate().collect();
        spots
            .into_iter()
            .filter_map(|(i, spot)| {
                let reach = spot.radius + 2.;
                let area = BoxRect::new(spot.x - reach, spot.y - reach, 2. * reach, 2. * reach);
                self.piece(
                    screen,
                    ("handle", i as i32),
                    area,
                    &(spot, colour),
                    |p, _| {
                        marks::draw_handle(p, spot, colour);
                    },
                )
            })
            .collect()
    }

    /// The handles of a selected annotation, at desktop points.
    pub fn object_handles(&mut self, screen: &Screen, points: &[Pt]) -> Vec<Rc<Sprite>> {
        let points = points.iter().enumerate();
        points
            .filter_map(|(i, &at)| {
                let (x, y) = screen.point(at);
                let area = BoxRect::new(x - 7., y - 7., 14., 14.);
                self.piece(screen, ("grip", i as i32), area, &at, |p, _| {
                    marks::object_handle(p, x, y, look::ACCENT_LIGHT);
                })
            })
            .collect()
    }

    /// The box round a selected annotation whose own shape does not show its corners.
    pub fn object_box(&mut self, screen: &Screen, rect: Rect) -> Vec<Rc<Sprite>> {
        let r = screen.logical(rect);
        self.dashes(screen, "object-box", rect, move |p| {
            marks::dashed_box(p, r, 1., 4., 4.);
        })
    }

    /// The box a freeform capture is saved as.
    pub fn freeform_box(&mut self, screen: &Screen, rect: Rect) -> Vec<Rc<Sprite>> {
        let r = screen.logical(rect);
        self.dashes(screen, "freeform-box", rect, move |p| {
            marks::dashed_box(p, r, 1., 4., 4.);
        })
    }

    fn dashes(
        &mut self,
        screen: &Screen,
        slot: &'static str,
        rect: Rect,
        paint: impl Fn(&mut Painter<'_>),
    ) -> Vec<Rc<Sprite>> {
        let outer = Rect::new(rect.x - 2, rect.y - 2, rect.w + 4, rect.h + 4);
        strips(outer, 4)
            .into_iter()
            .enumerate()
            .filter(|(_, strip)| !strip.is_empty())
            .filter_map(|(i, strip)| {
                self.piece_over(screen, (slot, i as i32), strip, &rect, |p, _| paint(p))
            })
            .collect()
    }

    /// The crosshair across the display through a desktop point.
    pub fn crosshair(&mut self, screen: &Screen, at: Pt) -> Vec<Rc<Sprite>> {
        let (x, y) = screen.point(at);
        let area = screen.area();
        let px = 1. / screen.scale();
        // The light line and the dark one beside it.
        let two = 2. * (screen.scale() + 0.501).floor().max(1.) * px;
        let mut sprites = Vec::new();
        for (i, bar) in marks::crosshair(area, x, y, two / 2.)
            .into_iter()
            .enumerate()
        {
            let across = bar.w >= bar.h;
            let bar = if across {
                BoxRect::new(bar.x, bar.y, bar.w, two)
            } else {
                BoxRect::new(bar.x, bar.y, two, bar.h)
            };
            if bar.w > 0. && bar.h > 0. {
                sprites.extend(self.piece(screen, ("cross", i as i32), bar, &at, |p, _| {
                    marks::draw_crosshair(p, area, x, y);
                }));
            }
        }
        sprites
    }

    /// A small cross at the pointer: where a line is drawn, or what a size hangs on.
    pub fn small_cross(&mut self, screen: &Screen, at: Pt) -> Option<Rc<Sprite>> {
        let (x, y) = screen.point(at);
        let area = BoxRect::new(x - 11., y - 11., 23., 23.);
        self.piece(screen, ("small-cross", 0), area, &at, |p, _| {
            marks::draw_small_cross(p, x, y);
        })
    }

    /// A line past the corners of a drag where one of its edges snapped to something.
    pub fn snapped(&mut self, screen: &Screen, line: Rect, colour: Rgb) -> Option<Rc<Sprite>> {
        let r = screen.logical(line);
        let across = i32::from(line.w > line.h);
        self.piece_over(screen, ("snap", across), line, &colour, |p, _| {
            p.fill_a(r, colour, 0.5);
        })
    }

    pub fn loupe(
        &mut self,
        screen: &Screen,
        at: Pt,
        pixels: &[u32; LOUPE_N * LOUPE_N],
    ) -> Option<Rc<Sprite>> {
        let (x, y) = screen.point(at);
        let mut loupe = Loupe::place(x, y, screen.area())?;
        // On whole device pixels, so that its ground is the same picture everywhere.
        let snap = |v: f32| (v * screen.scale()).round() / screen.scale() - v;
        let (dx, dy) = (snap(loupe.plate.x), snap(loupe.plate.y));
        for r in [&mut loupe.plate, &mut loupe.pixels] {
            (r.x, r.y) = (r.x + dx, r.y + dy);
        }
        // As much room on every side as the deepest shadow asks for: the exact bounds are whole
        // logical pixels, which lie elsewhere in the device's at each place.
        let area = loupe.plate.inset(-marks::LOUPE_ROOM);
        let pixel = |i: usize, j: usize| mdshared_ui::gfx::rgb(pixels[j * LOUPE_N + i]);
        self.layered(
            screen,
            "loupe",
            area,
            (0, &(at, pixels)),
            |p, _| loupe.draw_ground(p),
            |p, _| loupe.draw_pixels(p, pixel, (at.x, at.y)),
        )
    }

    /// Lays a plate out with this renderer's fonts; [`Tag::over`] and the others place it.
    pub fn plate(&mut self, screen: &Screen, plate: Plate, bits: Vec<Bit>) -> Tag {
        Tag::new(plate, bits, |face, size, s| {
            self.measure(screen.dpi, face, size, s)
        })
    }

    pub fn tag(&mut self, screen: &Screen, slot: &'static str, tag: &Tag) -> Option<Rc<Sprite>> {
        self.piece(screen, (slot, 0), tag.bounds(), tag, |p, _| tag.draw(p))
    }

    pub fn bar<K: Copy + PartialEq + Debug>(
        &mut self,
        screen: &Screen,
        slot: &'static str,
        bar: &Bar<K>,
        state: &bar::State<K>,
    ) -> Option<Rc<Sprite>> {
        let state = bar::State {
            high_contrast: self.high_contrast,
            ..*state
        };
        self.layered(
            screen,
            slot,
            bar.bounds(),
            (0, &(bar, state)),
            |p, pal| bar.draw_ground(p, pal, state.high_contrast),
            |p, pal| bar.draw_parts(p, pal, &state),
        )
    }

    pub fn dock<K: Copy + PartialEq + Debug>(
        &mut self,
        screen: &Screen,
        dock: &Dock<K>,
        state: &dock::State<K>,
    ) -> Option<Rc<Sprite>> {
        let state = dock::State {
            high_contrast: self.high_contrast,
            ..*state
        };
        // A flyout has a ground of its own, and a growing one another size each time.
        if dock.flyout().is_some() || state.grown < 1. {
            return self.piece(
                screen,
                ("dock", 0),
                dock.bounds(),
                &(dock, state),
                |p, pal| {
                    dock.draw(p, pal, &state);
                },
            );
        }
        self.layered(
            screen,
            "dock",
            dock.bounds(),
            (0, &(dock, state)),
            |p, pal| dock.draw_ground(p, pal, state.high_contrast),
            |p, pal| dock.draw_on_ground(p, pal, &state),
        )
    }

    /// A panel's tooltip, or a reason in its place.
    pub fn tip(&mut self, screen: &Screen, tip: Tip<'_>) -> Option<Rc<Sprite>> {
        let area = screen.area();
        let bubble = self.with_painter(screen.dpi, |p| {
            let Tip { text, anchor, side } = tip;
            Bubble::tip_beside(p, text, anchor, area, TIP_WIDTH, side, TIP_GAP)
        });
        self.piece(
            screen,
            ("tip", 0),
            bubble.bounds(),
            &(tip, area),
            |p, pal| {
                bubble.draw(p, pal);
            },
        )
    }

    /// Places a menu on the display, keeping it inside the work area.
    pub fn place_menu<T: Clone>(&mut self, screen: &Screen, menu: &mut Menu<T>) {
        menu.set_high_contrast(self.high_contrast);
        self.with_painter(screen.dpi, |p| menu.place_in(p, screen.work()));
    }

    /// An open menu. `state` is what it shows now: its rows, its place and the row under the
    /// pointer.
    pub fn menu<T: Clone>(
        &mut self,
        screen: &Screen,
        menu: &Menu<T>,
        state: &dyn Debug,
    ) -> Option<Rc<Sprite>> {
        let shown = (menu.rect().x, menu.rect().y, menu.scroll(), state);
        let shown = format!("{shown:?}");
        self.piece(
            screen,
            ("menu", 0),
            menu.drawn_bounds(),
            &shown,
            |p, pal| {
                menu.clone().draw_in(p, pal, screen.work());
            },
        )
    }

    /// A freeform line at desktop points: closed, or drawn so far with a dashed line back to its
    /// start.
    pub fn stroke(
        &mut self,
        screen: &Screen,
        points: &[Pt],
        closed: bool,
        colour: Rgb,
    ) -> Vec<Rc<Sprite>> {
        let Some((&first, &last)) = points.first().zip(points.last()) else {
            return Vec::new();
        };
        let reach = (4. * screen.scale()).ceil() as i32;
        // The squares each part of the line goes through, with the parts in them.
        let mut tiles: Vec<Square> = Vec::new();
        let ends = (!closed).then_some((last, first, true));
        let back = closed.then_some((last, first, false));
        let parts = points.windows(2).map(|w| (w[0], w[1], false));
        let mut dashed = Vec::new();
        for (a, b, dash) in parts.chain(back).chain(ends) {
            for tile in crossed(screen.rect, a, b, reach) {
                if dash {
                    dashed.push(tile);
                }
                let at = tiles.iter().position(|(t, _)| *t == tile);
                let at = at.unwrap_or_else(|| {
                    tiles.push((tile, Vec::new()));
                    tiles.len() - 1
                });
                if !dash {
                    tiles[at].1.push((a, b));
                }
            }
        }
        let place = |at: Pt| screen.point(at);
        let mut sprites = Vec::new();
        for ((tx, ty), parts) in &tiles {
            let rect = Rect::new(
                screen.rect.x + tx * TILE,
                screen.rect.y + ty * TILE,
                TILE,
                TILE,
            );
            let dash = dashed.contains(&(*tx, *ty)).then_some((last, first));
            let start = (!closed).then_some(first);
            let model = (parts, dash, start, colour);
            let at = ty * 1024 + tx;
            sprites.extend(
                self.piece_over(screen, ("stroke", at), rect, &model, |p, _| {
                    for (width, c, alpha) in [(4., BLACK, 0.35), (2., colour, 1.)] {
                        let mut path = Path::new();
                        let mut end = None;
                        for &(a, b) in parts {
                            let ((ax, ay), (bx, by)) = (place(a), place(b));
                            if end != Some(a) {
                                path = path.move_to(ax, ay);
                            }
                            path = path.line_to(bx, by);
                            end = Some(b);
                        }
                        p.stroke_path(&path, width, c, alpha);
                    }
                    if let Some((a, b)) = dash {
                        let ((ax, ay), (bx, by)) = (place(a), place(b));
                        let path = Path::new().move_to(ax, ay).line_to(bx, by);
                        p.stroke_path_dashed(&path, 1.5, 5., 4., WHITE, 0.85);
                    }
                    if let Some(first) = start {
                        let (x, y) = place(first);
                        look::dot(p, x, y, 4., WHITE);
                        look::dot(p, x, y, 2.5, colour);
                    }
                }),
            );
        }
        sprites
    }

    /// Any panel content of the caller's: a card, a flyout.
    pub fn panel(
        &mut self,
        screen: &Screen,
        slot: &'static str,
        rect: BoxRect,
        model: &dyn Debug,
        paint: impl Fn(&mut Painter<'_>, &Palette),
    ) -> Option<Rc<Sprite>> {
        let hc = self.high_contrast;
        let bounds = look::panel_bounds(rect, look::Ground::Desktop);
        self.piece(screen, (slot, 0), bounds, model, |p, pal| {
            look::panel(p, pal, rect, look::R_CARD, look::Ground::Desktop, hc);
            paint(p, pal);
        })
    }

    /// The countdown before a recording: the digit on a disc in the middle of `region`, and a
    /// ring that is as full as `left` says; under it how to stop it.
    pub fn countdown(
        &mut self,
        screen: &Screen,
        region: Rect,
        digit: u32,
        left: f32,
    ) -> Vec<Rc<Sprite>> {
        let r = screen.logical(region);
        let (x, y) = (r.cx().round(), r.cy().round());
        let disc = BoxRect::new(x - 44., y - 44., 88., 88.);
        let mut sprites = Vec::new();
        let model = (digit, left.to_bits());
        let shades = &marks::DISC_SHADE;
        sprites.extend(self.piece(
            screen,
            ("countdown", 0),
            soft_bounds(disc.inset(-1.), shades),
            &model,
            |p, _| {
                p.soft_shadow(disc, 44., shades, 1.);
                marks::plate_ground(p, disc, 44.);
                p.ring(x, y, 38., 3., WHITE, 0.16);
                p.arc(x, y, 38., 3., 0., left, look::RED, 1.);
                p.text_center(Face::Semibold, 40., disc, &digit.to_string(), WHITE);
            },
        ));
        let hint = self.plate(screen, Plate::Tag, vec![Bit::Soft("Esc cancels".into())]);
        let hint = hint.at(x - self.plate_width(screen) / 2., disc.bottom() + 12.);
        sprites.extend(self.tag(screen, "countdown-hint", &hint));
        sprites
    }

    /// The pill of a delayed capture.
    pub fn delay_pill(&mut self, screen: &Screen, seconds: u32, left: f32) -> Option<Sprite> {
        let pill = Pill::place(seconds, left, screen.work(), |face, size, s| {
            self.measure(screen.dpi, face, size, s)
        });
        let mark = self.frame_colour();
        self.own(screen, pill.bounds(), |p, _| pill.draw(p, mark))
    }

    /// A recording's bar over `rect`, without its shadow, which has a window of its own
    /// ([`Draw::shade`]). It shows another time each second, so no picture of it is kept.
    pub fn running(
        &mut self,
        screen: &Screen,
        bar: &Bar<Run>,
        state: &bar::State<Run>,
        rect: Rect,
    ) -> Option<Sprite> {
        self.recycle();
        let state = bar::State {
            high_contrast: self.high_contrast,
            ..*state
        };
        self.own_over(screen, rect, |p, pal| bar.draw(p, pal, &state))
    }

    /// A recording's bar while it rests.
    pub fn resting(&mut self, screen: &Screen, pill: &Resting, rect: Rect) -> Option<Sprite> {
        self.recycle();
        let hc = self.high_contrast;
        self.own_over(screen, rect, |p, pal| pill.draw(p, pal, hc))
    }

    /// A panel with its shadow, for the window under the one that takes the clicks.
    pub fn shade(
        &mut self,
        screen: &Screen,
        bounds: BoxRect,
        ground: impl Fn(&mut Painter<'_>, &Palette, bool),
    ) -> Option<Sprite> {
        let hc = self.high_contrast;
        self.own(screen, bounds, |p, pal| ground(p, pal, hc))
    }

    /// A sprite of the caller's own, over a logical area of `screen`.
    pub fn own(
        &mut self,
        screen: &Screen,
        area: BoxRect,
        paint: impl Fn(&mut Painter<'_>, &Palette),
    ) -> Option<Sprite> {
        self.own_over(screen, screen.device(area), paint)
    }

    fn own_over(
        &mut self,
        screen: &Screen,
        rect: Rect,
        paint: impl Fn(&mut Painter<'_>, &Palette),
    ) -> Option<Sprite> {
        self.sprite(screen.rect, rect, screen.dpi, |p, pal, r| {
            let s = screen.scale();
            let origin = p.offset(
                r.x - (rect.x - screen.rect.x) as f32 / s,
                r.y - (rect.y - screen.rect.y) as f32 / s,
            );
            paint(p, pal);
            p.restore_offset(origin);
        })
    }

    fn plate_width(&mut self, screen: &Screen) -> f32 {
        let hint = vec![Bit::Soft("Esc cancels".into())];
        self.plate(screen, Plate::Tag, hint).rect().w
    }
}

/// The squares of `TILE` that a line of some width between two points goes through.
fn crossed(screen: Rect, a: Pt, b: Pt, reach: i32) -> Vec<(i32, i32)> {
    let tile = |v: i32| v.div_euclid(TILE);
    let (ax, ay) = (a.x - screen.x, a.y - screen.y);
    let (bx, by) = (b.x - screen.x, b.y - screen.y);
    let span = |low: i32, high: i32, end: i32| {
        tile(low - reach).max(0)..=tile(high + reach).min(tile(end - 1))
    };
    let mut found = Vec::new();
    for ty in span(ay.min(by), ay.max(by), screen.h) {
        for tx in span(ax.min(bx), ax.max(bx), screen.w) {
            // How far the square's middle is from the line, against half its diagonal.
            let (cx, cy) = ((tx * TILE + TILE / 2) as f32, (ty * TILE + TILE / 2) as f32);
            let (dx, dy) = ((bx - ax) as f32, (by - ay) as f32);
            let length = dx * dx + dy * dy;
            let t = if length > 0. {
                (((cx - ax as f32) * dx + (cy - ay as f32) * dy) / length).clamp(0., 1.)
            } else {
                0.
            };
            let far = (cx - ax as f32 - dx * t).hypot(cy - ay as f32 - dy * t);
            if far <= TILE as f32 * 0.7072 + reach as f32 {
                found.push((tx, ty));
            }
        }
    }
    found
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
