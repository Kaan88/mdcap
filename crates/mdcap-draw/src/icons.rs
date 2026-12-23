//! The annotation tools' icons, for `Painter::icon`: SVG path data on the toolkit's 16 by 16
//! grid, stroked as [`mdshared_ui::glyph`]'s are, nothing filled. The toolkit's own glyph is
//! used for the pen; the magnifier has its own so it never reads as zoom in.

pub use mdshared_ui::glyph::EDIT as PEN;

pub const SELECT: &str = "M4 2.5v10l2.7-2.5 1.8 4 1.7-.8-1.8-3.9h3.6z";
pub const CROP: &str = "M4 1.5v10.5h10.5M1.5 4h10.5v10.5";
/// A drop of colour: at 16 px a pipette reads as a second pen.
pub const PICK: &str = "M8 2c2.2 2.8 4.2 5 4.2 7.4a4.2 4.2 0 0 1-8.4 0C3.8 7 5.8 4.8 8 2zM6.2 9.6a1.8 1.8 0 0 0 1.6 1.8";
pub const ARROW: &str = "M3 13L13 3M7 3h6v6";
pub const LINE: &str = "M3 13L13 3";
pub const RECT: &str = "M2.5 3.5h11v9h-11z";
pub const ELLIPSE: &str = "M2 8a6 4.5 0 1 0 12 0a6 4.5 0 1 0-12 0z";
pub const MARKER: &str = "M9.5 2.5l4 4-6 6h-4v-4zM2.5 14.5h11";
pub const TEXT: &str = "M3.5 4.5V3h9v1.5M8 3v10M6 13h4";
pub const STEP: &str = "M2 8a6 6 0 1 0 12 0a6 6 0 1 0-12 0zM7 6.2l1.3-1v5.8";
pub const CALLOUT: &str = "M2.5 3h11a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5H7l-3 2.5V11H2.5a.5 .5 0 0 1-.5-.5v-7a.5 .5 0 0 1 .5-.5z";
/// Two lines of text with the middle one blacked out.
pub const REDACT: &str = "M2 3.5h12M2 12.5h8M2.5 6h11v4h-11zM5 6l-2.5 4M9 6l-2.5 4M13 6l-2.5 4";
pub const SPOTLIGHT: &str = "M2 3h12v10H2zM5.5 8a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0z";
pub const MAGNIFIER: &str = "M1.5 2.5h6v4.5h-6zM8.5 10.5a3 3 0 1 0 6 0a3 3 0 1 0-6 0zM6 6l3.4 3.4";
pub const MEASURE: &str =
    "M2 10.5l8.5-8.5 3.5 3.5-8.5 8.5zM5 8.5l1.5 1.5M7 6.5l1.5 1.5M9 4.5l1.5 1.5";
pub const DUPLICATE: &str = "M5.5 5.5h8v8h-8zM2.5 10.5v-8h8";
pub const FORWARD: &str = "M8 14V6M4.5 9.5L8 6l3.5 3.5M3 2.5h10";
pub const BACKWARD: &str = "M8 2v8M4.5 6.5L8 10l3.5-3.5M3 13.5h10";
pub const COPY_FILE: &str =
    "M4 1.5h5L12.5 5v9a.5 .5 0 0 1-.5 .5H4a.5 .5 0 0 1-.5-.5V2a.5 .5 0 0 1 .5-.5zM9 1.5V5h3.5";
pub const DRAG: &str =
    "M8 1.5v13M1.5 8h13M6 3.5L8 1.5l2 2M6 12.5l2 2 2-2M3.5 6L1.5 8l2 2M12.5 6l2 2-2 2";
pub const FIT: &str = "M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10";

