//! Size and aspect presets: their one-line text for the Settings page, finding one by its name
//! or digit, and where one lies while it follows the pointer.
//!
//! A size is in device pixels, like every size mdcap shows and takes: a preset gives the same
//! picture on every display, whatever its scale. An aspect ratio has no size of its own. It
//! follows the pointer at half the size of the largest frame of that shape the display holds.

use crate::{
    geom::{Pt, Rect},
    settings::Preset,
};

/// How many presets have a key on the overlay, `1` to `9`, in the order of the list.
pub const DIGITS: usize = 9;

/// The longest name, in characters.
const NAME: usize = 40;

/// Characters a name cannot have: the first three end a field or a line of the key table, and
/// the semicolon ends an entry of the list.
const RESERVED: [char; 4] = [',', '#', '=', ';'];

impl Preset {
    /// The preset's measure as a person reads it: `1280 × 720` or `16:9`.
    pub fn measure(&self) -> String {
        if self.aspect_ratio {
            format!("{}:{}", self.width, self.height)
        } else {
            format!("{} × {}", self.width, self.height)
        }
    }

    /// The preset's shape, when it is an aspect ratio.
    pub fn aspect(&self) -> Option<(u32, u32)> {
        (self.aspect_ratio && self.width != 0 && self.height != 0)
            .then_some((self.width, self.height))
    }

    /// The frame round the pointer on `display`, moved inside it at the edges. `None` when a
    /// size is larger than the display: it is not cut or scaled to fit, because the result
    /// would not be the size that was asked for.
    pub fn frame(&self, pointer: Pt, display: Rect) -> Option<Rect> {
        let (w, h) = match self.aspect() {
            Some(aspect) => half_of_largest(aspect, display),
            None => (
                i32::try_from(self.width).ok()?,
                i32::try_from(self.height).ok()?,
            ),
        };
        if w <= 0 || h <= 0 || w > display.w || h > display.h {
            return None;
        }
        Some(
            Rect::new(
                pointer.x.saturating_sub(w / 2),
                pointer.y.saturating_sub(h / 2),
                w,
                h,
            )
            .clamp_into(display),
        )
    }
}

fn half_of_largest((aw, ah): (u32, u32), display: Rect) -> (i32, i32) {
    let (aw, ah) = (i64::from(aw), i64::from(ah));
    let (dw, dh) = (i64::from(display.w.max(0)), i64::from(display.h.max(0)));
    let w = dw.min(dh * aw / ah);
    let h = (w * ah + aw / 2) / aw;
    let half = |side: i64, most: i64| (side.min(most) / 2).max(1) as i32;
    (half(w, dw), half(h, dh))
}

/// The preset a digit key picks.
pub fn by_digit(presets: &[Preset], digit: char) -> Option<&Preset> {
    let place = digit.to_digit(10).filter(|n| *n != 0)?;
    presets.get(place as usize - 1)
}

/// The preset with this name, by its exact spelling or else ignoring case.
pub fn by_name<'a>(presets: &'a [Preset], name: &str) -> Option<&'a Preset> {
    let name = name.trim();
    presets.iter().find(|p| p.name == name).or_else(|| {
        let wanted = name.to_lowercase();
        presets.iter().find(|p| p.name.to_lowercase() == wanted)
    })
}

