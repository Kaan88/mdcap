//! What mdcap draws on the desktop: over a frozen screenshot, round a recording, and in the
//! corner after a capture. The caller owns input, placement on displays, and the clock.
//! Deliberately not here: native windows, selection geometry, or the clipboard.
//!
//! Layouts are functions of small view-models and need no painter: the [`dock`], the [`bar`]s
//! ([`modes`], [`chooser`], [`running`]) and the [`marks`]. [`scene`] turns them into sprites.

#![forbid(unsafe_code)]

pub mod bar;
pub mod chooser;
pub mod dock;
pub mod icons;
pub mod look;
pub mod marks;
pub mod modes;
pub mod pill;
pub mod running;
pub mod scene;
pub mod toolbar;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use mdcap_model::geom::Rect;
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect as BoxRect};
use mdshared_ui::theme::Palette;

/// A small premultiplied BGRA image ready for a layered window.
pub struct Sprite {
    /// Where the image appears, in device pixels.
    pub rect: Rect,
    /// Top-down bytes for the rectangle.
    pub bgra: Vec<u8>,
    /// Never the same for two pictures, so a window that shows it already can be left alone.
    pub serial: u64,
}

impl Sprite {
    /// A picture from the caller's own pixels.
    pub fn new(rect: Rect, bgra: Vec<u8>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            rect,
            bgra,
            serial: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// The same picture with `part` of 255 of its opacity.
    pub fn faded(&self, part: u8) -> Self {
        let less = |v: &u8| (u16::from(*v) * u16::from(part) / 255) as u8;
        Self::new(self.rect, self.bgra.iter().map(less).collect())
    }
}

/// A slot's name, its number, and the display's corner.
type Slot = (&'static str, i32, i32, i32);

// A recording's clock produces new words throughout a take. Reuse their layouts across nearby
// repaints, then release them before old times accumulate.
const RUNNING_PAINTS: u8 = 16;

/// The toolkit font and glyph caches for one capture. Create after the first frozen frame.
pub struct Draw {
    gfx: Gfx,
    palette: Palette,
    high_contrast: bool,
    /// The sprites given out last, by the slot they stand in.
    kept: HashMap<Slot, (u64, Rc<Sprite>)>,
    /// The panels under them, without what is on them.
    grounds: HashMap<&'static str, (u64, Vec<u8>)>,
    running_paints: u8,
}

impl Draw {
    /// Starts a renderer with mdcap's light or dark palette.
    pub fn new(dark: bool) -> Self {
        Self::with(look::palette(dark), false)
    }

    /// Starts a renderer for the system's state: a contrast theme's own colours when one is on.
    pub fn system(dark: bool, high_contrast: bool) -> Self {
        Self::with(look::system_palette(dark, high_contrast), high_contrast)
    }

    fn with(palette: Palette, high_contrast: bool) -> Self {
        Self {
            gfx: Gfx::new(),
            palette,
            high_contrast,
            kept: HashMap::new(),
            grounds: HashMap::new(),
            running_paints: 0,
        }
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// Paints anything onto a see-through sprite over `rect`, in device pixels, cut to `bounds`.
    /// `paint` gets the rectangle in its own logical pixels and is called twice. For what is
    /// laid out by its own `bounds`; [`Draw::piece`] keeps what has not changed.
    pub fn sprite(
        &mut self,
        bounds: Rect,
        rect: Rect,
        dpi: u32,
        paint: impl Fn(&mut Painter<'_>, &Palette, BoxRect),
    ) -> Option<Sprite> {
        let visible = rect.intersect(bounds)?;
        let mut dark = Bitmap::new(visible.w as u32, visible.h as u32);
        let mut light = Bitmap::new(visible.w as u32, visible.h as u32);
        dark.clear([0; 3]);
        light.clear([255; 3]);
        let scale = scale(dpi);
        // Painter composites to an opaque bitmap. Drawing against black and white recovers
        // coverage at antialiased edges, keeping the RGB from black as premultiplied colour.
        for bmp in [&mut dark, &mut light] {
            let mut painter = Painter::new(bmp, &mut self.gfx, scale);
            let rect = BoxRect::new(
                (rect.x - visible.x) as f32 / scale,
                (rect.y - visible.y) as f32 / scale,
                rect.w as f32 / scale,
                rect.h as f32 / scale,
            );
            paint(&mut painter, &self.palette, rect);
        }
        for (dark, light) in dark
            .pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(light.pixels.as_chunks::<4>().0)
        {
            let uncovered = light[..3]
                .iter()
                .zip(&dark[..3])
                .map(|(&l, &d)| l.saturating_sub(d))
                .max()
                .unwrap_or(0);
            dark[3] = (255 - uncovered).max(dark[0]).max(dark[1]).max(dark[2]);
        }
        Some(Sprite::new(visible, dark.pixels))
    }

    /// Paints a surface that fills its rectangle: only once, so for a large card.
    pub fn opaque(
        &mut self,
        rect: Rect,
        dpi: u32,
        paint: impl FnOnce(&mut Painter<'_>, &Palette, BoxRect),
    ) -> Sprite {
        let scale = scale(dpi);
        let mut bitmap = Bitmap::new(rect.w as u32, rect.h as u32);
        bitmap.clear(self.palette.bar);
        let mut painter = Painter::new(&mut bitmap, &mut self.gfx, scale);
        let whole = BoxRect::new(0., 0., rect.w as f32 / scale, rect.h as f32 / scale);
        paint(&mut painter, &self.palette, whole);
        Sprite::new(rect, bitmap.pixels)
    }

    /// The width of some words, in logical pixels: what the layouts ask for.
    pub fn measure(&mut self, dpi: u32, face: Face, size: f32, words: &str) -> f32 {
        self.with_painter(dpi, |p| p.measure(face, size, words))
    }

    /// A painter with these fonts and no surface to speak of, for layouts that need one.
    pub fn with_painter<T>(&mut self, dpi: u32, ask: impl FnOnce(&mut Painter<'_>) -> T) -> T {
        let mut probe = Bitmap::new(1, 1);
        ask(&mut Painter::new(&mut probe, &mut self.gfx, scale(dpi)))
    }

    /// Called before each paint of a recording's bar: now and then it lets go of the layouts of
    /// times that have passed.
    fn recycle(&mut self) {
        if self.running_paints == RUNNING_PAINTS {
            self.gfx.release_caches();
            self.running_paints = 0;
        }
        self.running_paints += 1;
    }
}

fn scale(dpi: u32) -> f32 {
    dpi.clamp(48, 768) as f32 / 96.0
}
