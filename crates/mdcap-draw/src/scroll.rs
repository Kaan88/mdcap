//! A scrolling capture on the live desktop (`docs/ui-design-overlay.md`, "Scrolling capture"):
//! its bar, the strip with the small picture of the page beside the region, the plate with the
//! size, and the bar under the finished page. The frame is [`crate::scene::Frame`], amber when
//! the place is lost.

use mdcap_model::geom::Rect;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::{
    gfx::{Face, Rect as BoxRect},
    glyph,
};

use crate::{
    Draw, Sprite,
    bar::{Bar, Fill, Ink, Part},
    icons,
    look::{self, AMBER, Cell, Ground, PLATE, R_CARD, whole},
    marks::{Bit, Plate, Tag, border},
    scale,
    scene::Screen,
};

/// The space round the small picture in the strip, in logical px.
const PAD: f32 = 4.;
const NOTE: f32 = 12.;
const TITLE: f32 = 13.;

// ---- The bar while the page is joined ----------------------------------------------------------

/// A control of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    /// mdcap turns the wheel itself.
    Auto,
    Done,
    Close,
}

/// What the bar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrolling<'a> {
    /// What happens, and after a dot what to do.
    pub words: &'a str,
    /// Nothing is wrong and nothing has happened: the bar says what it is instead.
    pub usual: bool,
    pub trouble: bool,
    /// The automatic mode is on.
    pub auto: bool,
    /// Nothing can be pressed: the page is being stored.
    pub busy: bool,
}

impl Scrolling<'_> {
    /// Lays the bar out no wider than `room`. As it narrows the title goes, then the cell of the
    /// automatic mode, which has its key, then the words are cut short.
    pub fn layout(
        &self,
        room: f32,
        mut measure: impl FnMut(Face, f32, &str) -> f32,
    ) -> Bar<Scroll> {
        let mut lay = |title, auto, most| Bar::new(self.parts(title, auto, most), &mut measure);
        for (title, auto) in [(true, true), (!self.usual, true), (!self.usual, false)] {
            let bar = lay(title, auto, f32::MAX);
            if bar.rect().w <= room {
                return bar;
            }
        }
        let least = lay(!self.usual, false, 0.);
        lay(!self.usual, false, (room - least.rect().w).max(0.).floor())
    }

    fn parts(&self, titled: bool, auto: bool, most: f32) -> Vec<Part<Scroll>> {
        let (title, note) = if self.usual {
            ("Scrolling capture", self.words)
        } else {
            self.words
                .split_once(" \u{b7} ")
                .unwrap_or((self.words, ""))
        };
        let mut parts = vec![
            Part::Space(10.),
            Part::Sign {
                icon: if self.trouble {
                    glyph::WARN
                } else {
                    icons::SCROLL
                },
                warn: self.trouble,
            },
            Part::Space(8.),
        ];
        // The usual words are the longest of the ordinary ones: the buttons stay where they are
        // while the others come and go.
        let words = |text: &str, face, size, ink, least| Part::Words {
            key: None,
            text: text.into(),
            least,
            most: f32::MAX,
            face,
            size,
            ink,
            tip: String::new(),
        };
        if titled {
            let least = if self.usual { "" } else { "Scrolling capture" };
            parts.push(words(title, Face::Semibold, TITLE, Ink::Text, least));
            parts.push(Part::Space(10.));
        }
        if !note.is_empty() || !self.busy {
            let mut note = words(note, Face::Ui, NOTE, Ink::Muted, USUAL);
            if let Part::Words { most: cut, .. } = &mut note {
                *cut = most;
            }
            parts.push(note);
            parts.push(Part::Space(12.));
        }
        if self.busy {
            return parts;
        }
        if auto {
            parts.extend([
                Part::Value {
                    key: Scroll::Auto,
                    icon: None,
                    label: "Auto".into(),
                    chevron: false,
                    state: if self.auto { Cell::On } else { Cell::Rest },
                    tip: "Let mdcap turn the wheel \u{b7} A".into(),
                },
                Part::Space(6.),
            ]);
        }
        parts.extend([
            Part::Button {
                key: Scroll::Done,
                icon: None,
                label: "Done".into(),
                fill: Fill::Primary,
                tip: "Done \u{b7} Enter".into(),
            },
            Part::Space(6.),
            Part::Cell {
                key: Scroll::Close,
                icon: glyph::CLOSE,
                state: Cell::Rest,
                tip: "Cancel \u{b7} Esc".into(),
            },
        ]);
        parts
    }
}

/// The words of a page that is scrolled and joined without trouble.
pub const USUAL: &str = "Scroll the page \u{b7} Enter when done";

