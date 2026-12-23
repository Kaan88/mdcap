//! Pins: captures that float on the screen. Where one is, how far it is zoomed, how opaque it
//! is, whether the mouse passes through it, and the text that keeps this over a restart.
//!
//! All rectangles are device pixels of the virtual desktop. A pin keeps the place the user gave
//! it ([`Pin::rect`]) apart from the place it is shown at ([`Pin::shown`]): when a display goes
//! away the pin is shown on one that is left, and when it comes back so does the pin.
//!
//! Deliberately not here: windows, the picture itself, files, and any clock.

use crate::geom::{Pt, Rect};
use crate::ids::CaptureId;

/// The most pins at a time. Every one is a topmost window and a line in the tray menu.
pub const MAX_PINS: usize = 24;
/// The most picture pixels all pins hold together: 256 MiB at four bytes each. It is also the
/// largest selection the library decodes, so any one capture can be pinned. The windows of all
/// pins that are zoomed in hold at most as many again.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;
/// Zooming in stops where the window would have more pixels than this, unless the picture at
/// its own size already has: the window's bitmap is made anew on every step.
pub const MAX_SURFACE: u64 = 16 * 1024 * 1024;
/// Neither side of a pin is longer than this, at any zoom. GDI and DWM work with 16-bit sizes.
const MAX_SIDE: i64 = 16_384;
/// Zooming out stops before the longer side is shorter than this, so a pin can be hit again.
const MIN_SIDE: i64 = 32;
/// How much of a pin must be on some display before it is moved to where it can be reached.
const REACH: i32 = 32;

/// The zoom steps in percent. A wheel notch goes to the next, so 100 % is always passed.
const ZOOMS: [u16; 21] = [
    10, 15, 20, 25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 600, 800,
];
/// The least opacity in percent: below this a pin is easily lost.
pub const MIN_OPACITY: u8 = 25;
const OPACITY_STEP: i32 = 5;

/// One pin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    /// Its number among the pins, never used twice in one run or one saved state.
    pub serial: u32,
    /// The capture it was made from.
    pub id: CaptureId,
    /// The place the user gave it: the picture's rectangle at the present zoom.
    rect: Rect,
    /// The picture's own size.
    natural: (i32, i32),
    zoom: u16,
    opacity: u8,
    /// Whether the mouse passes through to what is under it.
    pub through: bool,
}

impl Pin {
    /// A new pin over the pixels it was captured from, at the same size and fully opaque.
    pub fn new(serial: u32, id: CaptureId, captured: Rect) -> Self {
        Self {
            serial,
            id,
            rect: captured,
            natural: (captured.w, captured.h),
            zoom: 100,
            opacity: 100,
            through: false,
        }
    }

    /// Makes a new pin fit where it can be seen and taken hold of. Only a picture with a side
    /// longer than all displays together needs it, as a scrolled page can be: it starts at the
    /// largest step that shows it whole on the display it was taken on, or at the smallest one.
    pub fn fit(&mut self, displays: &[Rect]) {
        let corner = Pt::new(self.rect.x, self.rect.y);
        let desktop = displays.iter().copied().reduce(Rect::union);
        let longer = |d: Rect| self.natural.0 > d.w || self.natural.1 > d.h;
        if !desktop.is_some_and(longer) {
            // A window of its own size can still be longer than Windows takes.
            if let Some(step) = self.largest(self.zoom) {
                self.zoom_to(step, corner);
            }
            return;
        }
        let on = displays
            .iter()
            .copied()
            .find(|display| display.contains(corner))
            .unwrap_or(displays[0]);
        let steps = ZOOMS.iter().rev().filter(|&&step| step < 100);
        let mut allowed = steps.copied().filter(|&step| self.allows(step, 0));
        let fits = |&step: &u16| {
            let (w, h) = self.size_at(step);
            w <= on.w && h <= on.h
        };
        let Some(step) = allowed.clone().find(fits).or_else(|| allowed.next_back()) else {
            return;
        };
        self.zoom_to(step, corner);
        // Its top left corner stays in view even when no step is small enough.
        self.rect.x = self.rect.x.min(on.right() - self.rect.w).max(on.x);
        self.rect.y = self.rect.y.min(on.bottom() - self.rect.h).max(on.y);
    }