/// Recognise the text in the picture: a T between the corners of a frame.
pub const TEXT_SCAN: &str = "M2.5 5V3a.5 .5 0 0 1 .5-.5h2M11 2.5h2a.5 .5 0 0 1 .5 .5v2M13.5 11v2a.5 .5 0 0 1-.5 .5h-2M5 13.5H3a.5 .5 0 0 1-.5-.5v-2M5.5 5.5h5M8 5.5v5";
/// Six dots: the grip of something that is dragged out.
pub const GRIP: &str = "M5.575 4a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0zM9.575 4a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0zM5.575 8a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0zM9.575 8a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0zM5.575 12a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0zM9.575 12a.425 .425 0 1 0 .85 0a.425 .425 0 1 0-.85 0z";
/// The library: four tiles.
pub const LIBRARY: &str = "M2.5 2.5h4v4h-4zM9.5 2.5h4v4h-4zM2.5 9.5h4v4h-4zM9.5 9.5h4v4h-4z";
pub const CAMERA: &str = "M2.5 4.5h2.2l1-1.5h4.6l1 1.5h2.2a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5h-11a.5 .5 0 0 1-.5-.5V5a.5 .5 0 0 1 .5-.5zM5.7 8.5a2.3 2.3 0 1 0 4.6 0a2.3 2.3 0 1 0-4.6 0z";
pub const VIDEO: &str = "M2.5 4.5h7a.5 .5 0 0 1 .5 .5v6a.5 .5 0 0 1-.5 .5h-7a.5 .5 0 0 1-.5-.5V5a.5 .5 0 0 1 .5-.5zM10 7l4-2v6l-4-2z";
/// A star that is off; [`STAR_ON`] is the one that is on.
pub const STAR: &str = "M8 2l1.8 3.8 4.2 .5-3.1 2.9 .8 4.1L8 11.3l-3.7 2 .8-4.1L2 6.3l4.2-.5z";
/// The one shape that is filled (`Painter::fill_path`), in the star's amber.
pub const STAR_ON: &str = "M8 1.8l1.9 4 4.3 .5-3.2 3 .9 4.3L8 11.5l-3.9 2.1 .9-4.3-3.2-3 4.3-.5z";
/// The mark of a capture that has annotations.
pub const PEN_MARK: &str = "M3 13l.6-2.8 7-7a1.2 1.2 0 0 1 1.7 0l.5 .5a1.2 1.2 0 0 1 0 1.7l-7 7z";
pub const QR: &str = "M2.5 2.5h4v4h-4zM9.5 2.5h4v4h-4zM2.5 9.5h4v4h-4zM9.5 9.5h1.5v1.5H9.5zM12 12h1.5v1.5H12zM12 9.5h1.5M9.5 12v1.5";
/// A region: the four corners of a rectangle.
pub const REGION: &str = "M2.5 5.5V3a.5 .5 0 0 1 .5-.5h2.5M10.5 2.5H13a.5 .5 0 0 1 .5 .5v2.5M13.5 10.5V13a.5 .5 0 0 1-.5 .5h-2.5M5.5 13.5H3a.5 .5 0 0 1-.5-.5v-2.5";
/// A window: a frame with a title row.
pub const WINDOW: &str = "M3 2.5h10a.5 .5 0 0 1 .5 .5v10a.5 .5 0 0 1-.5 .5H3a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM2.5 5.5h11";
/// A whole screen: a display on its foot.
pub const SCREEN: &str = "M2.5 2.5h11a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5h-11a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM5.5 13.5h5M8 10.5v3";
/// Freeform: a lasso with its loose end.
pub const LASSO: &str = "M4.4 10.1C3 9.4 2 8.2 2 6.8C2 4.4 4.7 2.5 8 2.5s6 1.9 6 4.3-2.7 4.3-6 4.3c-.5 0-1 0-1.5-.1M3.5 11.1a1.5 1.5 0 1 0 3 0a1.5 1.5 0 1 0-3 0zM6 12.2c.4 .5 .4 1.2-.2 1.9";
/// A scrolling capture: a page with an arrow down it.
pub const SCROLL: &str = "M4 2.5h8a.5 .5 0 0 1 .5 .5v10a.5 .5 0 0 1-.5 .5H4a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM8 5v6M5.8 8.8L8 11l2.2-2.2";
/// The mouse pointer as a part of the picture.
pub const POINTER: &str = "M4 2.5l8 5.5-3.6 .7 2 3.8-1.7 .9-2-3.8L4 12z";
/// A fixed size: a rectangle with its two measures.
pub const SIZE: &str =
    "M2.5 2.5h8v6h-8zM2.5 12.5h8M2.5 11v3M10.5 11v3M13.5 2.5v6M12 2.5h3M12 8.5h3";
/// The ends of an arrow, for its options.
pub const END_ONE: &str = "M.5 8h15M11.5 4L15.5 8l-4 4";
pub const END_BOTH: &str = "M.5 8h15M11.5 4L15.5 8l-4 4M4.5 4L.5 8l4 4";
pub const END_NONE: &str = "M.5 8h15";
