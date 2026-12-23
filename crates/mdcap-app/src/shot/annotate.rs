use std::sync::Arc;

use crate::annotation::{Command, Session, Tool};
use mdcap_capture::{Event, HINT_PIN, Key, Overlay, Shown};
use mdcap_draw::{
    Bar, Draw, Sprite,
    toolbar::{Row, Strip},
};
use mdcap_library::annotations::{Document, PreviewCache};
use mdcap_model::{
    geom::{Pt, Rect},
    outline::Outline,
    overlay::{RepeatRegion, Rounded},
};
use mdshared_text::image::Image;
use mdshared_ui::gfx::Rect as BoxRect;

use super::{Action, Aim, ResultBox};
use crate::recognise::Overlaid;

#[path = "recognise.rs"]
mod recognise;
pub(super) use recognise::Woken;

mod pointer;
#[path = "spoken.rs"]
mod spoken;

/// The panel's two rows, each with its device rectangle.
type Rows = [(Rect, Strip<Command>); 2];

pub(super) struct Edit {
    session: Session,
    snapshot: Option<Snapshot>,
    cache: PreviewCache,
    dirty: std::cell::Cell<Option<Rect>>,
    note: Option<String>,
    pending: Option<Command>,
    /// A press on the panel's own surface that is not an item: it and its drag stay here.
    idle_press: bool,
    last_text: Option<(Pt, std::time::Instant)>,
    /// The pointer that was read with the key-time picture.
    pointer: Option<pointer::Captured>,
    /// The text mode, while it is on.
    text: Option<recognise::Text>,
    /// The lines Redact all did not cover for certain, marked until the user has covered them.
    leftover: Option<recognise::Uncovered>,
    /// Text the user copied, for the worker that owns the clipboard.
    clip: Option<String>,
}

pub(super) struct Snapshot {
    pub rect: Rect,
    pub rounded: Option<Rounded>,
    pub outline: Option<Outline>,
    pub repeat: Option<RepeatRegion>,
    pub coverage: Vec<Rect>,
    /// Shared with the text mode's worker, which must not copy it on this thread.
    pub base: Arc<Image>,
    pub rendered: Option<Image>,
    pub shown_rebuild: bool,
}

impl Snapshot {
    /// Freezes the selection as the overlay shows it now. The pixels come from the overlay's
    /// own record of what each display presents, never from what the caller last uploaded.
    pub fn take(overlay: &Overlay<'_>, aim: &Aim<'_>, coverage: &[Rect]) -> ResultBox<Self> {
        let (bounds, pixels) = overlay.original_pixels();
        let shown: Vec<_> = overlay.shown().collect();
        Self::compose(bounds, pixels, &shown, aim, coverage)
    }

    fn compose(
        bounds: Rect,
        pixels: &[u32],
        shown: &[(Rect, &Shown)],
        aim: &Aim<'_>,
        coverage: &[Rect],
    ) -> ResultBox<Self> {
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
        let mut shown_rebuild = false;
        for &(display, state) in shown {
            let mut parts = coverage
                .iter()
                .filter_map(|part| part.intersect(display))
                .peekable();
            if parts.peek().is_none() {
                continue;
            }
            let bytes: &[u8] = match state {
                Shown::Original => continue,
                Shown::Raster(bytes) => (**bytes).as_ref(),
                Shown::Unknown => {
                    return Err(
                        "The picture on a selected display is not known after a failed repaint"
                            .into(),
                    );
                }
            };
            shown_rebuild = true;
            for part in parts {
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
        let outline = aim.cut();
        if let Some(outline) = &outline {
            outline.apply(rect, &mut base.rgba);
        }
        Ok(Self {
            rect,
            rounded: aim.rounded,
            outline,
            repeat,
            coverage,
            base: Arc::new(base),
            rendered: None,
            shown_rebuild,
        })
    }
}

/// The annotation layer for one frame: where it is, the rendered picture, and what changed.
pub(super) struct Layer<'a> {
    pub rect: Rect,
    pub image: &'a Image,
    pub dirty: Option<Rect>,
    /// The text mode's boxes, over the picture.
    marks: Option<&'a Overlaid>,
}

impl Layer<'_> {
    /// Writes one row of the layer as the overlay shows it: premultiplied BGRA.
    pub fn row(&self, y: i32, x: i32, out: &mut [u8]) {
        let start = (y as usize * self.image.width as usize + x as usize) * 4;
        preview_bytes(&self.image.rgba[start..start + out.len()], out);
        if let Some(marks) = self.marks {
            marks.blend(y, x, out);
        }
    }
}

