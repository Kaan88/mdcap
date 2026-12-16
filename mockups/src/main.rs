//! Still mockups of mdcap's screens, drawn with the toolkit the application will use.
//!
//! `cargo run` draws every screen into a `Bitmap`, with no window, and writes
//! `out/<screen>-{light,dark}.png` at scale 1. Nothing here captures, records or takes input, and
//! every name, time and size in the pictures is made up. What the toolkit has no widget for is
//! drawn from boxes in `kit.rs`.

use std::path::Path;

use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

mod bars;
mod kit;
mod overlay;
mod window;

use kit::{DESK_H, DESK_W};

type Draw = fn(&mut Painter, &Palette);

/// A screen: its file name, its size in logical pixels, and what draws it.
const SCREENS: [(&str, f32, f32, Draw); 9] = [
    ("overlay-aim", DESK_W, DESK_H, overlay::aim),
    ("overlay-annotate", DESK_W, DESK_H, overlay::annotate),
    ("recording", DESK_W, DESK_H, overlay::recording),
    ("main-editor", window::W, window::H, window::editor),
    ("main-grid", window::W, window::H, window::grid),
    ("main-trim", window::W, window::H, window::trim),
    ("main-settings", window::W, window::H, window::settings),
    ("tray-menu", 560.0, 520.0, |p, pal| overlay::tray_menu(p, pal, 560.0, 520.0)),
    ("pin-and-notice", DESK_W, DESK_H, overlay::pin_and_notice),
];

fn main() -> std::io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
    std::fs::create_dir_all(&dir)?;
    let mut gfx = Gfx::new();
    for (name, w, h, draw) in SCREENS {
        for (theme, pal) in [("light", &LIGHT), ("dark", &DARK)] {
            let mut bmp = Bitmap::new(w as u32, h as u32);
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            draw(&mut p, pal);
            let path = dir.join(format!("{name}-{theme}.png"));
            bmp.write_png(&path)?;
            println!("{}", path.display());
        }
    }
    Ok(())
}
