use crate::annotation::{Command, PANEL_H, Session, Tool};
use mdcap_capture::{Event, Key, Overlay, Tile};
use mdcap_draw::{Bar, Draw, Sprite};
use mdcap_library::annotations::{Document, PreviewCache};
use mdcap_model::{
    geom::{Pt, Rect},
    overlay::{RepeatRegion, Rounded},
};
use mdshared_text::image::Image;
use mdshared_ui::gfx::Rect as BoxRect;

use super::{Action, Aim, ResultBox};

pub(super) struct Edit {
    session: Session,
    snapshot: Option<Snapshot>,
    preview: Option<Sprite>,
    cache: PreviewCache,
    dirty: std::cell::Cell<Option<Rect>>,
    note: Option<String>,
    pending: Option<Command>,
    last_text: Option<(Pt, std::time::Instant)>,
}

pub(super) struct Snapshot {
    pub rect: Rect,
    pub rounded: Option<Rounded>,
    pub repeat: Option<RepeatRegion>,
    pub coverage: Vec<Rect>,
    pub base: Image,
    pub rendered: Option<Image>,
    pub shown_rebuild: bool,
}

impl Snapshot {
    pub fn take(
        overlay: &Overlay<'_>,
        aim: &Aim<'_>,
        coverage: &[Rect],
        rebuilt: &super::hdr::Pictures,
        live: Option<&[mdcap_capture::LiveFrame]>,
    ) -> ResultBox<Self> {
        let (bounds, pixels) = overlay.original_pixels();
        let rect = aim
            .selection
            .rect()
            .ok_or("There is no selection to freeze")?;
        let repeat = aim.repeat.clone();
        let coverage: Vec<_> = repeat
            .as_ref()
            .map_or(coverage, |region| &region.pieces)
            .iter()
            .filter_map(|part| part.intersect(rect))
            .collect();
        let mut base = mdcap_library::picture(pixels, bounds, rect, &coverage)?;
        let displays: Vec<_> = match live {
            Some(frames) => frames
                .iter()
                .map(|frame| (frame.bounds, frame.bgra.as_slice()))
                .collect(),
            None => rebuilt
                .iter()
                .map(|(rect, bytes)| (*rect, bytes.as_slice()))
                .collect(),
        };
        for &(display, bytes) in &displays {
            for part in coverage.iter().filter_map(|part| part.intersect(display)) {
                for y in part.y..part.bottom() {
                    let src = ((y - display.y) as usize * display.w as usize
                        + (part.x - display.x) as usize)
                        * 4;
                    let dst =
                        ((y - rect.y) as usize * rect.w as usize + (part.x - rect.x) as usize) * 4;
                    let len = part.w as usize * 4;
                    let row = bytes
                        .get(src..src + len)
                        .ok_or("The visible rebuild has missing pixels")?;
                    for (out, pixel) in base.rgba[dst..dst + len]
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(row.as_chunks::<4>().0)
                    {
                        *out = [pixel[2], pixel[1], pixel[0], 255];
                    }
                }
            }
        }
        if let Some(rounded) = aim.rounded {
            rounded.apply(rect, &mut base.rgba);
        }
        Ok(Self {
            rect,
            rounded: aim.rounded,
            repeat,
            coverage,
            base,
            rendered: None,
            shown_rebuild: !displays.is_empty(),
        })
    }
}

impl Edit {
    pub fn new() -> Self {
        Self {
            session: Session::new(Document::default()),
            snapshot: None,
            preview: None,
            cache: PreviewCache::default(),
            dirty: std::cell::Cell::default(),
            note: None,
            pending: None,
            last_text: None,
        }
    }

    pub fn locked(&self) -> bool {
        self.snapshot.is_some()
    }

    fn blocks_output(&self, event: Event) -> bool {
        self.session.active()
            && matches!(
                event,
                Event::Down(..)
                    | Event::Key(Key::Enter | Key::Copy | Key::CopyFile | Key::Save | Key::Edit)
            )
    }

    pub fn finish(mut self) -> (Option<Snapshot>, Document) {
        let was_active = self.session.active();
        self.session.cancel();
        if !was_active && let Some(snapshot) = &mut self.snapshot {
            snapshot.rendered = self.cache.into_image();
        }
        (self.snapshot, self.session.document)
    }

    fn capture(
        &mut self,
        overlay: &Overlay<'_>,
        aim: &mut Aim<'_>,
        coverage: &[Rect],
        rebuilt: &super::hdr::Pictures,
    ) -> ResultBox<()> {
        if self.snapshot.is_none() {
            self.snapshot = Some(Snapshot::take(overlay, aim, coverage, rebuilt, None)?);
            aim.wants_last = false;
        }
        Ok(())
    }