    /// The picture's rectangle where the user put it.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// The picture's own size in pixels.
    pub fn natural(&self) -> (i32, i32) {
        self.natural
    }

    /// The zoom in percent.
    pub fn zoom(&self) -> u16 {
        self.zoom
    }

    /// The opacity in percent.
    pub fn opacity(&self) -> u8 {
        self.opacity
    }

    /// The opacity as the constant alpha of a layered window.
    pub fn alpha(&self) -> u8 {
        (u32::from(self.opacity) * 255 / 100) as u8
    }

    /// Puts the picture's top left corner here.
    pub fn move_to(&mut self, x: i32, y: i32) {
        self.rect.x = x;
        self.rect.y = y;
    }

    /// Zooms by whole wheel notches, in for positive ones, keeping the picture's point under
    /// `at` where it is. `others` is what [`zoomed_in`] says of the other pins. `false` when
    /// the last step is reached and nothing changed.
    pub fn zoom_by(&mut self, notches: i32, at: Pt, others: u64) -> bool {
        let mut to = self.zoom;
        for _ in 0..notches.unsigned_abs().min(ZOOMS.len() as u32) {
            let next = if notches > 0 {
                ZOOMS.iter().copied().find(|&step| step > to)
            } else {
                ZOOMS.iter().rev().copied().find(|&step| step < to)
            };
            match next.filter(|&step| self.allows(step, others)) {
                Some(step) => to = step,
                None => break,
            }
        }
        self.zoom_to(to, at)
    }

    /// Whether the picture can be shown at its own size: a very long one cannot.
    pub fn has_actual_size(&self) -> bool {
        self.allows(100, 0)
    }

    /// Shows the picture at its own size again, keeping the point under `at`.
    pub fn actual_size(&mut self, at: Pt) -> bool {
        self.has_actual_size() && self.zoom_to(100, at)
    }

    /// Takes the size of `shown` again, an earlier state of this pin: Windows did not show the
    /// present one. Whether that is another size.
    pub fn back_to(&mut self, shown: &Pin) -> bool {
        let other = self.zoom != shown.zoom;
        if other {
            self.zoom = shown.zoom;
            self.rect = shown.rect;
        }
        other
    }

    /// The largest step up to `most` that a window can have.
    fn largest(&self, most: u16) -> Option<u16> {
        let steps = ZOOMS.iter().rev().filter(|&&step| step <= most);
        steps.copied().find(|&step| self.allows(step, 0))
    }

    fn zoom_to(&mut self, zoom: u16, at: Pt) -> bool {
        if zoom == self.zoom {
            return false;
        }
        let (w, h) = self.size_at(zoom);
        let along = |point: i32, origin: i32, old: i32, new: i32| {
            let inside = i64::from(point.saturating_sub(origin)).clamp(0, i64::from(old));
            let moved = (2 * inside * i64::from(new) + i64::from(old)) / (2 * i64::from(old));
            i32::try_from(i64::from(origin) + inside - moved).unwrap_or(origin)
        };
        self.rect = Rect::new(
            along(at.x, self.rect.x, self.rect.w, w),
            along(at.y, self.rect.y, self.rect.h, h),
            w,
            h,
        );
        self.zoom = zoom;
        true
    }

    fn size_at(&self, zoom: u16) -> (i32, i32) {
        let side = |side: i32| ((i64::from(side) * i64::from(zoom) + 50) / 100).max(1) as i32;
        (side(self.natural.0), side(self.natural.1))
    }

    fn allows(&self, zoom: u16, others: u64) -> bool {
        let (w, h) = self.size_at(zoom);
        let (w, h) = (i64::from(w), i64::from(h));
        let surface = (w * h) as u64;
        w.max(h) <= MAX_SIDE
            && match zoom {
                100 => true,
                101.. => {
                    surface <= MAX_SURFACE
                        // Zooming out by a step that is still an enlargement is always possible.
                        && (zoom < self.zoom || others.saturating_add(surface) <= MAX_PIXELS)
                }
                _ => w.max(h) >= MIN_SIDE,
            }
    }

