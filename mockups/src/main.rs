//! Still mockups of mdcap's screens, drawn with the toolkit the application will use.
//!
//! `cargo run` draws the 2026-12-23 design of the main window (`next/`, described in
//! `docs/ui-design.md`) into `out/<screen>-{light,dark}.png` at scale 1.
//!
//! - `cargo run -- --scale 2` writes the same screens at 200 % as `out/2x/...`.
//! - `cargo run -- --only editor` draws only the screens whose name contains the word.
//! - `cargo run -- --old` draws the owner's stills of 2026-12-04 instead (the overlay, the tray
//!   and the first main window), into `out/old/`.
//!
//! Nothing here captures, records or takes input, and every name, time and size in the pictures
//! is made up.

use std::path::Path;

use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

mod bars;
mod kit;
mod next;
mod overlay;
mod window;

use kit::{DESK_H, DESK_W};

type Draw = fn(&mut Painter, &Palette);

/// The stills of 2026-12-04: a screen's file name, its size in logical pixels, and what draws it.
const OLD: [(&str, f32, f32, Draw); 9] = [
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

fn old(dir: &Path, gfx: &mut Gfx) -> std::io::Result<()> {
    let dir = dir.join("old");
    std::fs::create_dir_all(&dir)?;
    for (name, w, h, draw) in OLD {
        for (theme, pal) in [("light", &LIGHT), ("dark", &DARK)] {
            let mut bmp = Bitmap::new(w as u32, h as u32);
            let mut p = Painter::new(&mut bmp, gfx, 1.0);
            draw(&mut p, pal);
            let path = dir.join(format!("{name}-{theme}.png"));
            bmp.write_png(&path)?;
            println!("{}", path.display());
        }
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
    std::fs::create_dir_all(&dir)?;
    let mut gfx = Gfx::new();
    if args.iter().any(|a| a == "--old") {
        return old(&dir, &mut gfx);
    }
    if args.iter().any(|a| a == "--samples") {
        return next::content::write_samples(&dir.join("samples"), &mut gfx);
    }
    let scale: f32 = value("--scale").and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let scale = scale.clamp(1.0, 3.0);
    let only = value("--only");
    let dir = if scale == 1.0 { dir } else { dir.join(format!("{}x", scale as u32)) };
    std::fs::create_dir_all(&dir)?;
    let shots = next::content::Shots::render(&mut gfx, scale.max(2.0));
    for screen in next::SCREENS {
        if only.as_deref().is_some_and(|o| !screen.name.contains(o)) {
            continue;
        }
        for (theme, dark) in [("light", false), ("dark", true)] {
            let pal = next::ds::palette(dark);
            let (w, h) = (screen.w, screen.h);
            let mut bmp = Bitmap::new((w * scale) as u32, (h * scale) as u32);
            let mut p = Painter::new(&mut bmp, &mut gfx, scale);
            let cx = next::ds::Cx { pal: &pal, shots: &shots, w, h };
            (screen.draw)(&mut p, &cx);
            let path = dir.join(format!("{}-{theme}.png", screen.name));
            bmp.write_png(&path)?;
            println!("{}", path.display());
        }
    }
    Ok(())
}
