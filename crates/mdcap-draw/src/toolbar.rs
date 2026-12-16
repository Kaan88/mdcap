//! The annotation toolbars of the editor and the overlay: rows of icon buttons, colour swatches
//! and option segments, in groups split by a thin divider. Layout, hit testing and drawing only;
//! the caller builds the rows from its own state, keeps the pointer and maps a key back to what
//! the item does. Layout needs no painter, so a hit test and the picture always agree.
//!
//! A row has groups on the left and groups on the right. When the row is too narrow for all of
//! them, the labels of push buttons and the captions go first (their tips keep the words), and
//! then the last groups on the left, so the right side (where the delivery buttons are) stays.

use mdshared_ui::controls::{button, icon_button};
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, mix};
use mdshared_ui::theme::Palette;

/// The height of a toolbar row, in logical px.
pub const ROW: f32 = 40.;
/// The side of an icon item.
pub const ITEM: f32 = 32.;
const GAP: f32 = 13.;
const SPACE: f32 = 2.;
const PAD: f32 = 4.;
/// The tight sizes, for a row that is still too narrow once compact.
const TIGHT_ITEM: f32 = 28.;
const TIGHT_GAP: f32 = 9.;

/// How much a row was squeezed to fit: labels and captions go first, then items and the gaps
/// between groups shrink, and only then do groups go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    Full,
    Compact,
    Tight,
}

impl Fit {
    fn compact(self) -> bool {
        self != Fit::Full
    }

    fn item(self) -> f32 {
        if self == Fit::Tight { TIGHT_ITEM } else { ITEM }
    }

    fn gap(self) -> f32 {
        if self == Fit::Tight { TIGHT_GAP } else { GAP }
    }
}
const CHAR: f32 = 6.6;

/// What an item shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Art {
    /// A square button with a glyph.
    Icon(&'static str),
    /// A colour to pick.
    Swatch([u8; 3]),
    /// A line weight to pick, drawn as a short stroke that thick (in logical px, capped).
    Weight(f32),
    /// A short word or number to pick.
    Text(String),
    /// A push button with an optional glyph; the primary one is the accent.
    Button {
        icon: Option<&'static str>,
        label: String,
        primary: bool,
    },
    /// A quiet caption that names the group after it; it cannot be pressed.
    Caption(String),
}

/// One item of a row. `key` is the caller's name for it; a caption has none.
#[derive(Clone, Debug, PartialEq)]
pub struct Item<K> {
    pub key: Option<K>,
    pub art: Art,
    /// The tooltip: what it does and its key, as "Arrow · A".
    pub tip: String,
    /// Chosen: the current tool, colour or value.
    pub on: bool,
    pub enabled: bool,
}

impl<K> Item<K> {
    fn new(key: Option<K>, art: Art, tip: impl Into<String>) -> Self {
        Self {
            key,
            art,
            tip: tip.into(),
            on: false,
            enabled: true,
        }
    }

    pub fn icon(key: K, icon: &'static str, tip: impl Into<String>) -> Self {
        Self::new(Some(key), Art::Icon(icon), tip)
    }

    pub fn swatch(key: K, colour: [u8; 3], tip: impl Into<String>) -> Self {
        Self::new(Some(key), Art::Swatch(colour), tip)
    }

    pub fn weight(key: K, width: f32, tip: impl Into<String>) -> Self {
        Self::new(Some(key), Art::Weight(width), tip)
    }

    pub fn text(key: K, label: impl Into<String>, tip: impl Into<String>) -> Self {
        Self::new(Some(key), Art::Text(label.into()), tip)
    }

    pub fn button(
        key: K,
        icon: Option<&'static str>,
        label: impl Into<String>,
        primary: bool,
        tip: impl Into<String>,
    ) -> Self {
        Self::new(
            Some(key),
            Art::Button {
                icon,
                label: label.into(),
                primary,
            },
            tip,
        )
    }

    pub fn caption(label: impl Into<String>) -> Self {
        Self::new(None, Art::Caption(label.into()), "")
    }