    /// Changes the opacity by whole wheel notches of five percent.
    pub fn fade_by(&mut self, notches: i32) -> bool {
        let to = i32::from(self.opacity) + notches.clamp(-20, 20) * OPACITY_STEP;
        self.set_opacity(to.clamp(0, 100) as u8)
    }

    /// Sets the opacity in percent, within 25 to 100.
    pub fn set_opacity(&mut self, percent: u8) -> bool {
        let to = percent.clamp(MIN_OPACITY, 100);
        std::mem::replace(&mut self.opacity, to) != to
    }

    /// Where the picture is shown on these displays: its own place while a piece of it that a
    /// hand can take is on one of them, and otherwise moved, at the same size, to the nearest.
    pub fn shown(&self, displays: &[Rect]) -> Rect {
        let rect = self.rect;
        let reachable = |display: &Rect| {
            rect.intersect(*display)
                .is_some_and(|part| part.w >= rect.w.min(REACH) && part.h >= rect.h.min(REACH))
        };
        if displays.iter().any(reachable) {
            return rect;
        }
        let gap = |low: i32, size: i32, from: i32, length: i32| {
            let before = i64::from(from) - i64::from(low) - i64::from(size);
            let after = i64::from(low) - i64::from(from) - i64::from(length);
            before.max(after).max(0)
        };
        let Some(display) = displays
            .iter()
            .filter(|display| !display.is_empty())
            .min_by_key(|d| {
                let x = gap(rect.x, rect.w, d.x, d.w);
                let y = gap(rect.y, rect.h, d.y, d.h);
                x * x + y * y
            })
        else {
            return rect;
        };
        // One too large for the display sits at its corner, where its buttons can be reached.
        let within = |at: i32, size: i32, low: i32, high: i32| at.min(high - size).max(low);
        Rect::new(
            within(rect.x, rect.w, display.x, display.right()),
            within(rect.y, rect.h, display.y, display.bottom()),
            rect.w,
            rect.h,
        )
    }
}

/// Why another pin is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Full {
    /// There are [`MAX_PINS`] already.
    Count,
    /// The pictures together would pass [`MAX_PIXELS`].
    Pixels,
}

impl Full {
    /// What the user is told.
    pub fn text(self) -> &'static str {
        match self {
            Full::Count => "Not pinned: there are 24 pins. Close one first",
            Full::Pixels => "Not pinned: the pins are too large together. Close one first",
        }
    }
}

fn pixels(w: i32, h: i32) -> u64 {
    u64::from(w.unsigned_abs()) * u64::from(h.unsigned_abs())
}

/// The window pixels of the pins that are larger than their pictures. The others together are
/// bounded by the pictures, which [`room`] counts.
pub fn zoomed_in<'a>(pins: impl IntoIterator<Item = &'a Pin>) -> u64 {
    pins.into_iter()
        .filter(|pin| pin.zoom > 100)
        .map(|pin| pixels(pin.rect.w, pin.rect.h))
        .sum()
}

/// Whether this pin can join these.
pub fn room(pins: &[Pin], pin: &Pin) -> Result<(), Full> {
    let held: u64 = pins.iter().map(|p| pixels(p.natural.0, p.natural.1)).sum();
    if pins.len() >= MAX_PINS {
        Err(Full::Count)
    } else if held + pixels(pin.natural.0, pin.natural.1) > MAX_PIXELS
        || pin.zoom > 100 && zoomed_in(pins) + zoomed_in([pin]) > MAX_PIXELS
    {
        Err(Full::Pixels)
    } else {
        Ok(())
    }
}

const HEADER: &str = "mdcap-pins=1";

