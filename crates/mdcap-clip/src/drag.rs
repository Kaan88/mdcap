//! The clipboard formats of a file drag: `CF_HDROP`, the list of file names a program pastes as an
//! attachment or a copy of the file, and `Preferred DropEffect`, the four bytes that say what a
//! drop should do with them.
//!
//! `CF_HDROP` is a `DROPFILES` header followed by the names themselves. The header says where the
//! names begin (always 20, the size of the header), where the drag happened (no point: this list
//! comes from a copy command, not from a drag in progress) and that the names are UTF-16, which is
//! what makes them work for every path Windows allows, spaces and characters beyond ASCII
//! included. The list ends with one more zero after the last name's own terminator.
//!
//! The names are the list's only structure, so three things would break it and are refused rather
//! than quietly dropped: a list with no paths at all, a path that is empty (it would read as the
//! end of the list), and a path holding a NUL character (it would cut that name in half). Each
//! error says which path, counted from zero, so the caller can name it.
//!
//! `Preferred DropEffect` is a registered format whose contents are one `DWORD` read as a mask:
//! 1 is copy, 2 is move, 4 is link. Explorer and the shell honour it; programs that do not know it
//! offer the same menu they would for any file paste.
//!
//! Deliberately not here: the shell's own drag-and-drop object (`IDataObject`), a point in the
//! header, move and link effects (mdcap only ever copies), and quoting or shortening of long
//! paths, which the format does not ask for.

use std::fmt;

/// The size of a `DROPFILES` header in bytes.
pub const DROPFILES_LEN: usize = 20;

/// `DROPEFFECT_COPY`: the files are to be copied, which is the only thing mdcap's "copy as file"
/// asks for.
const DROPEFFECT_COPY: u32 = 1;

/// Why a file list cannot be written: the few shapes of input that would make the names ambiguous
/// to whoever pastes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdropError {
    /// No paths were given: a file list with nothing in it is not a copy of anything.
    NoPaths,
    /// The path at this index (counted from zero) is empty, which the format reads as the end of
    /// the list.
    EmptyPath {
        /// Which path, counted from zero in the order given.
        index: usize,
    },
    /// The path at this index holds a NUL character, which would end that name early.
    NulInPath {
        /// Which path, counted from zero in the order given.
        index: usize,
    },
}

impl fmt::Display for HdropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPaths => write!(f, "the file list has no paths"),
            Self::EmptyPath { index } => write!(f, "path {index} is empty"),
            Self::NulInPath { index } => write!(f, "path {index} contains a NUL character"),
        }
    }
}

impl std::error::Error for HdropError {}