    /// The same item, chosen or not.
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    /// The same item, usable or not. A disabled item is drawn faint and is never hit.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    fn width(&self, fit: Fit) -> f32 {
        let chars = |s: &str| s.chars().count() as f32 * CHAR;
        let compact = fit.compact();
        let tight = fit == Fit::Tight;
        match &self.art {
            Art::Icon(_) => fit.item(),
            Art::Swatch(_) if tight => 26.,
            Art::Swatch(_) => 28.,
            Art::Weight(_) if tight => 26.,
            Art::Weight(_) => 30.,
            Art::Text(label) if tight => (chars(label) + 10.).max(26.),
            Art::Text(label) => (chars(label) + 14.).max(30.),
            Art::Button {
                icon,
                label,
                primary,
            } => {
                if compact && icon.is_some() {
                    fit.item()
                } else {
                    let w = chars(label) + 26. + if icon.is_some() { 22. } else { 0. };
                    if *primary { w.max(76.) } else { w }
                }
            }
            Art::Caption(label) if !compact => chars(label) + 8.,
            Art::Caption(_) => 0.,
        }
    }
}

/// Items that belong together. A joined group is drawn as one segmented frame, for values of
/// one option; the others are loose buttons.
#[derive(Clone, Debug, PartialEq)]
pub struct Group<K> {
    pub items: Vec<Item<K>>,
    pub joined: bool,
    /// On a row too narrow for every group, this left group goes only after the groups
    /// that are not kept, though it keeps its place.
    pub kept: bool,
}

impl<K> Group<K> {
    pub fn new(items: Vec<Item<K>>) -> Self {
        Self {
            items,
            joined: false,
            kept: false,
        }
    }

    /// A segmented group of values. A caption first stays outside the frame.
    pub fn joined(items: Vec<Item<K>>) -> Self {
        Self {
            items,
            joined: true,
            kept: false,
        }
    }

    /// The group stays on a narrow row while groups that are not kept can go.
    pub fn kept(mut self) -> Self {
        self.kept = true;
        self
    }

    fn width(&self, fit: Fit) -> f32 {
        let widths: Vec<f32> = self
            .items
            .iter()
            .map(|item| item.width(fit))
            .filter(|&w| w > 0.)
            .collect();
        let space = if self.joined { 0. } else { SPACE };
        let caption = self.caption_gap(fit.compact());
        widths.iter().sum::<f32>() + space * widths.len().saturating_sub(1) as f32 + caption
    }

    /// The space between a joined group's caption and its frame.
    fn caption_gap(&self, compact: bool) -> f32 {
        let captioned = !compact
            && self.joined
            && matches!(
                self.items.first(),
                Some(Item {
                    art: Art::Caption(_),
                    ..
                })
            );
        if captioned { 4. } else { 0. }
    }
}

/// A row: groups from the left edge and groups ending at the right edge.
#[derive(Clone, Debug, PartialEq)]
pub struct Row<K> {
    pub left: Vec<Group<K>>,
    pub right: Vec<Group<K>>,
}

impl<K> Default for Row<K> {
    fn default() -> Self {
        Self {
            left: Vec::new(),
            right: Vec::new(),
        }
    }
}

/// A row laid out in a rectangle.
#[derive(Clone, Debug)]
pub struct Strip<K> {
    rect: Rect,
    fit: Fit,
    items: Vec<(Item<K>, Rect)>,
    frames: Vec<Rect>,
    dividers: Vec<Rect>,
    /// Groups on the left that did not fit and are not shown.
    dropped: usize,
}