impl Edit {
    pub fn new() -> Self {
        Self {
            session: Session::new(Document::default()),
            snapshot: None,
            cache: PreviewCache::default(),
            dirty: std::cell::Cell::default(),
            note: None,
            pending: None,
            idle_press: false,
            last_text: None,
            pointer: None,
            text: None,
            leftover: None,
            clip: None,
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
                    | Event::Key(Key::Unavailable(HINT_PIN))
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
    ) -> ResultBox<()> {
        if self.snapshot.is_none() {
            let snapshot = Snapshot::take(overlay, aim, coverage)?;
            self.freeze(snapshot);
            aim.wants_last = false;
        }
        Ok(())
    }

    fn render(&mut self) -> ResultBox<()> {
        let Some(snapshot) = &self.snapshot else {
            return Ok(());
        };
        if let Some(error) = self.session.take_error() {
            self.note = Some(error);
        }
        if let Some(dirty) = self.cache.update(&snapshot.base, &self.session.document)? {
            self.dirty.set(Some(
                self.dirty.get().map_or(dirty, |other| other.union(dirty)),
            ));
        }
        self.refresh_leftover();
        Ok(())
    }

    /// The layer to show, once annotation has started. Taking it hands over the changed
    /// part: the next call reports only what changed after this one.
    pub fn layer(&self) -> Option<Layer<'_>> {
        let snapshot = self.snapshot.as_ref()?;
        let marked = self.text.is_some() || self.leftover.is_some();
        let image = match self.cache.image() {
            Some(image) => image,
            // Nothing is drawn yet: the frozen selection itself, for the text mode's boxes.
            None if marked => &snapshot.base,
            None => return None,
        };
        Some(Layer {
            rect: snapshot.rect,
            image,
            dirty: self.dirty.take(),
            marks: self.text_marks(),
        })
    }

    /// The delivery buttons, the options row and the tools row, in device pixels, and the
    /// display's dpi.
    pub fn panel(aim: &Aim<'_>) -> Option<(Bar, [Rect; 2], u32)> {
        if aim.dragging() {
            return None;
        }
        let selected = aim.selection.rect()?;
        let display = aim.control_display(selected)?;
        let (bar, options, tools) = Bar::with_rows(display.rect, selected, display.dpi)?;
        Some((bar, [options, tools], display.dpi))
    }

    /// The two rows laid out in their own logical px, each with its device rectangle.
    fn strips(&self, aim: &Aim<'_>) -> Option<(Rows, u32)> {
        let (_, [options, tools], dpi) = Self::panel(aim)?;
        let scale = dpi as f32 / 96.;
        let local = |r: Rect| BoxRect::new(0., 0., r.w as f32 / scale, r.h as f32 / scale);
        let options_row = self.text_row().unwrap_or_else(|| Row {
            left: self.session.option_groups(),
            right: vec![self.session.selection_group(false)],
        });
        let tools_row = Row {
            left: self.session.tool_groups(false),
            right: vec![
                Session::pin_group("Pin to the screen · Ctrl+P"),
                Session::file_group(),
            ],
        };
        Some((
            [
                (options, Strip::layout(local(options), options_row)),
                (tools, Strip::layout(local(tools), tools_row)),
            ],
            dpi,
        ))
    }

    /// The whole panel, both rows and the gap between them, delivery buttons included.
    fn panel_area(aim: &Aim<'_>) -> Option<Rect> {
        let (bar, [options, tools], _) = Self::panel(aim)?;
        Some(options.union(tools).union(bar.rect()))
    }

