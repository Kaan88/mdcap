//! The pieces drawn over a frozen screenshot. The caller owns input, placement on displays,
//! and the clock. Deliberately not here: native windows, selection geometry, or the clipboard.

#![forbid(unsafe_code)]

use mdcap_model::geom::{Pt, Rect};
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::{
    gfx::{Face, Gfx, Painter, Rect as BoxRect},
    theme::{DARK, LIGHT, Palette},
};

/// The commands available after selecting pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// Send the selection to the clipboard.
    Copy,
    /// Write a flat file.
    Save,
    /// End the capture.
    Close,
}

const BUTTONS: [Button; 3] = [Button::Copy, Button::Save, Button::Close];

impl Button {
    fn label(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::Save => "Save",
            Self::Close => "Close",
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Self::Copy => "Copy  ·  Enter or Ctrl+C",
            Self::Save => "Save  ·  Ctrl+S",
            Self::Close => "Close  ·  Esc",
        }
    }
}

/// The placement of the toolbar in device pixels. No state is held between calls.
#[derive(Clone, Copy, Debug)]
pub struct Bar {
    rect: Rect,
    slots: [Rect; 3],
}

impl Bar {
    /// Lays the toolbar below the selection, or above it when there is less space below.
    pub fn place(bounds: Rect, selected: Rect, dpi: u32) -> Option<Self> {
        if bounds.w < 3 || bounds.h < 3 || selected.is_empty() {
            return None;
        }
        let scale = scale(dpi);
        let w = ((228.0 * scale).round() as i32).min(bounds.w);
        let h = ((38.0 * scale).round() as i32).min(bounds.h);
        let mut y = selected.bottom().saturating_add(8);
        if y.saturating_add(h) > bounds.bottom() {
            y = selected.y.saturating_sub(h).saturating_sub(8);
        }
        let rect = Rect::new(selected.x, y, w, h).clamp_into(bounds);
        let slots = [0, 1, 2].map(|i| {
            let x = w * i / 3;
            Rect::new(rect.x + x, rect.y, w * (i + 1) / 3 - x, h)
        });
        Some(Self { rect, slots })
    }

    /// Finds the button at a device-pixel location, or none outside the bar.
    pub fn hit(self, at: Pt) -> Option<Button> {
        self.slots
            .iter()
            .position(|slot| slot.contains(at))
            .map(|i| BUTTONS[i])
    }
}

/// Aiming details for one display, in device pixels. Only drawing reads these values.
pub struct Look<'a> {
    /// Physical display rectangle.
    pub bounds: Rect,
    /// Display DPI, used for control sizing.
    pub dpi: u32,
    /// Mouse position on the virtual desktop.
    pub pointer: Pt,
    /// The selected rectangle, if any.
    pub selected: Option<Rect>,
    /// The window under the mouse while no selection exists.
    pub proposed: Option<Rect>,
    /// The rectangle of the toolbar if this display owns it.
    pub bar: Option<Bar>,
    /// The button currently pressed.
    pub pressed: Option<Button>,
    /// Whether this display owns the selection size label.
    pub size_label: bool,
    /// Brief explanation of an unavailable shortcut.
    pub hint: Option<&'a str>,
    /// The size currently being typed.
    pub size: &'a str,
}

/// A small premultiplied BGRA image ready for a layered window.
pub struct Sprite {
    /// Where the image appears, in device pixels.
    pub rect: Rect,
    /// Top-down bytes for the rectangle.
    pub bgra: Vec<u8>,
}

/// The toolkit font and glyph caches for one capture. Create after the first frozen frame.
pub struct Draw {
    gfx: Gfx,
    palette: Palette,
}

impl Draw {
    /// Starts a renderer using the requested light or dark toolkit palette.
    pub fn new(dark: bool) -> Self {
        Self {
            gfx: Gfx::new(),
            palette: if dark { DARK } else { LIGHT },
        }
    }

