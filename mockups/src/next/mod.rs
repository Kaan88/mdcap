#![allow(dead_code)]
//! The main window as designed on 2026-12-23 (`docs/ui-design.md`). Every measure in these
//! modules is the design's; the document's tables are written from them.

pub mod content;
pub mod ds;
pub mod editor;
pub mod library;
pub mod settings;
pub mod trim;
pub mod shell;
pub mod states;
pub mod text;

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
    s("07-recording-exporting", W, H, trim::exporting),
    s("08-settings-keys", W, H, settings::keys_page),
    s("09-settings-recording", W, H, settings::recording_page),
    s("10-settings-library", W, H, settings::library_page),
    s("11-empty", W, H, states::empty),
    s("12-loading-library", W, H, states::loading),
    s("13-loading-capture", W, H, states::opening),
    s("14-view-only", W, H, states::view_only),
    s("15-save-failed", W, H, states::save_failed),
    s("16-context-menu", W, H, states::context_menu),
    s("17-more-menu", W, H, states::more_menu),
    s("18-capture-menu", W, H, states::capture_menu),
    s("19-text-mode", W, H, text::text_mode),
    s("20-editor-narrow", 640.0, 520.0, editor::editor),
    s("21-library-narrow", 640.0, 520.0, library::grid_rest),
    s("22-editor-min", 560.0, 360.0, editor::editor),
    s("23-library-min", 560.0, 360.0, library::grid),
    s("24-editor-wide", 1720.0, 960.0, editor::editor),
    s("25-library-wide", 1720.0, 960.0, library::grid),
    s("26-recording-narrow", 640.0, 520.0, trim::trim),
    s("27-settings-narrow", 640.0, 520.0, settings::keys_page),
    s("28-options-overflow", 640.0, 640.0, editor::options_overflow),
    s("29-text-mode-narrow", 640.0, 640.0, text::text_mode),
];