    /// The toolbar item at a device-pixel point.
    fn panel_hit(&self, aim: &Aim<'_>, at: Pt) -> Option<Command> {
        let (strips, dpi) = self.strips(aim)?;
        let scale = dpi as f32 / 96.;
        strips.iter().find_map(|(rect, strip)| {
            rect.contains(at).then(|| {
                strip.hit(
                    (at.x - rect.x) as f32 / scale,
                    (at.y - rect.y) as f32 / scale,
                )
            })?
        })
    }

    pub fn furniture(&self, draw: &mut Draw, aim: &Aim<'_>) -> Vec<Sprite> {
        let mut sprites = Vec::new();
        if let Some((strips, dpi)) = self.strips(aim) {
            let hover = self.panel_hit(aim, aim.pointer);
            let bounds = aim
                .control_display(strips[0].0)
                .map_or(strips[0].0, |display| display.rect);
            for (rect, strip) in &strips {
                sprites.extend(draw.panel_row(bounds, *rect, dpi, |p, pal, _| {
                    strip.draw(p, pal, hover, self.pending);
                }));
            }
            // A reason something could not be done, else the tip of the item under the
            // pointer, on a plate just above the panel (below it where the screen ends), at
            // the item's left edge: no wider than its words.
            let scale = dpi as f32 / 96.;
            let tip = hover.and_then(|key| {
                strips.iter().find_map(|(rect, strip)| {
                    strip.item(key).map(|(item, at)| {
                        (item.tip.clone(), rect.x + (at.x * scale).round() as i32)
                    })
                })
            });
            let panel = strips[0].0;
            let note = self.note.clone().map(|note| (note, panel.x));
            if let Some((text, x)) = note.or(tip).filter(|(text, _)| !text.is_empty()) {
                let height = (mdcap_draw::TIP_H * scale).round() as i32;
                let y = if panel.y - height - 4 >= bounds.y {
                    panel.y - height - 4
                } else {
                    strips[1].0.bottom() + 4
                };
                sprites.extend(draw.tip(bounds, x, y, &text, dpi));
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
        sprites.extend(self.text_card_sprite(draw, aim));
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
            // A press held while the selection went (Esc) or a drag began ends here, so its
            // release never leaves a stale press behind.
            if matches!(event, Event::Up(..)) {
                self.pending = None;
                self.idle_press = false;
            }
            return Ok(None);
        };
        if self.blocks_output(event) {
            return Ok(Some(None));
        }
        if matches!(event, Event::Down(..)) {
            self.pending = None;
            self.idle_press = false;
        }
        if let Some(handled) = self.text_event(event, overlay, aim, coverage, rect)? {
            return Ok(Some(handled));
        }
        let panel_hit = |at: Pt| self.panel_hit(aim, at);
        let command = match event {
            Event::Down(at, _) if panel_hit(at).is_some() => {
                self.pending = panel_hit(at);
                if self.pending == Some(Command::Drag) {
                    self.session.cancel();
                    return Ok(Some(Some(Action::Drag)));
                }
                return Ok(Some(None));
            }
            Event::Move(at, ..) if self.pending.is_some() => {
                aim.pointer = at;
                return Ok(Some(None));
            }
            Event::Up(at, _) if self.pending.is_some() => {
                let hit = panel_hit(at);
                aim.pointer = at;
                self.pending.take().filter(|&command| Some(command) == hit)
            }
            // The panel's padding, gaps, captions and greyed items answer nothing, but a press
            // there must not reach the selection or the picture underneath. The delivery
            // buttons keep their own handling.
            Event::Down(at, _)
                if Self::panel_area(aim).is_some_and(|area| area.contains(at))
                    && Self::panel(aim).is_some_and(|(bar, _, _)| bar.hit(at).is_none()) =>
            {
                self.idle_press = true;
                return Ok(Some(None));
            }
            Event::Move(at, ..) if self.idle_press => {
                aim.pointer = at;
                return Ok(Some(None));
            }
            Event::Up(at, _) if self.idle_press => {
                aim.pointer = at;
                self.idle_press = false;
                return Ok(Some(None));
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
                "Redact" => Some(Command::Tool(Tool::Redact)),
                "Step marker" => Some(Command::Tool(Tool::Step)),
                "Callout" => Some(Command::Tool(Tool::Callout)),
                "Spotlight" => Some(Command::Tool(Tool::Spotlight)),
                "Magnifier" => Some(Command::Tool(Tool::Magnifier)),
                "Measure" => Some(Command::Tool(Tool::Measure)),
                HINT_PIN => Some(Command::Pin),
                // Until annotation begins the key only shows the pointer over the picture,
                // so the selection can still change. The loop does that.
                mdcap_capture::HINT_POINTER if self.locked() => Some(Command::Pointer),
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
            if self.text_command(command, overlay, aim, coverage)? {
                return Ok(Some(None));
            }
            if command == Command::File {
                return Ok(Some(Some(Action::CopyFile)));
            }
            if command == Command::Pin {
                return Ok(Some(Some(Action::Pin)));
            }
            if command == Command::Pointer && !self.locked() {
                return Ok(Some(Some(Action::Pointer)));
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
            // A display whose picture is not known cannot be frozen. The tool is not taken
            // up, and the reason is shown above the panel.
            if let Err(error) = self.capture(overlay, aim, coverage) {
                self.note = Some(error.to_string());
                return Ok(Some(None));
            }
            if command == Command::Pointer {
                self.note = None;
                self.toggle_pointer(rect);
            } else {
                self.session.command(command);
            }
            aim.size.clear();
            aim.hint = None;
            self.render()?;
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
                self.session.picture = Some([rect.w as f32, rect.h as f32]);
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
                if matches!(self.session.tool, Tool::Text | Tool::Callout)
                    || self.session.tool == Tool::Select && double
                {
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
        self.render()?;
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
        for key in [
            Key::Enter,
            Key::Copy,
            Key::CopyFile,
            Key::Save,
            Key::Edit,
            Key::Unavailable(HINT_PIN),
        ] {
            assert!(edit.blocks_output(Event::Key(key)));
        }
        edit.session.release();
        assert!(!edit.blocks_output(Event::Key(Key::Copy)));
        assert_eq!(edit.session.document.objects.len(), 1);
    }

    pub(super) fn frozen(rect: Rect, base: Image) -> Snapshot {
        Snapshot {
            rect,
            rounded: None,
            outline: None,
            repeat: None,
            coverage: vec![rect],
            base: Arc::new(base),
            rendered: None,
            shown_rebuild: false,
        }
    }

    #[test]
    fn overlay_layer_bytes_match_the_compositor() {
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
        edit.snapshot = Some(frozen(rect, base));
        edit.render().unwrap();
        let layer = edit.layer().unwrap();
        assert_eq!(layer.rect, rect);
        assert_eq!(layer.dirty, Some(Rect::new(0, 0, 24, 16)));
        let mut bgra = vec![0; 24 * 16 * 4];
        for (y, row) in bgra.as_chunks_mut::<{ 24 * 4 }>().0.iter_mut().enumerate() {
            layer.row(y as i32, 0, row);
        }
        for (bgra, rgba) in bgra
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

    #[test]
    fn a_small_edit_repaints_only_its_own_rows_of_the_kept_layer() {
        let base = Image::new(400, 300, [30, 40, 50, 255].repeat(400 * 300)).unwrap();
        let rect = Rect::new(10, 20, 400, 300);
        let mut edit = Edit::new();
        edit.snapshot = Some(frozen(rect, base.clone()));
        edit.session.command(Command::Tool(Tool::Pen));
        edit.session.press([50., 60.], 7.);
        edit.session.moved([58., 64.], false);
        edit.render().unwrap();
        // The first frame fills the layer. The overlay keeps that bitmap.
        let first = edit.layer().unwrap();
        let mut kept = vec![0u8; 400 * 300 * 4];
        let whole = first.dirty.unwrap();
        assert_eq!(whole, Rect::new(0, 0, 400, 300));
        for y in whole.y..whole.bottom() {
            let at = (y * 400 + whole.x) as usize * 4;
            first.row(y, whole.x, &mut kept[at..at + whole.w as usize * 4]);
        }
        // Nothing changed: nothing is asked for.
        assert!(edit.layer().unwrap().dirty.is_none());
        // A short pen move changes a small part, and only those rows are written.
        edit.session.moved([66., 70.], false);
        edit.render().unwrap();
        let next = edit.layer().unwrap();
        let dirty = next.dirty.unwrap();
        assert!(dirty.w < 120 && dirty.h < 120, "{dirty:?}");
        let mut written = 0;
        for y in dirty.y..dirty.bottom() {
            let at = (y * 400 + dirty.x) as usize * 4;
            next.row(y, dirty.x, &mut kept[at..at + dirty.w as usize * 4]);
            written += dirty.w as usize * 4;
        }
        assert!(written * 20 < kept.len(), "{written} of {}", kept.len());
        // The kept bitmap with only those rows updated is the whole current picture.
        let expected = annotations::composite(base, &edit.session.document).unwrap();
        let mut fresh = vec![0u8; kept.len()];
        preview_bytes(&expected.rgba, &mut fresh);
        assert!(kept == fresh);
    }

    fn aim_at<'a>(selection: Rect, displays: &'a [mdcap_capture::Display]) -> Aim<'a> {
        let bounds = displays
            .iter()
            .map(|display| display.rect)
            .reduce(|a, b| a.union(b))
            .unwrap();
        let mut aim = Aim::new(
            bounds,
            Pt::new(bounds.x, bounds.y),
            &[],
            displays,
            &mdcap_model::keytable::Mode::Select,
        );
        aim.selection.set_rect(Some(selection));
        aim
    }

    #[test]
    fn the_frozen_selection_is_what_the_overlay_records_and_nothing_else() {
        use std::rc::Rc;
        // Two 4 x 2 displays side by side; the selection spans both.
        let displays = [
            mdcap_capture::Display {
                id: 1,
                rect: Rect::new(0, 0, 4, 2),
                dpi: 96,
            },
            mdcap_capture::Display {
                id: 2,
                rect: Rect::new(4, 0, 4, 2),
                dpi: 96,
            },
        ];
        let bounds = Rect::new(0, 0, 8, 2);
        let gdi = vec![0x00112233u32; 16];
        let selection = Rect::new(2, 0, 4, 2);
        let aim = aim_at(selection, &displays);
        let coverage = [displays[0].rect, displays[1].rect];
        let rebuilt: mdcap_capture::Raster = Rc::new([9u8, 8, 7, 255].repeat(8));
        let take = |right: &Shown| {
            Snapshot::compose(
                bounds,
                &gdi,
                &[
                    (displays[0].rect, &Shown::Original),
                    (displays[1].rect, right),
                ],
                &aim,
                &coverage,
            )
        };
        let key = [0x11, 0x22, 0x33, 255];
        // The second display shows a rebuilt preview: its half comes from those bytes.
        let shown = take(&Shown::Raster(Rc::clone(&rebuilt))).unwrap();
        assert!(shown.shown_rebuild);
        assert_eq!(shown.base.rgba[..8], [key, key].concat());
        assert_eq!(
            shown.base.rgba[8..16],
            [[7, 8, 9, 255], [7, 8, 9, 255]].concat()
        );
        // A later upload failed and the key-time picture went back: the bytes of the
        // earlier preview still exist somewhere, and none of them reach the snapshot.
        let restored = take(&Shown::Original).unwrap();
        assert!(!restored.shown_rebuild);
        assert_eq!(restored.base.rgba, key.repeat(8));
        // Putting it back failed as well: nothing can be frozen from that display.
        assert!(take(&Shown::Unknown).is_err());
        // An unknown display outside the selection does not matter.
        let left_only = aim_at(Rect::new(0, 0, 3, 2), &displays);
        assert!(
            Snapshot::compose(
                bounds,
                &gdi,
                &[
                    (displays[0].rect, &Shown::Original),
                    (displays[1].rect, &Shown::Unknown)
                ],
                &left_only,
                &coverage,
            )
            .is_ok()
        );
    }
}
