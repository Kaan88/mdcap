//! What only the library page draws: rings, the programs' colours and sizes in words. The rest
//! is the window's (`parts.rs`, `look.rs`).

use std::collections::HashMap;

use mdshared_ui::gfx::{Painter, Rect, Rgb, rgb};

/// A ring round a rounded rectangle, `width` wide, its middle on the edge of `r`.
pub fn ring(p: &mut Painter, r: Rect, radius: f32, width: f32, c: Rgb) {
    // One dash longer than any tile's outline: a solid line.
    p.frame_dashed(r, radius, width, 1.0e5, 0.0, c);
}

/// Twelve hues a person tells apart at 12 px, all of about the same weight.
const PROGRAMS: [u32; 12] = [
    0x4B57C9, 0x3D8BEB, 0x5B6270, 0x1F7A4D, 0xA2468C, 0xD9822B, 0xC4453F, 0x7A54C7, 0x2F9E8F,
    0x8A6A3B, 0xE07A9B, 0x7C9A2E,
];

/// A colour for each program, from its name, so that it keeps it from day to day. Two that
/// would share one get different ones while there are colours left.
pub fn program_colours<'a>(names: impl IntoIterator<Item = &'a str>) -> HashMap<String, Rgb> {
    let mut names: Vec<&str> = names.into_iter().collect();
    // In the order of the names and not of the counts, which change with every capture.
    names.sort_unstable();
    let mut taken = [false; PROGRAMS.len()];
    let mut out = HashMap::with_capacity(names.len());
    for name in names {
        let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x100_0000_01b3)
        });
        let first = ((hash >> 32) % PROGRAMS.len() as u64) as usize;
        let free = (0..PROGRAMS.len())
            .map(|k| (first + k) % PROGRAMS.len())
            .find(|&at| !taken[at])
            .unwrap_or(first);
        taken[free] = true;
        out.insert(name.to_owned(), rgb(PROGRAMS[free]));
    }
    out
}

/// "6.2 GB", as Windows counts.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_have_colours_of_their_own_while_there_are_enough() {
        let names: Vec<String> = (0..12).map(|n| format!("Program {n}")).collect();
        let colours = program_colours(names.iter().map(String::as_str));
        let mut seen: Vec<_> = colours.values().collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 12);
        // The order they come in does not matter, and there may be more than colours.
        let back = program_colours(names.iter().rev().map(String::as_str));
        assert_eq!(colours, back);
        let many: Vec<String> = (0..40).map(|n| format!("P{n}")).collect();
        assert_eq!(program_colours(many.iter().map(String::as_str)).len(), 40);
    }

    #[test]
    fn sizes_read_as_windows_writes_them() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1_023, "1.0 KB"),
            (6_657_199_309, "6.2 GB"),
            (880_803_840, "840 MB"),
        ] {
            assert_eq!(size_text(bytes), text);
        }
    }
}