/// The pins as the text of the saved state, one line each, and after them the lines `left` from
/// an earlier state as they were. It names captures by id only, so it holds nothing of what a
/// picture shows or of its window's title.
pub fn to_text(pins: &[Pin], left: &[String]) -> String {
    use std::fmt::Write as _;
    let mut text = format!("{HEADER}\n");
    for pin in pins {
        let r = pin.rect;
        let _ = writeln!(
            text,
            "{}\t{}\t{},{}\t{},{}\t{}\t{}\t{}",
            pin.serial,
            pin.id.to_text(),
            r.x,
            r.y,
            pin.natural.0,
            pin.natural.1,
            pin.zoom,
            pin.opacity,
            if pin.through { "through" } else { "solid" }
        );
    }
    for line in left {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// The line of a saved state for one pin.
pub fn line(pin: &Pin) -> String {
    let text = to_text(std::slice::from_ref(pin), &[]);
    text.lines().nth(1).unwrap_or_default().to_owned()
}

/// The capture and the number a line begins with, also when the rest of it cannot be read or
/// it is past the limits. They name the pin's picture file.
pub fn named(line: &str) -> Option<(CaptureId, u32)> {
    let mut fields = line.split('\t');
    let serial = fields.next()?;
    let number: u32 = serial.parse().ok()?;
    let id = fields.next()?;
    let parsed = CaptureId::parse(id)?;
    (number.to_string() == serial && parsed.to_text() == id).then_some((parsed, number))
}

/// A saved state as it was read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// The pins of the readable lines, oldest first, within the limits.
    pub pins: Vec<Pin>,
    /// The lines that could not be read or were past the limits, as they are. The next state
    /// keeps them.
    pub left: Vec<String>,
}

/// Reads a saved state; `None` for text that is not one, or is one of a later version.
pub fn from_text(text: &str) -> Option<Saved> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return None;
    }
    let mut saved = Saved::default();
    for line in lines.filter(|line| !line.is_empty()) {
        match read_line(line).filter(|pin| {
            saved.pins.iter().all(|other| other.serial != pin.serial)
                && room(&saved.pins, pin).is_ok()
        }) {
            Some(pin) => saved.pins.push(pin),
            None => saved.left.push(line.to_owned()),
        }
    }
    Some(saved)
}

fn read_line(line: &str) -> Option<Pin> {
    let mut fields = line.split('\t');
    let mut next = || fields.next();
    let serial = next()?.parse().ok()?;
    let id = CaptureId::parse(next()?)?;
    let pair = |text: &str| {
        let (a, b) = text.split_once(',')?;
        Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
    };
    let (x, y) = pair(next()?)?;
    let (w, h) = pair(next()?)?;
    let zoom: u16 = next()?.parse().ok()?;
    let opacity = next()?.parse().ok()?;
    let through = match next()? {
        "through" => true,
        "solid" => false,
        _ => return None,
    };
    // Far outside any desktop, a place is damage and not a place.
    let near = |v: i32| (-1_000_000..=1_000_000).contains(&v);
    let sized = |v: i32| (1..=1_000_000).contains(&v);
    if next().is_some() || !(near(x) && near(y) && sized(w) && sized(h)) {
        return None;
    }
    let mut pin = Pin::new(serial, id, Rect::new(x, y, w, h));
    if !ZOOMS.contains(&zoom) {
        return None;
    }
    if pin.allows(zoom, 0) {
        pin.zoom_to(zoom, Pt::new(x, y));
    } else if zoom > 100 || pin.has_actual_size() {
        return None;
    } else {
        // Saved at a size that no window has.
        pin.zoom_to(pin.largest(zoom)?, Pt::new(x, y));
    }
    pin.set_opacity(opacity);
    pin.through = through;
    Some(pin)
}

/// The buttons a pin shows at its top right while the pointer is over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Put the picture on the clipboard.
    Copy,
    /// Let the mouse through to what is under the pin.
    Through,
    /// The menu a right click opens.
    More,
    /// Close the pin.
    Close,
}

/// The buttons from left to right.
pub const TOOLS: [Tool; 4] = [Tool::Copy, Tool::Through, Tool::More, Tool::Close];