/// The `CF_HDROP` bytes for `paths`, in the order given: a `DROPFILES` header that says the names
/// start at byte 20 and are UTF-16, each path as UTF-16LE with a terminating zero, and one more
/// zero at the very end.
///
/// `Err` for a list with no paths, for an empty path and for a path with a NUL in it — see
/// [`HdropError`]; each of those would make the list read as something shorter than it is, so none
/// is skipped silently.
pub fn hdrop(paths: &[&str]) -> Result<Vec<u8>, HdropError> {
    if paths.is_empty() {
        return Err(HdropError::NoPaths);
    }
    for (index, path) in paths.iter().enumerate() {
        if path.is_empty() {
            return Err(HdropError::EmptyPath { index });
        }
        if path.contains('\0') {
            return Err(HdropError::NulInPath { index });
        }
    }
    let mut out = Vec::with_capacity(
        DROPFILES_LEN
            + paths
                .iter()
                .map(|p| p.encode_utf16().count() * 2 + 2)
                .sum::<usize>()
            + 2,
    );
    out.extend_from_slice(&(DROPFILES_LEN as u32).to_le_bytes()); // pFiles: the names start here
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC: not a non-client drop
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide: UTF-16 names
    for path in paths {
        for unit in path.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

/// The `Preferred DropEffect` bytes for a copy: the 32-bit little-endian value 1.
pub fn preferred_drop_effect_copy() -> Vec<u8> {
    DROPEFFECT_COPY.to_le_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    /// The names in a `CF_HDROP`, read back the way the shell reads them.
    fn names(bytes: &[u8]) -> Vec<String> {
        let start = word(bytes, 0) as usize;
        assert_eq!(word(bytes, 16), 1, "fWide");
        let mut units = Vec::new();
        let mut at = start;
        loop {
            let unit = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
            at += 2;
            if unit == 0 {
                break;
            }
            units.push(unit);
        }
        vec![String::from_utf16(&units).unwrap()]
    }

    #[test]
    fn the_header_says_the_names_start_at_20_and_are_utf16() {
        let bytes = hdrop(&["C:\\a.png"]).unwrap();
        assert_eq!(word(&bytes, 0), 20, "pFiles");
        assert_eq!(word(&bytes, 4), 0, "pt.x");
        assert_eq!(word(&bytes, 8), 0, "pt.y");
        assert_eq!(word(&bytes, 12), 0, "fNC");
        assert_eq!(word(&bytes, 16), 1, "fWide");
        // Eight characters, a terminator, and the last zero: 20 + 18 + 2.
        assert_eq!(bytes.len(), DROPFILES_LEN + 8 * 2 + 2 + 2);
        assert_eq!(
            &bytes[DROPFILES_LEN..DROPFILES_LEN + 4],
            &[b'C', 0, b':', 0]
        );
        assert_eq!(
            &bytes[bytes.len() - 4..],
            &[0, 0, 0, 0],
            "two zeros at the end"
        );
    }

    #[test]
    fn a_path_with_spaces_and_characters_beyond_ascii_comes_back_the_same() {
        let path = "C:\\Belgeler\\türkçe dosya.png";
        let bytes = hdrop(&[path]).unwrap();
        assert_eq!(names(&bytes), [path.to_string()]);
        // The name is UTF-16LE: the Turkish characters take two bytes each.
        let units: Vec<u16> = path.encode_utf16().collect();
        for (i, unit) in units.iter().enumerate() {
            let at = DROPFILES_LEN + i * 2;
            assert_eq!(u16::from_le_bytes([bytes[at], bytes[at + 1]]), *unit);
        }
    }

    #[test]
    fn two_paths_are_two_names_each_with_its_own_terminator() {
        let bytes = hdrop(&["C:\\one.txt", "C:\\iki iki.txt"]).unwrap();
        assert_eq!(
            bytes.len(),
            DROPFILES_LEN + (10 + 1) * 2 + (14 + 1) * 2 + 2,
            "each name and its terminator, then the last zero"
        );
        // Read them both back, splitting on the zeros.
        let start = DROPFILES_LEN;
        let mut parts = Vec::new();
        let mut units = Vec::new();
        let mut at = start;
        while at < bytes.len() {
            let unit = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
            at += 2;
            if unit == 0 {
                parts.push(String::from_utf16(&units).unwrap());
                units.clear();
            } else {
                units.push(unit);
            }
        }
        assert_eq!(
            parts,
            ["C:\\one.txt", "C:\\iki iki.txt", ""],
            "the last zero ends an empty name"
        );
    }

    #[test]
    fn a_character_outside_the_basic_plane_is_two_utf16_units() {
        let path = "C:\\\u{1F600}.png";
        let bytes = hdrop(&[path]).unwrap();
        assert_eq!(bytes.len(), DROPFILES_LEN + (3 + 2 + 4) * 2 + 2 + 2);
        assert_eq!(names(&bytes), [path.to_string()]);
        // The emoji is a surrogate pair: 0xD83D then 0xDE00, little-endian.
        let at = DROPFILES_LEN + 3 * 2;
        assert_eq!(&bytes[at..at + 4], &[0x3D, 0xD8, 0x00, 0xDE]);
    }

    #[test]
    fn a_list_with_no_paths_is_refused_rather_than_written_as_an_empty_one() {
        assert_eq!(hdrop(&[]), Err(HdropError::NoPaths));
        assert_eq!(
            HdropError::NoPaths.to_string(),
            "the file list has no paths",
            "the error says what to tell the user"
        );
    }

    #[test]
    fn an_empty_path_is_refused_and_says_which() {
        assert_eq!(
            hdrop(&["C:\\a.png", ""]),
            Err(HdropError::EmptyPath { index: 1 })
        );
        assert_eq!(
            hdrop(&["", "C:\\a.png"]),
            Err(HdropError::EmptyPath { index: 0 })
        );
        assert_eq!(
            HdropError::EmptyPath { index: 3 }.to_string(),
            "path 3 is empty"
        );
    }

    #[test]
    fn a_path_with_a_nul_is_refused_and_says_which() {
        assert_eq!(
            hdrop(&["C:\\a.png", "C:\\b\u{0}.png"]),
            Err(HdropError::NulInPath { index: 1 }),
            "a NUL would end the name early"
        );
        assert_eq!(
            HdropError::NulInPath { index: 2 }.to_string(),
            "path 2 contains a NUL character"
        );
        // A good list next to a bad one is still refused: nothing is skipped silently.
        assert!(hdrop(&["C:\\ok.png", "C:\\bad\u{0}.png", "C:\\also ok.png"]).is_err());
    }

    #[test]
    fn the_drop_effect_is_a_four_byte_copy() {
        assert_eq!(preferred_drop_effect_copy(), [1, 0, 0, 0]);
        assert_eq!(preferred_drop_effect_copy().len(), 4);
    }
}