    /// Paints the crosshair, label, outline, handles, and toolbar pieces that intersect the display.
    pub fn aim(&mut self, look: &Look<'_>) -> Vec<Sprite> {
        let mut images = Vec::new();
        if look.bounds.is_empty() {
            return images;
        }
        let hover = look.bar.and_then(|bar| bar.hit(look.pointer));
        if look.bounds.contains(look.pointer) && hover.is_none() {
            self.piece(
                &mut images,
                look.bounds,
                Rect::new(look.pointer.x, look.bounds.y, 2, look.bounds.h),
                look.dpi,
                Art::Cross(true),
            );
            self.piece(
                &mut images,
                look.bounds,
                Rect::new(look.bounds.x, look.pointer.y, look.bounds.w, 2),
                look.dpi,
                Art::Cross(false),
            );
            let position = format!("{}, {}", look.pointer.x, look.pointer.y);
            let label = if look.size.is_empty() {
                &position
            } else {
                look.size
            };
            let rect = label_rect(look.bounds, look.pointer, look.dpi, false);
            self.piece(&mut images, look.bounds, rect, look.dpi, Art::Label(label));
        }
        if let Some(rect) = look
            .selected
            .or(look.proposed)
            .filter(|r| !r.is_empty() && r.intersect(look.bounds).is_some())
        {
            for edge in [
                Rect::new(rect.x, rect.y, rect.w, 1),
                Rect::new(rect.x, rect.bottom() - 1, rect.w, 1),
                Rect::new(rect.x, rect.y, 1, rect.h),
                Rect::new(rect.right() - 1, rect.y, 1, rect.h),
            ] {
                self.piece(&mut images, look.bounds, edge, look.dpi, Art::Outline);
            }
            if look.selected.is_some() {
                let side = (8.0 * scale(look.dpi)).round() as i32;
                for (row, y) in [rect.y, rect.y + rect.h / 2, rect.bottom()]
                    .into_iter()
                    .enumerate()
                {
                    for (col, x) in [rect.x, rect.x + rect.w / 2, rect.right()]
                        .into_iter()
                        .enumerate()
                    {
                        if (row, col) != (1, 1) {
                            self.piece(
                                &mut images,
                                look.bounds,
                                Rect::new(x - side / 2, y - side / 2, side, side),
                                look.dpi,
                                Art::Handle,
                            );
                        }
                    }
                }
            }
            if look.size_label {
                let label = format!("{} × {}", rect.w, rect.h);
                self.piece(
                    &mut images,
                    look.bounds,
                    label_rect(look.bounds, Pt::new(rect.x, rect.y), look.dpi, true),
                    look.dpi,
                    Art::Label(&label),
                );
            }
        }
        if let Some(bar) = look.bar {
            self.piece(
                &mut images,
                look.bounds,
                bar.rect,
                look.dpi,
                Art::Toolbar(hover, look.pressed),
            );
            if let Some(button) = hover {
                let rect = label_rect(
                    look.bounds,
                    Pt::new(look.pointer.x, bar.rect.y),
                    look.dpi,
                    true,
                );
                self.piece(
                    &mut images,
                    look.bounds,
                    rect,
                    look.dpi,
                    Art::Label(button.hint()),
                );
            }
        }
        if let Some(hint) = look.hint.filter(|_| look.bounds.contains(look.pointer)) {
            let rect = label_rect(look.bounds, look.pointer, look.dpi, true);
            self.piece(&mut images, look.bounds, rect, look.dpi, Art::Label(hint));
        }
        images
    }

    /// Paints a small confirmation pill beside the pointer. The caller applies the fade opacity.
    pub fn notice(&mut self, bounds: Rect, pointer: Pt, dpi: u32, message: &str) -> Option<Sprite> {
        if message.is_empty() {
            return None;
        }
        let mut images = Vec::new();
        self.piece(
            &mut images,
            bounds,
            label_rect(bounds, pointer, dpi, false),
            dpi,
            Art::Notice(message),
        );
        images.pop()
    }