/// Where the buttons are in a picture of this size, in its own pixels: 26 square and 30 apart
/// at 100 % scaling, 6 from the corner. None when the picture is too small to hold them all;
/// the right click offers the same.
pub fn tools(w: i32, h: i32, dpi: u32) -> Option<[Rect; 4]> {
    let px = |v: i32| (v * dpi.max(1) as i32 + 48) / 96;
    let (side, step, inset) = (px(26), px(30), px(6));
    let span = 3 * step + side;
    (w >= span + 2 * inset && h >= side + 2 * inset).then(|| {
        std::array::from_fn(|i| Rect::new(w - inset - span + i as i32 * step, inset, side, side))
    })
}

/// The button at a point of the picture.
pub fn tool_at(w: i32, h: i32, dpi: u32, at: Pt) -> Option<Tool> {
    let i = tools(w, h, dpi)?.iter().position(|r| r.contains(at))?;
    Some(TOOLS[i])
}

/// Turns wheel messages into whole notches. A precision touchpad sends parts of a notch.
#[derive(Clone, Copy, Debug, Default)]
pub struct Notches(i32);

impl Notches {
    /// The notches this delta completes; 120 is one. Turning round forgets the part before.
    pub fn add(&mut self, delta: i32) -> i32 {
        if self.0.signum() * delta.signum() < 0 {
            self.0 = 0;
        }
        self.0 = self.0.saturating_add(delta);
        let whole = self.0 / 120;
        self.0 -= whole * 120;
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::Ids;

    fn id() -> CaptureId {
        Ids::default().next(1_700_000_000_000)
    }

    fn pin(rect: Rect) -> Pin {
        Pin::new(1, id(), rect)
    }

    #[test]
    fn a_new_pin_lies_exactly_over_what_was_captured() {
        let at = Rect::new(-300, 40, 321, 87);
        let pin = pin(at);
        assert_eq!(pin.rect(), at);
        assert_eq!(pin.shown(&[Rect::new(-1920, 0, 1920, 1080)]), at);
        assert_eq!((pin.zoom(), pin.opacity(), pin.alpha()), (100, 100, 255));
        assert!(!pin.through);
        assert_eq!(pin.natural(), (321, 87));
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer_and_comes_back_to_the_same_size() {
        let mut p = pin(Rect::new(100, 200, 400, 300));
        let at = Pt::new(300, 350);
        assert!(p.zoom_by(5, at, 0));
        assert_eq!(p.zoom(), 200);
        assert_eq!(p.rect(), Rect::new(-100, 50, 800, 600));
        assert!(p.zoom_by(-5, at, 0));
        assert_eq!(p.rect(), Rect::new(100, 200, 400, 300));
        // A pointer at the corner holds the corner.
        p.zoom_by(1, Pt::new(100, 200), 0);
        assert_eq!((p.rect().x, p.rect().y), (100, 200));
        assert!(p.actual_size(Pt::new(100, 200)));
        assert!(!p.actual_size(Pt::new(100, 200)));
        p.move_to(-7, 9);
        assert_eq!(p.rect(), Rect::new(-7, 9, 400, 300));
    }

    #[test]
    fn zoom_stops_at_its_ends_and_at_the_largest_window() {
        let at = Pt::new(0, 0);
        let mut p = pin(Rect::new(0, 0, 400, 300));
        assert!(p.zoom_by(i32::MAX, at, 0));
        assert_eq!(p.zoom(), 800);
        assert!(!p.zoom_by(1, at, 0));
        p.zoom_by(i32::MIN, at, 0);
        assert_eq!(p.zoom(), 10);
        assert!(!p.zoom_by(-1, at, 0));
        // A whole 4K screen has 8.3 million pixels: 125 % fits the limit, 150 % does not.
        let mut screen = pin(Rect::new(0, 0, 3840, 2160));
        screen.zoom_by(20, at, 0);
        assert_eq!(screen.zoom(), 125);
        // One larger than the limit at its own size is shown, zooms out and comes back.
        let mut wide = pin(Rect::new(0, 0, 11_520, 2160));
        assert!(!wide.zoom_by(1, at, 0));
        assert!(wide.zoom_by(-1, at, 0));
        assert!(wide.zoom_by(1, at, 0));
        assert_eq!(wide.zoom(), 100);
        // A small one never shrinks below what a hand can take.
        let mut small = pin(Rect::new(0, 0, 40, 12));
        small.zoom_by(-20, at, 0);
        assert_eq!(small.rect().w, 32);
        let mut dot = pin(Rect::new(0, 0, 3, 3));
        assert!(!dot.zoom_by(-1, at, 0));
        assert!(dot.zoom_by(20, at, 0));
    }

    #[test]
    fn a_page_longer_than_the_desktop_starts_small_enough_to_be_seen() {
        let (left, right) = (Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 1280, 720));
        let displays = [left, right];
        // Anything that was on the screen at once stays exactly where it was.
        for at in [
            Rect::new(40, 900, 700, 1080),
            Rect::new(1000, 100, 2000, 500),
            Rect::new(0, 0, 3200, 1080),
        ] {
            let mut p = pin(at);
            p.fit(&displays);
            assert_eq!((p.rect(), p.zoom()), (at, 100));
        }
        // A page of three screens is shown whole on the display it was scrolled on.
        let mut page = pin(Rect::new(2000, 300, 700, 2100));
        page.fit(&displays);
        assert_eq!(page.zoom(), 33);
        assert_eq!(page.rect(), Rect::new(2000, 27, 231, 693));
        assert_eq!(page.natural(), (700, 2100));
        assert!(page.actual_size(Pt::new(2000, 27)));
        assert_eq!(page.rect(), Rect::new(2000, 27, 700, 2100));
        // The longest page fits at no step: the smallest one, from the display's top.
        let mut longest = pin(Rect::new(100, 200, 1200, 32_000));
        longest.fit(&displays);
        assert_eq!(longest.zoom(), 10);
        assert_eq!(longest.rect(), Rect::new(100, 0, 120, 3200));
        // Without a display nothing is known, so nothing changes.
        let mut blind = pin(Rect::new(0, 0, 10, 9000));
        blind.fit(&[]);
        assert_eq!(blind.zoom(), 100);
    }

    #[test]
    fn no_step_makes_a_window_longer_than_windows_takes() {
        let at = Pt::new(0, 0);
        let display = [Rect::new(0, 0, 1920, 1080)];
        let mut page = pin(Rect::new(0, 0, 1200, 32_000));
        assert!(!page.has_actual_size() && !page.actual_size(at));
        page.fit(&display);
        // In by the wheel as far as it goes: 50 % is 16,000 pixels, 67 % is 21,440.
        page.zoom_by(20, at, 0);
        assert_eq!((page.zoom(), page.rect().h), (50, 16_000));
        assert!(!page.actual_size(at));
        // Also when no display is known, or when they are together longer than the picture.
        for displays in [&[][..], &[Rect::new(0, 0, 1920, 40_000)]] {
            let mut page = pin(Rect::new(0, 0, 1200, 32_000));
            page.fit(displays);
            assert_eq!(page.zoom(), 50, "{displays:?}");
        }
        // One saved at its own size comes back at the largest there is.
        let saved = line(&page).replace("\t50\t100", "\t100\t100");
        let back = from_text(&format!("{HEADER}\n{saved}\n")).unwrap();
        assert_eq!((back.pins[0].zoom(), back.left.len()), (50, 0));
    }

    #[test]
    fn a_size_that_was_not_shown_is_taken_back() {
        let at = Pt::new(120, 120);
        let mut p = pin(Rect::new(100, 100, 400, 300));
        let shown = p.clone();
        p.set_opacity(50);
        assert!(!p.back_to(&shown), "the same size");
        p.zoom_by(3, at, 0);
        assert!(p.back_to(&shown));
        assert_eq!((p.rect(), p.zoom(), p.opacity()), (shown.rect(), 100, 50));
    }

    #[test]
    fn opacity_stays_between_a_quarter_and_full() {
        let mut p = pin(Rect::new(0, 0, 40, 40));
        assert!(!p.fade_by(1));
        assert!(p.fade_by(-1));
        assert_eq!(p.opacity(), 95);
        p.fade_by(-1000);
        assert_eq!(p.opacity(), MIN_OPACITY);
        assert!(!p.fade_by(-1));
        assert_eq!(p.alpha(), 63);
        p.set_opacity(50);
        assert_eq!((p.opacity(), p.alpha()), (50, 127));
        p.set_opacity(0);
        assert_eq!(p.opacity(), MIN_OPACITY);
    }

    #[test]
    fn a_lost_display_moves_the_pin_to_a_visible_place_and_gives_it_back() {
        let (left, right) = (Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 1280, 720));
        let p = pin(Rect::new(3000, 600, 400, 300));
        // Hanging over an edge is a place the user chose.
        assert_eq!(p.shown(&[left, right]), p.rect());
        assert_eq!(p.shown(&[left]), Rect::new(1520, 600, 400, 300));
        assert_eq!(p.shown(&[left, right]), p.rect());
        // Only a sliver left on the screen counts as lost.
        let sliver = pin(Rect::new(1900, 1070, 400, 300));
        assert_eq!(sliver.shown(&[left]), Rect::new(1520, 780, 400, 300));
        // One larger than the display shows its top left corner.
        let large = pin(Rect::new(5000, 0, 2500, 1300));
        assert_eq!(large.shown(&[left]), Rect::new(0, 0, 2500, 1300));
        // The nearest display wins, and no display at all changes nothing.
        let near = pin(Rect::new(3300, 100, 50, 50));
        assert_eq!(near.shown(&[left, right]), Rect::new(3150, 100, 50, 50));
        assert_eq!(near.shown(&[]), near.rect());
    }