// ---- The bar under the finished page -----------------------------------------------------------

/// A control of the finished page's bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Edit,
    Text,
    Save,
    Copy,
    More,
    Close,
}

/// The overlay's delivery alone: a page several screens high is marked up in the main window.
/// `reading` is that its text is being read already.
pub fn page_bar(reading: bool, measure: impl FnMut(Face, f32, &str) -> f32) -> Bar<Page> {
    let cell = |key, icon, tip: &str| Part::Cell {
        key,
        icon,
        state: Cell::Rest,
        tip: tip.into(),
    };
    let text = Part::Cell {
        key: Page::Text,
        icon: icons::TEXT_SCAN,
        state: if reading { Cell::Off } else { Cell::Rest },
        tip: "Copy text \u{b7} Ctrl+T".into(),
    };
    let parts = [
        Part::Value {
            key: Page::Edit,
            icon: Some(glyph::EDIT),
            label: "Edit".into(),
            chevron: false,
            state: Cell::Rest,
            tip: "Edit in the main window \u{b7} Ctrl+E".into(),
        },
        text,
        cell(Page::Save, glyph::SAVE, "Save \u{b7} Ctrl+S"),
        Part::Space(6.),
        Part::Button {
            key: Page::Copy,
            icon: Some(glyph::COPY),
            label: "Copy".into(),
            fill: Fill::Primary,
            tip: "Copy \u{b7} Ctrl+C".into(),
        },
        Part::Space(6.),
        cell(Page::More, glyph::MORE, "More"),
        cell(Page::Close, glyph::CLOSE, "Close \u{b7} Esc"),
    ];
    Bar::new(parts, measure)
}

// ---- The plate and the strip -------------------------------------------------------------------

/// "400 × 1,180": a page's height has more digits than are read at a glance.
pub fn size(width: i64, height: i64) -> String {
    let grouped = |n: i64| {
        let digits = n.to_string();
        let mut out = String::new();
        for (i, digit) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(digit);
        }
        out
    };
    format!("{} \u{d7} {}", grouped(width), grouped(height))
}

/// The small picture of the page and what is marked on it, in its own rows.
pub struct Small<'a> {
    pub width: usize,
    /// XRGB rows from the top.
    pub pixels: &'a [u32],
    /// Where the region is in it now, first row and height. The first may be negative.
    pub place: (i64, i64),
    /// The first row shown.
    pub from: i64,
    /// Marks the last row as the one to come back to.
    pub trouble: bool,
}

impl Draw {
    /// The width the small picture has in a strip this wide.
    pub fn scroll_strip_inside(strip: Rect, dpi: u32) -> i32 {
        (strip.w - 2 * (PAD * scale(dpi)).round() as i32).max(1)
    }

    /// The rows of the small picture a strip this high shows.
    pub fn scroll_strip_rows(strip: Rect, dpi: u32) -> i32 {
        (strip.h - 2 * (PAD * scale(dpi)).round() as i32).max(1)
    }

    /// The plate with a page's size over `on`, a rectangle on the desktop, and what is wrong
    /// with the page after it.
    pub fn scroll_tag(
        &mut self,
        screen: &Screen,
        on: Rect,
        size: &str,
        wrong: Option<&str>,
    ) -> Tag {
        // It shows another size with every turn of the wheel.
        self.recycle();
        let mut bits = vec![
            Bit::Icon(icons::SCROLL, [255; 3]),
            Bit::Text(size.to_owned()),
        ];
        if let Some(wrong) = wrong {
            bits.push(Bit::Icon(glyph::WARN, AMBER));
            bits.push(Bit::Text(wrong.to_owned()));
        }
        let tag = self.plate(screen, Plate::Tag, bits);
        tag.over(screen.logical(on), screen.work())
    }

