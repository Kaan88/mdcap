//! What a screen reader is told of a pin: it never takes the focus, so its window's name has to
//! say what it is and how it goes away.

use mdcap_model::pins::Pin;

/// The name of a pin's window.
pub(super) fn words(title: &str, pin: &Pin) -> String {
    let (w, h) = pin.natural();
    let zoom = match pin.zoom() {
        100 => String::new(),
        zoom => format!(" at {zoom} %"),
    };
    let how = if pin.through {
        "The mouse passes through it. Unlock or close it from the tray, under Pins"
    } else {
        "Esc with the pointer over it closes it, a right click opens its menu"
    };
    format!("mdcap pin: {title}, {w} \u{d7} {h}{zoom}. {how}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::{geom::Pt, geom::Rect, ids::Ids};

    #[test]
    fn a_pin_says_what_it_shows_and_how_it_is_closed() {
        let id = Ids::default().next(1_700_000_000_000);
        let mut pin = Pin::new(1, id, Rect::new(0, 0, 780, 352));
        assert_eq!(
            words("Orders by day", &pin),
            "mdcap pin: Orders by day, 780 \u{d7} 352. Esc with the pointer over it closes it, \
             a right click opens its menu"
        );
        pin.zoom_by(-1, Pt::new(0, 0), 0);
        pin.through = true;
        let words = words("Map", &pin);
        assert!(words.starts_with("mdcap pin: Map, 780 \u{d7} 352 at 90 %. The mouse passes"));
        assert!(words.contains("from the tray"));
    }
}
