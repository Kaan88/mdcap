#![allow(dead_code)]
//! The main window as designed on 2026-12-23 (`docs/ui-design.md`). Every measure in these
//! modules is the design's; the document's tables are written from them.

pub mod content;
pub mod desk;
pub mod ds;
pub mod editor;
pub mod library;
pub mod overlay;
pub mod quiet;
pub mod rec;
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
    // Outside the main window (`docs/ui-design-overlay.md`): a 1440 by 810 display.
    s("40-aim", desk::W, desk::H, overlay::aim),
    s("41-aim-window", desk::W, desk::H, overlay::aim_window),
    s("42-aim-drag", desk::W, desk::H, overlay::aim_drag),
    s("43-selected", desk::W, desk::H, overlay::selected),
    s("44-selected-tool", desk::W, desk::H, overlay::selected_tool),
    s("45-selected-low", desk::W, desk::H, overlay::selected_low),
    s("46-selected-tiny", desk::W, desk::H, overlay::selected_tiny),
    s("47-selected-screen", desk::W, desk::H, overlay::selected_screen),
    s("48-selected-cross", desk::W, desk::H, overlay::selected_cross),
    s("49-text", desk::W, desk::H, overlay::text),
    s("50-freeform-draw", desk::W, desk::H, overlay::freeform_draw),
    s("51-freeform", desk::W, desk::H, overlay::freeform),
    s("52-presets", desk::W, desk::H, overlay::presets),
    s("53-preset-place", desk::W, desk::H, overlay::preset_place),
    s("54-delay", desk::W, desk::H, overlay::delay),
    s("55-scrolling", desk::W, desk::H, overlay::scrolling),
    s("56-scrolling-trouble", desk::W, desk::H, overlay::scrolling_trouble),
    s("57-scrolling-done", desk::W, desk::H, overlay::scrolling_done),
    s("58-record-choose", desk::W, desk::H, rec::choose),
    s("59-record-countdown", desk::W, desk::H, rec::countdown),
    s("60-recording", desk::W, desk::H, rec::recording),
    s("61-recording-paused", desk::W, desk::H, rec::paused),
    s("62-recording-discard", desk::W, desk::H, rec::discard),
    s("63-recording-sound", desk::W, desk::H, rec::sound_lost),
    s("64-recording-screen", desk::W, desk::H, rec::screen),
    s("65-recording-screen-rest", desk::W, desk::H, rec::screen_rest),
    s("66-card", desk::W, desk::H, quiet::card_rest),
    s("67-card-hover", desk::W, desk::H, quiet::card_hover),
    s("68-card-recording", desk::W, desk::H, quiet::card_recording),
    s("69-notices", desk::W, desk::H, quiet::notices),
    s("70-pins", desk::W, desk::H, quiet::pins),
    s("71-tray", desk::W, desk::H, quiet::tray),
    s("72-tray-recording", desk::W, desk::H, quiet::tray_recording),
];
