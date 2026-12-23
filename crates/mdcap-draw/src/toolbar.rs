//! What the [`dock`](crate::dock) is made of: items, which are icons, colours, line weights, words
//! and push buttons with a key and a tip. The caller builds them from its own state, keeps the
//! pointer and maps a key back to what the item does.
//!
//! [`Strip`] is a line of push buttons at the right edge of a card. Its layout needs no painter,
//! so a hit test and the picture always agree.

use mdshared_ui::controls::{button, icon_button};
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::theme::Palette;

/// The side of an icon.
const ITEM: f32 = 32.;
const SPACE: f32 = 2.;
const PAD: f32 = 4.;
/// What a letter of a label is taken to need.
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

/// One item. `key` is the caller's name for it; a caption has none.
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
}

/// Icons and push buttons laid out in a line that ends at the right edge.
#[derive(Clone, Debug)]
pub struct Strip<K> {
    items: Vec<(Item<K>, Rect)>,
}

/// An item's width in a strip; nothing else than icons and push buttons has one.
fn width<K>(item: &Item<K>) -> f32 {
    match &item.art {
        Art::Icon(_) => ITEM,
        Art::Button { icon, label, .. } => {
            let icon = if icon.is_some() { 22. } else { 0. };
            label.chars().count() as f32 * CHAR + 26. + icon
        }
        _ => 0.,
    }
}

impl<K: Copy + PartialEq> Strip<K> {
    /// Lays the items out in `rect`, centred on its middle.
    pub fn layout(rect: Rect, items: Vec<Item<K>>) -> Self {
        let h = ITEM.min(rect.h - 4.).max(0.);
        let wide =
            items.iter().map(width).sum::<f32>() + SPACE * items.len().saturating_sub(1) as f32;
        let mut x = (rect.right() - PAD - wide).max(rect.x + PAD);
        let items = items
            .into_iter()
            .map(|item| {
                let r = Rect::new(x, rect.cy() - h / 2., width(&item), h);
                x = r.right() + SPACE;
                (item, r)
            })
            .collect();
        Self { items }
    }

    /// The usable item at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<K> {
        self.items
            .iter()
            .find(|(item, r)| item.enabled && r.contains(x, y))
            .and_then(|(item, _)| item.key)
    }

    /// The item named `key` and where it is.
    pub fn item(&self, key: K) -> Option<(&Item<K>, Rect)> {
        self.items
            .iter()
            .find(|(item, _)| item.key == Some(key))
            .map(|(item, r)| (item, *r))
    }

    /// Every item, in order.
    pub fn items(&self) -> impl Iterator<Item = (&Item<K>, Rect)> {
        self.items.iter().map(|(item, r)| (item, *r))
    }

    /// Draws the items over the caller's background. `hover` is the one under the pointer.
    pub fn draw(&self, p: &mut Painter, pal: &Palette, hover: Option<K>) {
        for (item, r) in &self.items {
            let look = button::Look {
                hovered: item.enabled && item.key.is_some() && item.key == hover,
                disabled: !item.enabled,
                ..Default::default()
            };
            match &item.art {
                Art::Icon(icon) => icon_button::draw(p, pal, *r, icon, look),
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
                    button::draw_with_icon(p, pal, *r, *icon, label, kind, look);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_hit_where_they_are_drawn_and_end_at_the_right_edge() {
        let strip = Strip::layout(
            Rect::new(10., 0., 280., 38.),
            vec![
                Item::button(0, Some(mdshared_ui::glyph::COPY), "Copy", false, ""),
                Item::button(1, None, "Open", false, "").enabled(false),
                Item::icon(2, mdshared_ui::glyph::CLOSE, "Close"),
            ],
        );
        let at = |key| strip.item(key).unwrap().1;
        for key in [0, 2] {
            assert_eq!(strip.hit(at(key).cx(), at(key).cy()), Some(key));
        }
        assert_eq!(strip.hit(at(1).cx(), at(1).cy()), None, "it is disabled");
        assert!((at(2).right() - (290. - PAD)).abs() < 0.01);
        for (left, right) in [(0, 1), (1, 2)] {
            assert!(at(left).right() <= at(right).x);
        }
        assert!(at(0).x > 10. && at(0).y >= 0. && at(0).bottom() <= 38.);
    }
}
