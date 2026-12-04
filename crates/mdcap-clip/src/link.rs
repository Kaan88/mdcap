//! Turning a saved capture's path into a Markdown image link, and a Windows path into a `file:///`
//! URL.
//!
//! The link is what "copy Markdown link" puts on the clipboard, for a bug report or a note:
//! `![alt](file:///C:/Users/me/Pictures/Screenshots/a%20capture.png)`. A `file:` URL is the only
//! shape of address that opens in Explorer, a browser and every Markdown viewer from the same
//! clipboard text, so the path is converted rather than quoted as a plain path.
//!
//! The conversion follows RFC 3986's "unreserved" set: the letters, the digits and `-`, `.`, `_`
//! and `~` are kept, and so are `/` and `:` because they carry the path's structure and the drive
//! letter. Everything else is percent-encoded a byte at a time over the path's UTF-8, with upper
//! case digits, so a space is `%20`, a `#` is `%23` and a `%` that was already in the name becomes
//! `%25` instead of starting an escape of its own. A backslash becomes a forward slash; that also
//! means a UNC path (`\\server\share\x.png`) comes out as `file://server/share/x.png`, with the
//! server as the authority, which is the form Windows and the browsers accept.
//!
//! The alt text is escaped for a link's label: `[`, `]` and `\` get a backslash, so a name with a
//! bracket in it does not end the label early.
//!
//! Windows' *extended-length* prefixes are understood: `\\?\C:\a.png` is the ordinary path
//! `C:\a.png` and gives `file:///C:/a.png`, and `\\?\UNC\server\share\x.png` is the UNC path
//! `\\server\share\x.png` and gives `file://server/share/x.png`, with `UNC` matched in any case.
//! Device paths (`\\.\C:\a.png`, `\\?\Volume{...}\`) are **not** expected: they are passed through
//! the ordinary rule with nothing removed, which gives `file://./C:/a.png` for the first of them,
//! and a caller that has one should say so rather than rely on this.
//!
//! Deliberately not here: checking that the file exists (this module has no system calls), the
//! angle-bracket form of a destination (nothing in the URL needs it, since no space or bracket
//! survives the encoding), Markdown escaping inside the alt text beyond those three characters,
//! and titles or reference-style links.