    #[test]
    fn the_count_and_the_pixels_are_bounded() {
        let small = pin(Rect::new(0, 0, 10, 10));
        let large = pin(Rect::new(0, 0, 8192, 8192));
        let pins = vec![small.clone(); MAX_PINS];
        assert_eq!(room(&pins, &small), Err(Full::Count));
        assert_eq!(room(&pins[..1], &small), Ok(()));
        assert_eq!(room(&[], &large), Ok(()));
        assert_eq!(room(&pins[..1], &large), Err(Full::Pixels));
        assert!(Full::Count.text().contains(&MAX_PINS.to_string()));
        assert_ne!(Full::Count.text(), Full::Pixels.text());
    }

    #[test]
    fn the_windows_of_all_zoomed_pins_are_bounded_together() {
        let at = Pt::new(0, 0);
        // At 800 % each is a window of 16 million pixels.
        let mut pins: Vec<_> = (1..=6)
            .map(|serial| Pin::new(serial, id(), Rect::new(0, 0, 512, 512)))
            .collect();
        for i in 0..pins.len() {
            let others = zoomed_in(pins.iter().filter(|p| p.serial != i as u32 + 1));
            pins[i].zoom_by(20, at, others);
        }
        assert_eq!(pins[3].zoom(), 800);
        // Four such windows use the whole of it; a smaller one gives some back.
        assert_eq!((pins[4].zoom(), pins[5].zoom()), (100, 100));
        assert_eq!(zoomed_in(&pins), MAX_PIXELS);
        let others = zoomed_in(&pins[1..]);
        assert!(pins[0].zoom_by(-1, at, others));
        assert_eq!(pins[0].zoom(), 600);
        assert!(zoomed_in(&pins) < MAX_PIXELS);
        // Even when there is no room at all a step back is.
        assert!(pins[0].zoom_by(-1, at, MAX_PIXELS));
        assert_eq!(pins[0].zoom(), 400);
        assert!(!pins[0].zoom_by(1, at, MAX_PIXELS));
        // A saved state cannot ask for more either.
        let full = pins[3].clone();
        assert_eq!(room(&vec![full.clone(); 4], &full), Err(Full::Pixels));
        assert_eq!(room(&vec![full; 4], &pins[4]), Ok(()));
    }