    fn piece(&mut self, out: &mut Vec<Sprite>, bounds: Rect, rect: Rect, dpi: u32, art: Art<'_>) {
        let Some(visible) = rect.intersect(bounds) else {
            return;
        };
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
            paint(&mut painter, &self.palette, rect, art);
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
        out.push(Sprite {
            rect: visible,
            bgra: dark.pixels,
        });
    }
}

fn scale(dpi: u32) -> f32 {
    dpi.clamp(48, 768) as f32 / 96.0
}

fn label_rect(bounds: Rect, point: Pt, dpi: u32, above: bool) -> Rect {
    let s = scale(dpi);
    let height = (26.0 * s) as i32;
    Rect::new(
        point.x.saturating_add(10),
        if above {
            point.y.saturating_sub(height + 5)
        } else {
            point.y.saturating_add(12)
        },
        ((174.0 * s) as i32).min(bounds.w),
        height.min(bounds.h),
    )
    .clamp_into(bounds)
}

#[derive(Clone, Copy)]
enum Art<'a> {
    Cross(bool),
    Outline,
    Handle,
    Label(&'a str),
    Toolbar(Option<Button>, Option<Button>),
    Notice(&'a str),
}

fn paint(p: &mut Painter<'_>, pal: &Palette, r: BoxRect, art: Art<'_>) {
    match art {
        Art::Cross(vertical) => {
            p.fill(r, DARK.page);
            p.fill(
                BoxRect::new(
                    r.x,
                    r.y,
                    if vertical { p.px() } else { r.w },
                    if vertical { r.h } else { p.px() },
                ),
                LIGHT.page,
            );
        }
        Art::Outline => p.fill(r, pal.accent),
        Art::Handle => p.frame(r, 2.0, pal.page, pal.accent),
        Art::Label(text) => {
            p.rbox(r, 4.0, DARK.popup);
            p.text_center(Face::Semibold, 12.0, r, text, DARK.text);
        }
        Art::Notice(text) => {
            p.frame(r, 13.0, pal.popup, pal.popup_line);
            p.text_center(Face::Semibold, 12.0, r, text, pal.text);
        }
        Art::Toolbar(hover, press) => {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
            for (i, button) in BUTTONS.into_iter().enumerate() {
                let slot = BoxRect::new(r.x + i as f32 * r.w / 3.0, r.y, r.w / 3.0, r.h).inset(4.0);
                let colour = if press == Some(button) {
                    pal.press
                } else if hover == Some(button) {
                    pal.hover
                } else if button == Button::Copy {
                    pal.accent
                } else {
                    pal.popup
                };
                p.rbox(slot, 5.0, colour);
                let text = if colour == pal.accent {
                    pal.on_accent
                } else {
                    pal.text
                };
                p.text_center(Face::Semibold, 12.0, slot, button.label(), text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains(sprite: &Sprite, rgb: [u8; 3]) -> bool {
        sprite
            .bgra
            .as_chunks::<4>()
            .0
            .contains(&[rgb[2], rgb[1], rgb[0], 255])
    }

    #[test]
    fn controls_render_in_both_palettes_and_hit_the_drawn_buttons() {
        let bounds = Rect::new(-100, 0, 400, 300);
        let rect = Rect::new(20, 30, 100, 80);
        let bar = Bar::place(bounds, rect, 96).unwrap();
        assert_eq!(bar.hit(Pt::new(30, 121)), Some(Button::Copy));
        assert_eq!(bar.hit(Pt::new(20, 30)), None);
        assert!(Bar::place(bounds, Rect::new(0, 0, 0, 0), 96).is_none());
        for (dark, pal) in [(true, DARK), (false, LIGHT)] {
            let mut draw = Draw::new(dark);
            let mut look = Look {
                bounds,
                dpi: 96,
                pointer: Pt::new(180, 25),
                selected: Some(rect),
                proposed: None,
                bar: Some(bar),
                pressed: None,
                size_label: true,
                hint: None,
                size: "",
            };
            let normal = draw.aim(&look);
            assert_eq!(normal.len(), 17);
            assert!(
                normal[..2]
                    .iter()
                    .all(|hair| contains(hair, DARK.page) && contains(hair, LIGHT.page))
            );
            assert!(contains(&normal[2], DARK.popup));
            let outline = &normal[3];
            assert_eq!(
                outline.bgra[..4],
                [pal.accent[2], pal.accent[1], pal.accent[0], 255]
            );
            look.pointer = Pt::new(30, 121);
            let hovered = draw.aim(&look);
            assert_eq!(hovered.len(), 15);
            let toolbar = hovered.iter().find(|piece| piece.rect == bar.rect).unwrap();
            assert!(contains(toolbar, pal.hover));
            assert!(
                normal[7..15]
                    .iter()
                    .all(|handle| contains(handle, pal.page))
            );
            assert!(normal[15..].iter().any(|label| contains(label, DARK.popup)));
            look.pressed = Some(Button::Copy);
            let pressed = draw.aim(&look);
            assert_ne!(
                toolbar.bgra,
                pressed
                    .iter()
                    .find(|piece| piece.rect == bar.rect)
                    .unwrap()
                    .bgra
            );
            for sprite in &normal {
                assert!(sprite.bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
            }
            let notice = draw.notice(bounds, look.pointer, 144, "Saved").unwrap();
            assert_eq!(notice.bgra[3], 0);
            assert!(
                notice
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| *p == [pal.popup[2], pal.popup[1], pal.popup[0], 255])
            );
            assert!(draw.notice(bounds, look.pointer, 96, "").is_none());
        }
    }

    #[test]
    fn layout_stays_inside_small_and_negative_origin_displays() {
        let bounds = Rect::new(-400, -200, 300, 240);
        let selection = Rect::new(-110, -4, 250, 230);
        let bar = Bar::place(bounds, selection, 144).unwrap();
        assert_eq!(bar.rect.intersect(bounds), Some(bar.rect));
        assert!(bar.rect.bottom() <= selection.y);
        for (slot, button) in bar.slots.into_iter().zip(BUTTONS) {
            assert_eq!(bar.hit(Pt::new(slot.x, slot.y)), Some(button));
        }
        assert!(bar.hit(Pt::new(bar.rect.right(), bar.rect.y)).is_none());
        assert!(Bar::place(Rect::new(0, 0, 2, 60), selection, 96).is_none());
        let small = Rect::new(-100, -90, 15, 20);
        let squeezed = Bar::place(small, selection, 144).unwrap();
        assert_eq!(squeezed.rect, small);
    }

    fn references(dark: bool, dpi: u32) {
        use mdshared_text::image::{self, Image, Limits};
        let mut draw = Draw::new(dark);
        let bounds = Rect::new(0, 0, 380, 246);
        let selection = Rect::new(38, 54, 195, 95);
        let bar = Bar::place(bounds, selection, dpi).unwrap();
        let mut look = Look {
            bounds,
            dpi,
            pointer: Pt::new(12, 17),
            selected: Some(selection),
            proposed: None,
            bar: Some(bar),
            pressed: None,
            size_label: true,
            hint: None,
            size: "",
        };
        let mut sprites = draw.aim(&look);
        let normal = sprites.pop().unwrap();
        let label = sprites.pop().unwrap();
        let handle = &sprites[7];
        let outline = &sprites[3];
        let plate = &sprites[2];
        look.pointer = Pt::new(bar.slots[1].x + 2, bar.rect.y + 2);
        let hover = draw.aim(&look);
        let tooltip = hover.last().unwrap();
        look.pressed = Some(Button::Save);
        let pressed = draw.aim(&look);
        let notice = draw
            .notice(bounds, Pt::new(20, 30), dpi, "Copied 195 × 95")
            .unwrap();
        look.pointer = Pt::new(50, 43);
        look.hint = Some("Not built yet");
        let unavailable = draw.aim(&look);
        let controls = [
            &normal,
            &hover[hover.len() - 2],
            &pressed[pressed.len() - 2],
            &label,
            plate,
            handle,
            outline,
            &notice,
            tooltip,
            unavailable.last().unwrap(),
        ];
        let width = 360usize;
        let height = controls
            .iter()
            .map(|control| control.rect.h as usize + 4)
            .sum::<usize>();
        let mut rgba = vec![0; width * height * 4];
        let mut top = 0;
        for control in controls {
            let w = control.rect.w as usize;
            assert!(w <= width);
            for (i, &[b, g, r, a]) in control.bgra.as_chunks::<4>().0.iter().enumerate() {
                let dst = ((top + i / w) * width + i % w) * 4;
                rgba[dst..dst + 4].copy_from_slice(&[r, g, b, a]);
            }
            top += control.rect.h as usize + 4;
        }
        let rendered = Image::new(width as u32, height as u32, rgba).unwrap();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
        let path = dir.join(format!(
            "controls-{}-{dpi}.png",
            if dark { "dark" } else { "light" }
        ));
        if std::env::var("MDCAP_REGEN_PIXELS").as_deref() == Ok("1") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, image::encode_png(&rendered)).unwrap();
        }
        let expected = image::decode(&std::fs::read(&path).unwrap(), Limits::DEFAULT).unwrap();
        assert_eq!(
            (rendered.width, rendered.height),
            (expected.width, expected.height),
            "{}",
            path.display()
        );
        let diff = rendered
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.rgba.as_chunks::<4>().0)
            .position(|(a, b)| a != b);
        assert!(
            diff.is_none(),
            "{}: first differing pixel index {diff:?}",
            path.display()
        );
    }

    #[test]
    fn reference_light_96() {
        references(false, 96);
    }
    #[test]
    fn reference_dark_96() {
        references(true, 96);
    }
    #[test]
    fn reference_light_144() {
        references(false, 144);
    }
    #[test]
    fn reference_dark_144() {
        references(true, 144);
    }

    /// Run with `cargo test -p mdcap-draw specimen -- --ignored`.
    #[test]
    #[ignore = "creates PNGs for a person to inspect"]
    fn specimen() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/specimen");
        for dpi in [96, 144] {
            for (dark, palette) in [(true, DARK), (false, LIGHT)] {
                let bounds = Rect::new(0, 0, 520, 360);
                let mut draw = Draw::new(dark);
                let selection = Rect::new(72, 66, 240, 168);
                let pointer = Pt::new(145, 255);
                let mut bit = Bitmap::new(bounds.w as u32, bounds.h as u32);
                bit.clear(palette.pane);
                let mut sprites = draw.aim(&Look {
                    bounds,
                    dpi,
                    pointer,
                    selected: Some(selection),
                    proposed: None,
                    bar: Bar::place(bounds, selection, dpi),
                    pressed: None,
                    size_label: true,
                    hint: None,
                    size: "",
                });
                sprites.extend(draw.notice(bounds, Pt::new(315, 120), dpi, "Copied 240 × 168"));
                for sprite in sprites {
                    let pixels = sprite.bgra.as_chunks::<4>().0;
                    for (offset, src) in pixels.iter().enumerate() {
                        let x = (sprite.rect.x as usize) + offset % sprite.rect.w as usize;
                        let y = (sprite.rect.y as usize) + offset / sprite.rect.w as usize;
                        let dst = &mut bit.pixels[(y * bounds.w as usize + x) * 4..][..4];
                        for i in 0..3 {
                            dst[i] = src[i].saturating_add(
                                (u16::from(dst[i]) * (255 - u16::from(src[3])) / 255) as u8,
                            );
                        }
                    }
                }
                bit.write_png(&dir.join(format!(
                    "overlay-{}-{dpi}.png",
                    if dark { "dark" } else { "light" }
                )))
                .unwrap();
            }
        }
    }
}