impl<K: Copy + PartialEq> Strip<K> {
    /// Lays `row` out in `rect`, every item centred on the row's middle.
    pub fn layout(rect: Rect, row: Row<K>) -> Self {
        let Row {
            mut left,
            mut right,
        } = row;
        // A group with nothing to show at a size (a caption once the row is compact) takes
        // no divider or gap either.
        let total = |left: &[Group<K>], right: &[Group<K>], fit: Fit| {
            let widths = |groups: &[Group<K>]| {
                let n = groups.iter().filter(|g| g.width(fit) > 0.).count();
                groups.iter().map(|g| g.width(fit)).sum::<f32>()
                    + fit.gap() * n.saturating_sub(1) as f32
            };
            let shown = |groups: &[Group<K>]| groups.iter().any(|g| g.width(fit) > 0.);
            let gap = if shown(left) && shown(right) {
                fit.gap()
            } else {
                0.
            };
            PAD * 2. + widths(left) + widths(right) + gap
        };
        let fit = [Fit::Full, Fit::Compact]
            .into_iter()
            .find(|&fit| total(&left, &right, fit) <= rect.w)
            .unwrap_or(Fit::Tight);
        left.retain(|g| g.width(fit) > 0.);
        right.retain(|g| g.width(fit) > 0.);
        let mut dropped = 0;
        while !left.is_empty() && total(&left, &right, fit) > rect.w {
            // The last group that is not kept, else the last one.
            let at = left.iter().rposition(|g| !g.kept).unwrap_or(left.len() - 1);
            left.remove(at);
            dropped += 1;
        }
        let gap = fit.gap();
        let mut strip = Self {
            rect,
            fit,
            items: Vec::new(),
            frames: Vec::new(),
            dividers: Vec::new(),
            dropped,
        };
        let mut x = rect.x + PAD;
        for (i, group) in left.into_iter().enumerate() {
            if i > 0 {
                strip.divider(x);
                x += gap;
            }
            x = strip.place(group, x);
        }
        let width: f32 = right.iter().map(|g| g.width(fit)).sum::<f32>()
            + gap * right.len().saturating_sub(1) as f32;
        // With nothing on the left the right side needs no gap before it.
        let floor = if strip.items.is_empty() { x } else { x + gap };
        let mut x = (rect.right() - PAD - width).max(floor);
        if !strip.items.is_empty() && !right.is_empty() {
            strip.divider(x - gap);
        }
        for (i, group) in right.into_iter().enumerate() {
            if i > 0 {
                strip.divider(x);
                x += gap;
            }
            x = strip.place(group, x);
        }
        strip
    }

    fn divider(&mut self, x: f32) {
        let h = (self.fit.item() - 12.).min(self.rect.h);
        self.dividers.push(Rect::new(
            (x + self.fit.gap() / 2.).floor(),
            self.rect.cy() - h / 2.,
            1.,
            h,
        ));
    }

    fn place(&mut self, group: Group<K>, mut x: f32) -> f32 {
        let h = self.fit.item().min(self.rect.h - 4.).max(0.);
        let y = self.rect.cy() - h / 2.;
        let space = if group.joined { 0. } else { SPACE };
        let caption_gap = group.caption_gap(self.fit.compact());
        let mut frame: Option<Rect> = None;
        let mut first = true;
        for item in group.items {
            let w = item.width(self.fit);
            if w <= 0. {
                continue;
            }
            if !first {
                x += space;
            }
            first = false;
            let r = Rect::new(x, y, w, h);
            x += w;
            if matches!(item.art, Art::Caption(_)) {
                x += caption_gap;
            } else if group.joined {
                frame = Some(frame.map_or(r, |f| Rect::new(f.x, f.y, r.right() - f.x, f.h)));
            }
            self.items.push((item, r));
        }
        self.frames.extend(frame);
        x
    }

    /// The rectangle the row was laid out in.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Whether labels and captions were left out to fit (and perhaps items shrunk too).
    pub fn compact(&self) -> bool {
        self.fit.compact()
    }

    /// How many groups from the left did not fit and are not shown.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// The right edge of the last item, or the left edge of an empty row.
    pub fn used_right(&self) -> f32 {
        self.items
            .iter()
            .map(|(_, r)| r.right())
            .fold(self.rect.x, f32::max)
            + PAD
    }