/// The percent-encoding alphabet, upper case as RFC 3986 prefers.
const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// The Markdown image link for a saved file: `![alt](url)` with the URL made by [`file_url`].
///
/// An empty path gives `file:///`, which addresses the file system root and is what a caller that
/// has no path yet gets; an empty alt text gives `![](...)`, which is the form the design writes.
pub fn markdown_image_link(path: &str, alt: &str) -> String {
    let mut out = String::with_capacity(alt.len() + path.len() + 16);
    out.push_str("![");
    for character in alt.chars() {
        if matches!(character, '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(character);
    }
    out.push_str("](");
    out.push_str(&file_url(path));
    out.push(')');
    out
}

/// The `file:///` URL for a Windows path: the folders separated by `/`, the drive letter and its
/// colon kept, and every other byte percent-encoded.
///
/// A path in the extended-length form loses its `\\?\` prefix, and `\\?\UNC\` (in any case) is
/// read as a UNC path. A path that starts with two separators is a UNC path and becomes
/// `file://server/share/...`; one that starts with a single separator is taken from the root of
/// its drive and becomes `file:///folder/...`, its own separator serving as the third slash; any
/// other path becomes `file:///` followed by the path. A relative path is not turned into anything
/// better than `file:///relative/path`, since the absolute form is not knowable here. A device path
/// (`\\.\...`) is not recognised and goes through the UNC rule with nothing removed.
pub fn file_url(path: &str) -> String {
    let slashed = path.replace('\\', "/");
    let mut out = String::with_capacity(slashed.len() + 8);
    out.push_str("file:");

    // Three shapes need different numbers of slashes before the path itself.
    let mut rest = slashed.as_str();
    let mut from_server = false;
    if let Some(extended) = rest.strip_prefix("//?/") {
        // The extended-length form: `\\?\C:\...` is a plain path, `\\?\UNC\server\...` is UNC.
        if let Some(server_path) = strip_prefix_ignore_case(extended, "unc/") {
            rest = server_path;
            from_server = true;
        } else {
            rest = extended;
        }
    } else if let Some(server_path) = rest.strip_prefix("//") {
        rest = server_path;
        from_server = true;
    }
    if from_server || rest.starts_with('/') {
        // The server path, or the path's own separator, is the third slash.
        out.push_str("//");
    } else {
        out.push_str("///");
    }
    for byte in rest.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}

/// `text` without its first `prefix` characters, compared without regard to ASCII case: `None`
/// when it does not start with that prefix or is shorter than it.
fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        text.get(prefix.len()..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ordinary_path_becomes_a_file_url_with_forward_slashes() {
        assert_eq!(
            file_url("C:\\Users\\me\\Pictures\\shot.png"),
            "file:///C:/Users/me/Pictures/shot.png"
        );
        assert_eq!(
            file_url("C:/already/slashed.png"),
            "file:///C:/already/slashed.png"
        );
    }

    #[test]
    fn spaces_and_the_characters_that_mean_something_are_percent_encoded() {
        assert_eq!(
            file_url("C:\\a b\\My File #1 %20.png"),
            "file:///C:/a%20b/My%20File%20%231%20%2520.png"
        );
        // A percent already in the name is escaped rather than left to start an escape.
        assert_eq!(file_url("C:\\100%.png"), "file:///C:/100%25.png");
        // Brackets and the other reserved characters go too, so a Markdown label cannot break.
        assert_eq!(
            file_url("C:\\a(1)[2].png"),
            "file:///C:/a%281%29%5B2%5D.png"
        );
    }

    #[test]
    fn the_unreserved_characters_and_the_path_structure_are_kept() {
        assert_eq!(
            file_url("C:\\a-b_c.d~e\\0\\Z.png"),
            "file:///C:/a-b_c.d~e/0/Z.png"
        );
    }

    #[test]
    fn characters_beyond_ascii_are_encoded_a_byte_of_utf8_at_a_time() {
        // "ş" is C5 9F in UTF-8 and "ğ" is C4 9F; both are two escapes.
        assert_eq!(
            file_url("C:\\resim\\şeğer.png"),
            "file:///C:/resim/%C5%9Fe%C4%9Fer.png"
        );
        assert_eq!(
            file_url("C:\\resim\\\u{1F600}.png"),
            "file:///C:/resim/%F0%9F%98%80.png"
        );
    }

    #[test]
    fn a_unc_path_puts_the_server_in_the_authority() {
        assert_eq!(
            file_url("\\\\server\\share\\x.png"),
            "file://server/share/x.png"
        );
        assert_eq!(
            file_url("\\\\server\\share\\My File.png"),
            "file://server/share/My%20File.png"
        );
        // A single leading separator is a path from the root of the current drive, not a server,
        // and its own slash is the third one of the address.
        assert_eq!(file_url("\\folder\\x.png"), "file:///folder/x.png");
    }

    #[test]
    fn an_extended_length_path_loses_its_prefix() {
        assert_eq!(file_url("\\\\?\\C:\\a.png"), "file:///C:/a.png");
        assert_eq!(file_url("\\\\?\\C:\\a b\\x.png"), "file:///C:/a%20b/x.png");
        // `\\?\UNC\` is a UNC path with the server in the authority, the word in any case.
        assert_eq!(
            file_url("\\\\?\\UNC\\server\\share\\x.png"),
            "file://server/share/x.png"
        );
        assert_eq!(
            file_url("\\\\?\\unc\\server\\share\\My File.png"),
            "file://server/share/My%20File.png"
        );
        assert_eq!(
            file_url("\\\\?\\UnC\\server\\share\\x.png"),
            "file://server/share/x.png"
        );
        // An extended prefix with nothing after it is the root.
        assert_eq!(file_url("\\\\?\\"), "file:///");
    }

    #[test]
    fn a_device_path_is_not_recognised_and_goes_through_the_unc_rule() {
        // Not a path mdcap makes, and the design does not expect one: nothing is removed, so the
        // server slot holds a full stop, exactly as the ordinary rule gives.
        assert_eq!(file_url("\\\\.\\C:\\a.png"), "file://./C:/a.png");
    }

    #[test]
    fn an_empty_path_is_the_file_system_root() {
        assert_eq!(file_url(""), "file:///");
        assert_eq!(file_url("\\"), "file:///");
        assert_eq!(file_url("/"), "file:///");
    }

    #[test]
    fn the_link_is_the_label_and_the_url_in_brackets() {
        assert_eq!(
            markdown_image_link("C:\\shot.png", "shot"),
            "![shot](file:///C:/shot.png)"
        );
        assert_eq!(
            markdown_image_link("C:\\a b\\shot.png", ""),
            "![](file:///C:/a%20b/shot.png)"
        );
    }

    #[test]
    fn a_label_escapes_the_three_characters_that_would_end_it() {
        assert_eq!(
            markdown_image_link("C:\\x.png", "a[b]c\\d"),
            "![a\\[b\\]c\\\\d](file:///C:/x.png)"
        );
        // Ordinary punctuation in a label is untouched.
        assert_eq!(
            markdown_image_link("C:\\x.png", "one (two): three!"),
            "![one (two): three!](file:///C:/x.png)"
        );
    }
}