    fn render(&mut self, rect: Rect) -> ResultBox<()> {
        let Some(snapshot) = &self.snapshot else {
            return Ok(());
        };
        if let Some(error) = self.session.take_error() {
            self.note = Some(error);
        }
        if let Some(dirty) = self.cache.update(&snapshot.base, &self.session.document)? {
            let rendered = self.cache.image().expect("updated annotation cache");
            let preview = self.preview.get_or_insert_with(|| Sprite {
                rect,
                bgra: vec![0; rendered.rgba.len()],
            });
            for y in dirty.y..dirty.bottom() {
                let start = (y * rect.w + dirty.x) as usize * 4;
                let end = start + dirty.w as usize * 4;
                preview_bytes(&rendered.rgba[start..end], &mut preview.bgra[start..end]);
            }
            self.dirty.set(Some(
                self.dirty.get().map_or(dirty, |other| other.union(dirty)),
            ));
        }
        Ok(())
    }

    pub fn preview(&self) -> Option<Tile<'_>> {
        self.preview.as_ref().map(|preview| Tile {
            rect: preview.rect,
            bgra: &preview.bgra,
        })
    }

    pub fn dirty(&self) -> Option<Rect> {
        self.dirty.take()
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
            if let Some(note) = &self.note {
                let height = (24. * dpi as f32 / 96.).round() as i32;
                let bounds = aim
                    .control_display(panel)
                    .map_or(panel, |display| display.rect);
                let y = if panel.y - height >= bounds.y {
                    panel.y - height
                } else {
                    panel.bottom()
                };
                let label = Rect::new(panel.x, y, panel.w, height).clamp_into(bounds);
                sprites.push(draw.annotation_sprite(label, dpi, |p, pal, rect| {
                    p.text(
                        mdshared_ui::gfx::Face::Ui,
                        12.,
                        4.,
                        rect.cy(),
                        note,
                        pal.text,
                        rect.w - 8.,
                    );
                }));
            }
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
        rebuilt: &super::hdr::Pictures,
    ) -> ResultBox<Option<Option<Action>>> {
        let Some(rect) = aim.selection.rect().filter(|_| !aim.dragging()) else {
            return Ok(None);
        };
        if self.blocks_output(event) {
            return Ok(Some(None));
        }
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
            if !self.locked()
                && matches!(
                    command,
                    Command::Undo
                        | Command::Redo
                        | Command::Delete
                        | Command::Duplicate
                        | Command::Forward
                        | Command::Backward
                )
            {
                return Ok(Some(None));
            }
            self.capture(overlay, aim, coverage, rebuilt)?;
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
                self.note = None;
                let tolerance = aim
                    .displays
                    .iter()
                    .find(|display| display.rect.contains(at))
                    .map_or(7., |display| 7. * display.dpi as f32 / 96.);
                let now = std::time::Instant::now();
                let double = self.last_text.is_some_and(|(previous, time)| {
                    now.duration_since(time).as_millis() <= 450
                        && previous.x.abs_diff(at.x) <= 5
                        && previous.y.abs_diff(at.y) <= 5
                });
                self.last_text = Some((at, now));
                if self.session.tool == Tool::Text || self.session.tool == Tool::Select && double {
                    self.session.cancel();
                    self.session.edit_text(point(at), tolerance, |value| {
                        overlay
                            .with_text_input(|| crate::annotation::prompt(None, value))
                            .ok()
                            .flatten()
                    });
                } else {
                    self.session.press(point(at), tolerance);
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

fn preview_bytes(rgba: &[u8], bgra: &mut [u8]) {
    for (rgba, pixel) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(bgra.as_chunks_mut::<4>().0)
    {
        let [r, g, b, a] = *rgba;
        let premultiply = |channel| ((u16::from(channel) * u16::from(a) + 127) / 255) as u8;
        *pixel = [premultiply(b), premultiply(g), premultiply(r), a];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_library::annotations::{self, Geometry, Object};

    #[test]
    fn sharing_waits_until_the_visible_stroke_is_released() {
        let mut edit = Edit::new();
        edit.session.command(Command::Tool(Tool::Pen));
        edit.session.press([5., 5.], 7.);
        edit.session.moved([30., 11.], false);
        for key in [Key::Enter, Key::Copy, Key::CopyFile, Key::Save, Key::Edit] {
            assert!(edit.blocks_output(Event::Key(key)));
        }
        edit.session.release();
        assert!(!edit.blocks_output(Event::Key(Key::Copy)));
        assert_eq!(edit.session.document.objects.len(), 1);
    }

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
        let rect = Rect::new(-42, 9, 24, 16);
        edit.snapshot = Some(Snapshot {
            rect,
            rounded: None,
            repeat: None,
            coverage: vec![rect],
            base,
            rendered: None,
            shown_rebuild: false,
        });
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
