use crate::annotation::{Command, PANEL_H, Session, Tool};
use mdcap_capture::{Event, Key, Overlay, Tile};
use mdcap_draw::{Bar, Draw, Sprite};
use mdcap_library::annotations::{self, Document};
use mdcap_model::geom::{Pt, Rect};
use mdshared_text::image::Image;
use mdshared_ui::gfx::Rect as BoxRect;

use super::{Action, Aim, ResultBox};

pub(super) struct Edit {
    session: Session,
    base: Option<Image>,
    preview: Option<Sprite>,
    pending: Option<Command>,
    last_text: Option<(Pt, std::time::Instant)>,
}

impl Edit {
    pub fn new() -> Self {
        Self {
            session: Session::new(Document::default()),
            base: None,
            preview: None,
            pending: None,
            last_text: None,
        }
    }

    pub fn locked(&self) -> bool {
        self.base.is_some()
    }

    pub fn finish(mut self) -> (bool, Document) {
        self.session.cancel();
        (self.locked(), self.session.document)
    }

    fn capture(
        &mut self,
        overlay: &Overlay<'_>,
        aim: &Aim<'_>,
        coverage: &[Rect],
    ) -> ResultBox<()> {
        if self.base.is_none() {
            let (bounds, pixels) = overlay.original_pixels();
            let rect = aim
                .selection
                .rect()
                .ok_or("There is no selection to annotate")?;
            let pieces = aim
                .repeat
                .as_ref()
                .map_or(coverage, |region| &region.pieces);
            let mut image = mdcap_library::picture(pixels, bounds, rect, pieces)?;
            if let Some(rounded) = aim.rounded {
                rounded.apply(rect, &mut image.rgba);
            }
            self.base = Some(image);
        }
        Ok(())
    }

    fn render(&mut self, rect: Rect) -> ResultBox<()> {
        let Some(base) = &self.base else {
            return Ok(());
        };
        let rendered = annotations::composite(base.clone(), &self.session.document)?;
        let bgra = preview_bytes(rendered);
        self.preview = Some(Sprite { rect, bgra });
        Ok(())
    }