    /// The strip with the page so far, the region's place in it, and the row to come back to
    /// when the place is lost. Its shadow reaches past `strip`.
    pub fn scroll_strip(
        &mut self,
        screen: &Screen,
        strip: Rect,
        page: &Small<'_>,
    ) -> Option<Sprite> {
        let dpi = screen.dpi;
        let pad = (PAD * scale(dpi)).round() as i32;
        let room = Self::scroll_strip_rows(strip, dpi) as i64;
        let rows = page.pixels.len().checked_div(page.width).unwrap_or(0) as i64;
        let from = page.from.clamp(0, rows);
        let shown = (rows - from).min(room);
        let mut picture = Bitmap::new(page.width as u32, shown.max(1) as u32);
        let start = from as usize * page.width;
        for (out, pixel) in picture
            .pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&page.pixels[start..start + shown as usize * page.width])
        {
            *out = (pixel | 0xff00_0000).to_le_bytes();
        }
        let hc = self.high_contrast();
        let outer = screen.device(look::panel_bounds(screen.logical(strip), Ground::Desktop));
        let seen = outer.intersect(screen.rect)?;
        // Where the strip is in the bitmap, in device pixels, and there in logical ones.
        let (dx, dy) = (strip.x - seen.x, strip.y - seen.y);
        self.sprite(screen.rect, outer, dpi, |p, pal, _| {
            let px = p.px();
            let r = BoxRect::new(
                dx as f32 * px,
                dy as f32 * px,
                strip.w as f32 * px,
                strip.h as f32 * px,
            );
            look::panel(p, pal, r, R_CARD, Ground::Desktop, hc);
            if shown > 0 {
                p.blit(&picture, 0, shown as i32, dx + pad, dy + pad);
            }
            // A line in the picture's rows, kept inside the strip.
            let line = |y: i64| r.y + (pad as f32 + (y - from).clamp(0, room) as f32) * px;
            let (left, wide) = (r.x + pad as f32 * px, page.width as f32 * px);
            let (first, last) = (line(page.place.0), line(page.place.0 + page.place.1));
            if last > first && !page.trouble {
                let place = BoxRect::new(left, first, wide, last - first);
                let t = whole(p, 1.5).min(place.h / 2.);
                p.fill_a(place, pal.accent, 0.12);
                border(p, place.inset(t), t, pal.accent, 1.);
            }
            if page.trouble {
                let end = line(rows);
                p.fill(BoxRect::new(r.x, end - px, r.w, whole(p, 2.)), AMBER);
                // Under the line where there is room, else over it, on the picture.
                if end + 18. <= r.bottom() {
                    let words = BoxRect::new(left, end + 4., wide, 14.);
                    p.text_center(Face::Ui, 11., words, "joined to here", pal.muted);
                } else {
                    let plate = BoxRect::new(left, end - 19., wide, 16.);
                    p.rbox(plate, 3., PLATE);
                    p.text_center(Face::Ui, 11., plate, "joined to here", [255; 3]);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_ui::gfx::Rgb;

    fn measure(_: Face, size: f32, words: &str) -> f32 {
        words.chars().count() as f32 * size * 0.55
    }

    fn pixel(sprite: &Sprite, x: i32, y: i32) -> [u8; 4] {
        let at = ((y - sprite.rect.y) * sprite.rect.w + x - sprite.rect.x) as usize * 4;
        sprite.bgra[at..at + 4].try_into().unwrap()
    }

    fn bgra(colour: Rgb) -> [u8; 4] {
        [colour[2], colour[1], colour[0], 255]
    }

    const RUNNING: Scrolling<'static> = Scrolling {
        words: USUAL,
        usual: true,
        trouble: false,
        auto: false,
        busy: false,
    };

    fn texts<K>(bar: &Bar<K>) -> Vec<String>
    where
        K: Copy + PartialEq,
    {
        bar.parts()
            .iter()
            .filter_map(|placed| match &placed.part {
                Part::Words { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_bar_says_what_it_is_or_what_is_wrong_and_what_to_do() {
        let bar = RUNNING.layout(2000., measure);
        assert_eq!(texts(&bar), ["Scrolling capture", USUAL]);
        let lost = Scrolling {
            words: "Lost the place \u{b7} Scroll back up a little",
            usual: false,
            trouble: true,
            ..RUNNING
        };
        let wrong = lost.layout(2000., measure);
        assert_eq!(texts(&wrong), ["Lost the place", "Scroll back up a little"]);
        // The buttons stay under the pointer.
        assert_eq!(bar.item(Scroll::Done), wrong.item(Scroll::Done));
        assert_eq!(
            wrong.parts()[1].part,
            Part::Sign {
                icon: glyph::WARN,
                warn: true
            }
        );
        // While it is stored nothing can be pressed.
        let busy = Scrolling {
            words: "Storing the page\u{2026}",
            usual: false,
            busy: true,
            ..RUNNING
        };
        let busy = busy.layout(2000., measure);
        assert_eq!(texts(&busy), ["Storing the page\u{2026}"]);
        for key in [Scroll::Auto, Scroll::Done, Scroll::Close] {
            assert_eq!(busy.item(key), None);
        }
    }

    #[test]
    fn a_narrow_bar_keeps_done_and_what_is_wrong() {
        let whole = RUNNING.layout(2000., measure).rect().w;
        let narrower = RUNNING.layout(whole - 1., measure);
        assert_eq!(texts(&narrower), [USUAL]);
        assert!(narrower.item(Scroll::Auto).is_some());
        for room in [180., 240., 300.] {
            let lost = Scrolling {
                words: "Lost the place \u{b7} Scroll back up a little",
                usual: false,
                trouble: true,
                ..RUNNING
            };
            let bar = lost.layout(room, measure);
            assert_eq!(texts(&bar)[0], "Lost the place");
            assert!(bar.item(Scroll::Done).is_some() && bar.item(Scroll::Close).is_some());
            if room >= 300. {
                assert!(bar.rect().w <= room, "{room}");
            }
        }
    }

    #[test]
    fn the_finished_pages_bar_is_the_delivery_alone() {
        let bar = page_bar(false, measure);
        for key in [
            Page::Edit,
            Page::Text,
            Page::Save,
            Page::Copy,
            Page::More,
            Page::Close,
        ] {
            let r = bar.item(key).unwrap();
            assert_eq!(bar.hit(r.cx(), r.cy()), Some(key));
        }
        let reading = page_bar(true, measure);
        let r = reading.item(Page::Text).unwrap();
        assert_eq!(reading.hit(r.cx(), r.cy()), None);
    }

    #[test]
    fn a_long_pages_size_is_grouped() {
        assert_eq!(size(400, 980), "400 \u{d7} 980");
        assert_eq!(size(1200, 11_800), "1,200 \u{d7} 11,800");
        assert_eq!(size(400, 1_234_567), "400 \u{d7} 1,234,567");
    }

    fn screen(w: i32, h: i32) -> Screen {
        let rect = Rect::new(0, 0, w, h);
        Screen {
            rect,
            work: rect,
            dpi: 96,
        }
    }

    #[test]
    fn the_plate_says_what_is_missing_and_stays_on_the_display() {
        let mut draw = Draw::new(true);
        let screen = screen(600, 400);
        let region = Rect::new(40, 100, 300, 200);
        let plain = draw.scroll_tag(&screen, region, "400 \u{d7} 1,180", None);
        let cut = draw.scroll_tag(
            &screen,
            region,
            "400 \u{d7} 1,180",
            Some("The end is missing"),
        );
        assert!(cut.rect().w > plain.rect().w);
        assert!(plain.rect().bottom() <= 100.);
        let top = draw.scroll_tag(
            &screen,
            Rect::new(40, 5, 300, 200),
            "400 \u{d7} 1,180",
            None,
        );
        assert!(top.rect().y >= 5.);
    }

    #[test]
    fn the_strip_shows_its_part_of_the_page_and_marks_the_place() {
        let mut draw = Draw::new(true);
        let screen = screen(600, 400);
        let accent = draw.palette().accent;
        let strip = Rect::new(100, 120, 100, 108);
        assert_eq!(Draw::scroll_strip_inside(strip, 96), 92);
        assert_eq!(Draw::scroll_strip_rows(strip, 96), 100);
        // Each row of the page has its own grey.
        let pixels: Vec<u32> = (0..250u32).flat_map(|y| [y * 0x01_0101; 92]).collect();
        let mut page = Small {
            width: 92,
            pixels: &pixels,
            place: (60, 40),
            from: 30,
            trouble: false,
        };
        let shown = draw.scroll_strip(&screen, strip, &page).unwrap();
        assert!(shown.rect.w > strip.w, "its shadow is round it");
        let at = |sprite: &Sprite, x: i32, y: i32| pixel(sprite, strip.x + x, strip.y + y);
        // Row 30 of the page is the first one inside.
        assert_eq!(at(&shown, 50, 4), [30, 30, 30, 255]);
        assert_eq!(at(&shown, 50, 4 + 99), [129, 129, 129, 255]);
        // The region's place: rows 60 to 100 of the page.
        for y in [30, 31, 68, 69] {
            assert_eq!(at(&shown, 50, 4 + y), bgra(accent), "{y}");
        }
        assert_eq!(at(&shown, 5, 4 + 50), bgra(accent));
        // Inside it the page shows, tinted.
        let inside = at(&shown, 50, 4 + 50);
        assert!(inside != [80, 80, 80, 255] && inside[2] < 90);

        // Lost: the end of the page is marked, and the place is not known.
        page.from = 190;
        page.trouble = true;
        let shown = draw.scroll_strip(&screen, strip, &page).unwrap();
        assert_eq!(at(&shown, 50, 4 + 60), bgra(AMBER));
        assert_eq!(at(&shown, 5, 4 + 30), [220, 220, 220, 255]);
        // An empty page draws an empty strip.
        page.pixels = &[];
        assert!(draw.scroll_strip(&screen, strip, &page).is_some());
    }
}
