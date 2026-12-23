//! The main window as designed on 2026-12-23 (`docs/ui-design.md`). Every measure in these
//! modules is the design's; the document's tables are written from them.

pub mod content;
pub mod ds;
pub mod editor;
pub mod library;
pub mod settings;
pub mod trim;
pub mod shell;

use ds::Cx;
use mdshared_ui::gfx::Painter;

pub struct Screen {
    pub name: &'static str,
    pub w: f32,
    pub h: f32,
    pub draw: fn(&mut Painter, &Cx),
}

const fn s(name: &'static str, w: f32, h: f32, draw: fn(&mut Painter, &Cx)) -> Screen {
    Screen { name, w, h, draw }
}

/// The window's default size, and the two other widths the design is checked at.
pub const W: f32 = 1120.0;
pub const H: f32 = 740.0;

pub const SCREENS: &[Screen] = &[
    s("01-editor", W, H, editor::editor),
    s("02-library", W, H, library::grid),
    s("03-library-rest", W, H, library::grid_rest),
    s("04-search", W, H, library::search),
    s("05-search-none", W, H, library::no_results),
    s("06-recording", W, H, trim::trim),
    s("07-recording-export", W, H, trim::export),
    s("08-settings-keys", W, H, settings::keys_page),
    s("09-settings-recording", W, H, settings::recording_page),
    s("10-settings-library", W, H, settings::library_page),
];