    #[test]
    fn the_saved_state_comes_back_as_it_was() {
        let mut first = pin(Rect::new(-1500, 20, 400, 300));
        first.zoom_by(3, Pt::new(-1400, 100), 0);
        first.set_opacity(55);
        let mut second = Pin::new(7, id(), Rect::new(1, 2, 3, 4));
        second.through = true;
        let pins = vec![first, second];
        let text = to_text(&pins, &[]);
        assert_eq!(
            text,
            format!("{HEADER}\n{}\n{}\n", line(&pins[0]), line(&pins[1]))
        );
        assert_eq!(named(&line(&pins[1])), Some((pins[1].id, 7)));
        let left = Vec::new();
        assert_eq!(from_text(&text), Some(Saved { pins, left }));
        assert_eq!(from_text(&to_text(&[], &[])), Some(Saved::default()));
    }

    #[test]
    fn damage_drops_its_line_only_and_another_version_is_not_read() {
        let good = pin(Rect::new(5, 6, 70, 80));
        let line = &line(&good);
        let bad = [
            line.replace("solid", "maybe"),
            line.replace("70,80", "0,80"),
            line.replace("70,80", "70000,70000"),
            line.replace("5,6", "5,99999999"),
            line.replace("\t100\t100", "\t101\t100"),
            format!("{line}\tmore"),
            line.replace('\t', " "),
            // The same number twice.
            line.to_owned(),
        ];
        for bad in &bad {
            let saved = from_text(&format!("{HEADER}\n{line}\n{bad}\n")).unwrap();
            assert_eq!(saved.pins, std::slice::from_ref(&good));
            assert_eq!(saved.left, std::slice::from_ref(bad));
            // Written with other pins and read again, it is still there.
            let again = from_text(&to_text(&saved.pins, &saved.left)).unwrap();
            assert_eq!(again, saved);
        }
        // What names the picture is read as long as it is whole.
        assert_eq!(named(&bad[0]), Some((good.id, 1)));
        for bad in [
            "",
            "1",
            "01\tx",
            "nonsense",
            &line.replace('\t', " "),
            &line[1..],
        ] {
            assert_eq!(named(bad), None, "{bad}");
        }
        assert_eq!(named(&format!("0{line}")), None);
        let mut many = format!("{HEADER}\n");
        for serial in 0..MAX_PINS + 3 {
            many.push_str(&format!("{serial}{}\n", &line[1..]));
        }
        let saved = from_text(&many).unwrap();
        assert_eq!((saved.pins.len(), saved.left.len()), (MAX_PINS, 3));
        assert_eq!(from_text(&format!("mdcap-pins=2\n{line}\n")), None);
        assert_eq!(from_text(""), None);
    }