    /// The usable item at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<K> {
        self.items
            .iter()
            .find(|(item, r)| item.enabled && item.key.is_some() && r.contains(x, y))
            .and_then(|(item, _)| item.key)
    }

    /// The item named `key` and where it is.
    pub fn item(&self, key: K) -> Option<(&Item<K>, Rect)> {
        self.items
            .iter()
            .find(|(item, _)| item.key == Some(key))
            .map(|(item, r)| (item, *r))
    }

    /// Every item placed, in order.
    pub fn items(&self) -> impl Iterator<Item = (&Item<K>, Rect)> {
        self.items.iter().map(|(item, r)| (item, *r))
    }

    /// Draws the row over the caller's background. `hover` is the item under the pointer and
    /// `pressed` the one a held press started on.
    pub fn draw(&self, p: &mut Painter, pal: &Palette, hover: Option<K>, pressed: Option<K>) {
        for d in &self.dividers {
            p.fill(*d, pal.line);
        }
        for f in &self.frames {
            p.rbox(*f, 6., pal.field);
        }
        for (item, r) in &self.items {
            let hovered = item.enabled && item.key.is_some() && item.key == hover;
            let look = button::Look {
                hovered,
                pressed: hovered && pressed.is_some() && pressed == item.key,
                disabled: !item.enabled,
                ..Default::default()
            };
            draw_item(p, pal, item, *r, look, self.fit.compact());
        }
    }
}

fn tint(pal: &Palette) -> Rgb {
    mix(pal.popup, pal.accent, 0.22)
}

