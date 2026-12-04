//! The bytes of the Windows clipboard formats mdcap hands out: a picture (the registered `PNG`
//! format, `CF_DIBV5` and `CF_DIB`), a file list (`CF_HDROP` with `Preferred DropEffect`), plain
//! text (`CF_UNICODETEXT`) and the Markdown link of a saved capture.
//!
//! Every function here is a pure function of a picture or a path: it builds a `Vec<u8>` that the
//! caller can put on the clipboard as is. The one exception is a file list, which comes back as a
//! `Result` because a list with no paths, an empty path or a NUL inside a name would read as
//! something shorter than it is ([`HdropError`]). Nothing in this crate calls the system, so the
//! layouts, the CRCs, the terminators and the URL encoding are all tested on any machine. Opening
//! the clipboard with retries, setting the formats and checking the sequence number belongs to the
//! thin system edge that comes later; there is no handle, no window and no thread in here.
//!
//! The picture type is [`Pixels`]: 8-bit RGBA with straight (not premultiplied) alpha, rows from
//! the top. Each format module says which bytes it writes and why, and what it refuses: the PNG
//! writer stores the image uncompressed for now (a compressing writer replaces it behind the same
//! signature), and the DIB writers never pad rows because 32-bit rows are already aligned.
//!
//! Deliberately not here: reading any format back outside the tests, colour management (the
//! caller hands over sRGB bytes), HDR pictures (the caller converts first, as the design says),
//! and any decision about which formats to offer together (see [`Formats`] for that list).

#![forbid(unsafe_code)]

pub mod dib;
pub mod drag;
pub mod formats;
pub mod link;
pub mod pixels;
pub mod png;
pub mod text;

pub use dib::{dib, dibv5, dibv5_premultiplied};
pub use drag::{HdropError, hdrop, preferred_drop_effect_copy};
pub use formats::{FormatId, Formats};
pub use link::{file_url, markdown_image_link};
pub use pixels::Pixels;
pub use png::png;
pub use text::unicode_text;