    #[test]
    fn the_buttons_sit_in_the_corner_and_only_where_they_fit() {
        let at = tools(400, 300, 96).unwrap();
        assert_eq!(at[3], Rect::new(368, 6, 26, 26));
        assert_eq!(at[0].x, 368 - 90);
        assert_eq!(tool_at(400, 300, 96, Pt::new(370, 8)), Some(Tool::Close));
        assert_eq!(tool_at(400, 300, 96, Pt::new(280, 8)), Some(Tool::Copy));
        assert_eq!(tool_at(400, 300, 96, Pt::new(305, 8)), None);
        assert_eq!(tools(127, 300, 96), None);
        assert_eq!(tools(400, 37, 96), None);
        assert_eq!(tools(200, 100, 192), None);
        assert_eq!(tools(400, 300, 192).unwrap()[3].w, 52);
    }

    #[test]
    fn parts_of_a_notch_add_up_and_turning_round_starts_over() {
        let mut wheel = Notches::default();
        assert_eq!(wheel.add(120), 1);
        assert_eq!(wheel.add(-240), -2);
        assert_eq!([wheel.add(50), wheel.add(50), wheel.add(50)], [0, 0, 1]);
        assert_eq!(wheel.add(-100), 0);
        assert_eq!(wheel.add(-20), -1);
    }
}