    pub fn preview(&self) -> Option<Tile<'_>> {
        self.preview.as_ref().map(|preview| Tile {
            rect: preview.rect,
            bgra: &preview.bgra,
        })
    }

    pub fn panel(aim: &Aim<'_>) -> Option<(Bar, Rect, u32)> {
        if aim.dragging() {
            return None;
        }
        let selected = aim.selection.rect()?;
        let display = aim.control_display(selected)?;
        let (bar, panel) = Bar::with_tools(display.rect, selected, display.dpi, PANEL_H)?;
        Some((bar, panel, display.dpi))
    }

    pub fn furniture(&self, draw: &mut Draw, aim: &Aim<'_>) -> Vec<Sprite> {
        let mut sprites = Vec::new();
        if let Some((_, panel, dpi)) = Self::panel(aim) {
            sprites.push(draw.annotation_sprite(panel, dpi, |p, pal, rect| {
                self.session.draw_panel(p, pal, rect, false);
            }));
        }
        if let Some(rect) = aim.selection.rect()
            && let Some((_, [x, y])) = self.session.handle()
        {
            let at = Rect::new(rect.x + x as i32 - 4, rect.y + y as i32 - 4, 9, 9);
            if let Some(handle) = rect.intersect(at) {
                sprites.push(
                    draw.annotation_sprite(handle, 96, |p, pal, rect| p.fill(rect, pal.accent)),
                );
            }
        }
        sprites
    }

    // Outer Some means this event belongs to the annotation toolbar or canvas.
    pub fn event(
        &mut self,
        event: Event,
        overlay: &mut Overlay<'_>,
        aim: &mut Aim<'_>,
        coverage: &[Rect],
    ) -> ResultBox<Option<Option<Action>>> {
        let Some(rect) = aim.selection.rect().filter(|_| !aim.dragging()) else {
            return Ok(None);
        };
        let panel_hit = |at: Pt| {
            let (_, panel, dpi) = Self::panel(aim)?;
            let scale = dpi as f32 / 96.;
            self.session.hit_panel(
                BoxRect::new(0., 0., panel.w as f32 / scale, panel.h as f32 / scale),
                false,
                (at.x - panel.x) as f32 / scale,
                (at.y - panel.y) as f32 / scale,
            )
        };
        let command = match event {
            Event::Down(at, _) if panel_hit(at).is_some() => {
                self.pending = panel_hit(at);
                if self.pending == Some(Command::Drag) {
                    self.session.cancel();
                    return Ok(Some(Some(Action::Drag)));
                }
                return Ok(Some(None));
            }
            Event::Move(..) if self.pending.is_some() => return Ok(Some(None)),
            Event::Up(at, _) if self.pending.is_some() => {
                let hit = panel_hit(at);
                self.pending.take().filter(|&command| Some(command) == hit)
            }
            Event::Key(Key::Unavailable(feature)) => match feature {
                "Select annotation" => Some(Command::Tool(Tool::Select)),
                "Window alone and arrow" => Some(Command::Tool(Tool::Arrow)),
                "Line" => Some(Command::Tool(Tool::Line)),
                "Ellipse" => Some(Command::Tool(Tool::Ellipse)),
                "Pen" => Some(Command::Tool(Tool::Pen)),
                "Highlighter" => Some(Command::Tool(Tool::Highlighter)),
                "Delete annotation" => Some(Command::Delete),
                "Undo" => Some(Command::Undo),
                "Redo" => Some(Command::Redo),
                "Duplicate annotation" => Some(Command::Duplicate),
                feature if feature == mdcap_capture::HINT_RATE => {
                    Some(Command::Tool(Tool::Rectangle))
                }
                feature if feature == mdcap_capture::HINT_COUNTDOWN => {
                    Some(Command::Tool(Tool::Text))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(command) = command {
            if command == Command::File {
                return Ok(Some(Some(Action::CopyFile)));
            }
            self.capture(overlay, aim, coverage)?;
            self.session.command(command);
            aim.size.clear();
            aim.hint = None;
            self.render(rect)?;
            return Ok(Some(None));
        }
        if !self.locked() {
            return Ok(None);
        }
        let point = |at: Pt| {
            [
                (at.x - rect.x).clamp(0, rect.w) as f32,
                (at.y - rect.y).clamp(0, rect.h) as f32,
            ]
        };
        match event {
            Event::Down(at, _)
                if Self::panel(aim).is_some_and(|(bar, _, _)| bar.hit(at).is_some()) =>
            {
                return Ok(None);
            }
            Event::Down(at, _) if rect.contains(at) => {
                let now = std::time::Instant::now();
                let double = self.last_text.is_some_and(|(previous, time)| {
                    now.duration_since(time).as_millis() <= 450
                        && previous.x.abs_diff(at.x) <= 5
                        && previous.y.abs_diff(at.y) <= 5
                });
                self.last_text = Some((at, now));
                if self.session.tool == Tool::Text || self.session.tool == Tool::Select && double {
                    self.session.cancel();
                    self.session.edit_text(point(at), 7., |value| {
                        overlay
                            .with_text_input(|| crate::annotation::prompt(None, value))
                            .ok()
                            .flatten()
                    });
                } else {
                    self.session.press(point(at), 7.);
                }
            }
            Event::Move(at, mods, true) if self.session.active() => {
                self.session.moved(point(at), mods.shift)
            }
            Event::Up(at, mods) if self.session.active() => {
                self.session.moved(point(at), mods.shift);
                self.session.release();
            }
            Event::Key(Key::Escape) if self.session.active() => self.session.cancel(),
            Event::Key(Key::Escape | Key::Close) | Event::Right => {
                return Ok(Some(Some(Action::Cancel)));
            }
            Event::Key(
                Key::Enter | Key::Copy | Key::CopyFile | Key::Save | Key::Edit | Key::Discard,
            )
            | Event::Close
            | Event::Up(..)
            | Event::Move(..) => return Ok(None),
            _ => return Ok(Some(None)),
        }
        self.render(rect)?;
        Ok(Some(None))
    }
}

fn preview_bytes(image: Image) -> Vec<u8> {
    let mut bytes = image.rgba;
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = *pixel;
        let premultiply = |channel| ((u16::from(channel) * u16::from(a) + 127) / 255) as u8;
        *pixel = [premultiply(b), premultiply(g), premultiply(r), a];
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_library::annotations::{Geometry, Object};

    #[test]
    fn overlay_tile_bytes_match_the_compositor() {
        let mut rgba = [200, 140, 100, 255].repeat(24 * 16);
        rgba[3] = 127;
        let base = Image::new(24, 16, rgba).unwrap();
        let mut edit = Edit::new();
        edit.session.document.objects.push(Object {
            colour: [220, 20, 50],
            shape: Geometry::Line {
                from: [0., 0.],
                to: [24., 16.],
                width: 3.,
            },
        });
        let expected = annotations::composite(base.clone(), &edit.session.document).unwrap();
        edit.base = Some(base);
        let rect = Rect::new(-42, 9, 24, 16);
        edit.render(rect).unwrap();
        let tile = edit.preview().unwrap();
        assert_eq!(tile.rect, rect);
        for (bgra, rgba) in tile
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.rgba.as_chunks::<4>().0)
        {
            let alpha = u16::from(rgba[3]);
            assert_eq!(bgra[3], rgba[3]);
            for channel in 0..3 {
                assert_eq!(
                    u16::from(bgra[channel]),
                    (u16::from(rgba[2 - channel]) * alpha + 127) / 255
                );
            }
        }
    }
}