/// The list as one line: `Banner 1200x630; Wide 16:9`.
pub fn list_text(presets: &[Preset]) -> String {
    presets
        .iter()
        .map(|p| {
            let by = if p.aspect_ratio { ':' } else { 'x' };
            let measure = format!("{}{by}{}", p.width, p.height);
            if p.name == measure {
                measure
            } else {
                format!("{} {measure}", p.name)
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Reads the line [`list_text`] writes. Each entry is a name and then a size (`1200x630`) or an
/// aspect ratio (`16:9`); an entry without a name is called by its measure. An empty line is an
/// empty list. The error says which entry is wrong and why.
pub fn parse_list(text: &str) -> Result<Vec<Preset>, String> {
    let mut presets: Vec<Preset> = Vec::new();
    for entry in text.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let preset = parse_entry(entry)?;
        if by_name(&presets, &preset.name).is_some() {
            return Err(format!("Two presets are called \"{}\".", preset.name));
        }
        if presets.len() == DIGITS {
            return Err(format!(
                "There can be {DIGITS} presets, one for each key from 1 to 9."
            ));
        }
        presets.push(preset);
    }
    Ok(presets)
}

fn parse_entry(entry: &str) -> Result<Preset, String> {
    let (name, measure) = match entry.rsplit_once(char::is_whitespace) {
        Some((name, measure)) => (name.trim(), measure),
        None => (entry, entry),
    };
    let sides = |by: &[char]| {
        let (w, h) = measure.split_once(by)?;
        Some((side(w)?, side(h)?))
    };
    let (width, height, aspect_ratio) = match (sides(&['x', 'X', '×']), sides(&[':'])) {
        (Some((w, h)), _) => (w, h, false),
        (None, Some((w, h))) => (w, h, true),
        (None, None) => {
            return Err(format!(
                "\"{entry}\" needs a size such as 1280x720 or a ratio such as 16:9 at its end."
            ));
        }
    };
    if name.chars().count() > NAME {
        return Err(format!("\"{name}\" is longer than {NAME} characters."));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| RESERVED.contains(c) || c.is_control())
    {
        return Err(format!("A preset name cannot contain {bad:?}."));
    }
    Ok(Preset {
        name: name.into(),
        width,
        height,
        aspect_ratio,
    })
}

/// One side of a measure, from 1 to 65535 as a typed size takes it.
fn side(text: &str) -> Option<u32> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())?
        .filter(|side| (1..=65535).contains(side))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Rect = Rect::new(-1920, 0, 1920, 1080);

    fn size(name: &str, width: u32, height: u32) -> Preset {
        Preset {
            name: name.into(),
            width,
            height,
            aspect_ratio: false,
        }
    }

    fn ratio(name: &str, width: u32, height: u32) -> Preset {
        Preset {
            aspect_ratio: true,
            ..size(name, width, height)
        }
    }

    #[test]
    fn the_line_reads_back_as_the_list() {
        let list =
            parse_list(" Banner 1200x630;Wide 16:9 ; 800×600;; Blog post  1000X500 ").unwrap();
        assert_eq!(
            list,
            [
                size("Banner", 1200, 630),
                ratio("Wide", 16, 9),
                size("800×600", 800, 600),
                size("Blog post", 1000, 500),
            ]
        );
        let line = "Banner 1200x630; Wide 16:9; 4:3";
        assert_eq!(list_text(&parse_list(line).unwrap()), line);
        assert_eq!(parse_list("  "), Ok(Vec::new()));
        assert_eq!(list_text(&[]), "");
    }

    #[test]
    fn a_bad_entry_is_named_with_its_reason() {
        for (line, why) in [
            ("Banner", "needs a size"),
            ("Banner 1200", "needs a size"),
            ("Banner 0x630", "needs a size"),
            ("Banner 70000x630", "needs a size"),
            ("Banner 16:9:2", "needs a size"),
            ("A,B 10x10", "cannot contain ','"),
            ("A#B 10x10", "cannot contain '#'"),
            ("A=B 10x10", "cannot contain '='"),
            ("A 10x10; a 20x20", "Two presets"),
            ("1x1;2x2;3x3;4x4;5x5;6x6;7x7;8x8;9x9;10x10", "9 presets"),
        ] {
            let reason = parse_list(line).unwrap_err();
            assert!(reason.contains(why), "{line}: {reason}");
        }
        assert!(parse_list(&format!("{} 10x10", "n".repeat(41))).is_err());
    }

    #[test]
    fn digits_follow_the_order_and_names_ignore_case_after_the_exact_one() {
        let list = [size("wide", 1, 1), size("Wide", 2, 2), size("Tall", 3, 3)];
        assert_eq!(by_digit(&list, '1'), Some(&list[0]));
        assert_eq!(by_digit(&list, '3'), Some(&list[2]));
        for none in ['0', '4', '9', 'x'] {
            assert_eq!(by_digit(&list, none), None);
        }
        assert_eq!(by_name(&list, "Wide"), Some(&list[1]));
        assert_eq!(by_name(&list, " TALL "), Some(&list[2]));
        assert_eq!(by_name(&list, "gone"), None);
    }

    #[test]
    fn a_size_follows_the_pointer_and_stays_on_its_display() {
        let preset = size("Banner", 1200, 630);
        assert_eq!(
            preset.frame(Pt::new(-960, 540), DISPLAY),
            Some(Rect::new(-1560, 225, 1200, 630))
        );
        assert_eq!(
            preset.frame(Pt::new(-1, 1079), DISPLAY),
            Some(Rect::new(-1200, 450, 1200, 630))
        );
        assert_eq!(
            size("Whole", 1920, 1080).frame(Pt::new(-5, 5), DISPLAY),
            Some(DISPLAY)
        );
    }

    #[test]
    fn a_size_larger_than_the_display_is_refused_and_not_cut() {
        for (w, h) in [(1921, 10), (10, 1081), (3840, 2160)] {
            assert_eq!(size("Big", w, h).frame(Pt::new(-9, 9), DISPLAY), None);
        }
    }

    #[test]
    fn a_ratio_is_half_of_the_largest_that_fits() {
        let at = Pt::new(-960, 540);
        let frame = |w, h| ratio("r", w, h).frame(at, DISPLAY).unwrap();
        assert_eq!((frame(16, 9).w, frame(16, 9).h), (960, 540));
        assert_eq!((frame(1, 1).w, frame(1, 1).h), (540, 540));
        assert_eq!((frame(9, 16).w, frame(9, 16).h), (303, 539));
        // A shape thinner than a pixel still has one.
        assert_eq!(frame(65535, 1).h, 1);
        assert_eq!(ratio("r", 16, 9).aspect(), Some((16, 9)));
        assert_eq!(size("s", 16, 9).aspect(), None);
    }

    #[test]
    fn a_measure_reads_as_a_size_or_a_ratio() {
        assert_eq!(size("s", 1280, 720).measure(), "1280 × 720");
        assert_eq!(ratio("r", 16, 9).measure(), "16:9");
    }
}