fn draw_item<K>(
    p: &mut Painter,
    pal: &Palette,
    item: &Item<K>,
    r: Rect,
    look: button::Look,
    compact: bool,
) {
    let ink = if !item.enabled {
        pal.faint
    } else if item.on {
        pal.accent
    } else {
        pal.text
    };
    let back = |p: &mut Painter, inset: f32| {
        let r = r.inset(inset);
        if item.on {
            p.rbox(r, 5., tint(pal));
        } else if look.pressed {
            p.rbox(r, 5., pal.press);
        } else if look.hovered {
            p.rbox(r, 5., pal.hover);
        }
    };
    match &item.art {
        Art::Icon(icon) => {
            if item.on || !item.enabled {
                back(p, 0.);
                p.icon(icon, icon_button::ICON, r.cx(), r.cy(), ink);
            } else {
                icon_button::draw(p, pal, r, icon, look);
            }
        }
        Art::Swatch(colour) => {
            back(p, 2.);
            let side = 16.;
            let dot = Rect::new(r.cx() - side / 2., r.cy() - side / 2., side, side);
            if item.on {
                p.frame(dot.inset(-3.), 11., tint(pal), pal.accent);
            }
            p.frame(dot, 8., *colour, mix(*colour, pal.text, 0.35));
        }
        Art::Weight(width) => {
            back(p, 2.);
            let h = width.clamp(1., 10.);
            p.rbox(Rect::new(r.cx() - 8., r.cy() - h / 2., 16., h), h / 2., ink);
        }
        Art::Text(label) => {
            back(p, 2.);
            let clip = p.clip(r);
            p.text_center(Face::Ui, 12., r, label, ink);
            p.restore(clip);
        }
        Art::Button {
            icon,
            label,
            primary,
        } => {
            let kind = if *primary {
                button::Kind::Primary
            } else {
                button::Kind::Subtle
            };
            match icon {
                Some(icon) if compact => icon_button::draw(p, pal, r, icon, look),
                _ => button::draw_with_icon(p, pal, r, *icon, label, kind, look),
            }
        }
        Art::Caption(label) => {
            p.text(Face::Ui, 12., r.x + 2., r.cy(), label, pal.muted, r.w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(n: usize) -> Row<usize> {
        Row {
            left: vec![
                Group::new(
                    (0..n)
                        .map(|i| Item::icon(i, crate::icons::ARROW, "tool"))
                        .collect(),
                ),
                Group::joined(vec![
                    Item::caption("Width"),
                    Item::weight(100, 2., "2").on(true),
                    Item::weight(101, 4., "4"),
                ]),
            ],
            right: vec![Group::new(vec![Item::button(
                200,
                Some(mdshared_ui::glyph::COPY),
                "Copy",
                true,
                "Copy · Ctrl+C",
            )])],
        }
    }

    #[test]
    fn items_are_hit_where_they_are_drawn_and_the_right_side_ends_at_the_edge() {
        let strip = Strip::layout(Rect::new(10., 0., 800., ROW), row(4));
        assert!(!strip.compact());
        assert_eq!(strip.dropped(), 0);
        for (item, r) in strip.items() {
            if let Some(key) = item.key {
                assert_eq!(strip.hit(r.cx(), r.cy()), Some(key));
            }
            assert!(r.y >= 0. && r.bottom() <= ROW);
        }
        let (_, copy) = strip.item(200).unwrap();
        assert!((copy.right() - (810. - PAD)).abs() < 0.01);
        // The caption is not a target.
        let caption = strip.items().find(|(i, _)| i.key.is_none()).unwrap().1;
        assert_eq!(strip.hit(caption.cx(), caption.cy()), None);
        // Items never overlap.
        let rects: Vec<Rect> = strip.items().map(|(_, r)| r).collect();
        for pair in rects.windows(2) {
            assert!(pair[0].right() <= pair[1].x + 0.01);
        }
    }

    #[test]
    fn a_narrow_row_drops_labels_then_left_groups_but_keeps_the_right() {
        let wide = Strip::layout(Rect::new(0., 0., 1000., ROW), row(10));
        let full = wide.item(200).unwrap().1.w;
        let narrow = Strip::layout(Rect::new(0., 0., 480., ROW), row(10));
        assert!(narrow.compact());
        assert_eq!(narrow.dropped(), 0);
        assert_eq!(narrow.item(200).unwrap().1.w, ITEM);
        assert!(full > ITEM);
        let tiny = Strip::layout(Rect::new(0., 0., 400., ROW), row(10));
        assert_eq!(tiny.dropped(), 1);
        assert!(tiny.item(100).is_none());
        assert!(tiny.item(200).is_some());
    }

    #[test]
    fn a_caption_alone_takes_no_room_once_the_row_is_compact() {
        let mut r = row(10);
        r.left
            .insert(0, Group::new(vec![Item::caption("Rectangle")]));
        let strip = Strip::layout(Rect::new(0., 0., 480., ROW), r);
        assert!(strip.compact());
        assert_eq!(strip.dropped(), 0);
        // No divider stands before the first item, and the right side stays in the row.
        let first = strip.items().next().unwrap().1;
        assert!(strip.dividers.iter().all(|d| d.x > first.x));
        assert!(strip.item(200).unwrap().1.right() <= 480. - PAD + 0.01);
    }

    #[test]
    fn a_row_too_narrow_once_compact_shrinks_items_before_it_drops_a_group() {
        // Ten icons, two weights and Copy: 464 px compact, 404 px tight.
        let tight = Strip::layout(Rect::new(0., 0., 460., ROW), row(10));
        assert_eq!(tight.dropped(), 0);
        assert_eq!(tight.item(0).unwrap().1.w, TIGHT_ITEM);
        assert_eq!(tight.item(200).unwrap().1.w, TIGHT_ITEM);
        assert!(tight.item(200).unwrap().1.right() <= 460. - PAD + 0.01);
    }

    #[test]
    fn a_kept_group_outlasts_the_groups_before_it() {
        let mut r = row(10);
        r.left[1] = r.left[1].clone().kept();
        let tiny = Strip::layout(Rect::new(0., 0., 400., ROW), r);
        assert_eq!(tiny.dropped(), 1);
        assert!(tiny.item(0).is_none());
        assert!(tiny.item(100).is_some());
    }

    #[test]
    fn a_disabled_item_is_never_hit() {
        let mut r = row(2);
        r.left[0].items[1] = Item::icon(1, crate::icons::LINE, "Line").enabled(false);
        let strip = Strip::layout(Rect::new(0., 0., 800., ROW), r);
        let (_, at) = strip.item(1).unwrap();
        assert_eq!(strip.hit(at.cx(), at.cy()), None);
    }
}
