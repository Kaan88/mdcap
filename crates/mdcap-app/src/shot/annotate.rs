use std::sync::Arc;

use crate::annotation::{Command, DockKey, Session, Tool};
use mdcap_capture::{Event, HINT_PIN, Key, Overlay, Shown};
use mdcap_draw::dock::Spec;
use mdcap_library::annotations::{Document, PreviewCache};
use mdcap_model::{
    geom::{Pt, Rect},
    outline::Outline,
    overlay::{RepeatRegion, Rounded},
};
use mdshared_text::image::Image;

use super::{Action, Aim, ResultBox};
use crate::recognise::Overlaid;

#[path = "recognise.rs"]
mod recognise;
pub(super) use recognise::{TextView, Woken};

mod pointer;
#[path = "spoken.rs"]
mod spoken;

pub(super) struct Edit {
    session: Session,
    snapshot: Option<Snapshot>,
    cache: PreviewCache,
    dirty: std::cell::Cell<Option<Rect>>,
    note: Option<String>,
    last_text: Option<(Pt, std::time::Instant)>,
    /// The pointer that was read with the key-time picture.
    pointer: Option<pointer::Captured>,
    /// The text mode, while it is on.
    text: Option<recognise::Text>,
    /// The lines Redact all did not cover for certain, marked until the user has covered them.
    leftover: Option<recognise::Uncovered>,
    /// Device pixels in a logical one where the selection is, for the text mode's edges.
    scale: f32,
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
            last_text: None,
            pointer: None,
            text: None,
            leftover: None,
            scale: 1.,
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

    /// The dock's tools and options over the desktop. `open` is the cell whose flyout or menu is
    /// open.
    pub fn dock(&self, open: Option<DockKey>) -> Spec<DockKey> {
        self.session.overlay_dock(open)
    }

    /// Why something could not be done, or what came of it, until the next step.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    pub fn tool(&self) -> Tool {
        self.session.tool
    }

    /// Whether a stroke is being drawn: until it ends the controls do not answer.
    pub fn drawing(&self) -> bool {
        self.session.active()
    }

    pub fn pointer_shown(&self) -> bool {
        self.session.pointer_shown()
    }

    /// The handles of the selected mark, and the box round one whose shape does not show it, on
    /// the desktop. `rect` is the selection.
    pub fn object_marks(&self, rect: Rect) -> Option<(Vec<Pt>, Option<Rect>)> {
        let at = |[x, y]: [f32; 2]| Pt::new(rect.x + x.round() as i32, rect.y + y.round() as i32);
        let points: Vec<_> = self.session.handles().into_iter().map(at).collect();
        let frame = self.session.outline().map(|(low, high)| {
            let (a, b) = (at(low), at(high));
            Rect::new(a.x, a.y, b.x - a.x, b.y - a.y)
        });
        (!points.is_empty() || frame.is_some()).then_some((points, frame))
    }

    /// Does what a control or a key of the annotation asks for. `Some` is the capture's own part
    /// of it.
    pub fn command(
        &mut self,
        command: Command,
        overlay: &mut Overlay<'_>,
        aim: &mut Aim<'_>,
        coverage: &[Rect],
    ) -> ResultBox<Option<Action>> {
        let Some(rect) = aim.selection.rect() else {
            return Ok(None);
        };
        if self.text_command(command, overlay, aim, coverage)? {
            return Ok(None);
        }
        if command == Command::File {
            return Ok(Some(Action::CopyFile));
        }
        if command == Command::Pin {
            return Ok(Some(Action::Pin));
        }
        if command == Command::Pointer && !self.locked() {
            return Ok(Some(Action::Pointer));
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
            return Ok(None);
        }
        // A display whose picture is not known cannot be frozen. The tool is not taken
        // up, and the reason is shown at the dock.
        if let Err(error) = self.capture(overlay, aim, coverage) {
            self.note = Some(error.to_string());
            return Ok(None);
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
        Ok(None)
    }

    /// Outer `Some` means this event belongs to the annotation. The controls had it before.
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
        if self.blocks_output(event) {
            return Ok(Some(None));
        }
        if let Some(handled) = self.text_event(event, overlay, aim, coverage, rect)? {
            return Ok(Some(handled));
        }
        let command = match event {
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
            return self.command(command, overlay, aim, coverage).map(Some);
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
impl Edit {
    /// A selection with strokes drawn on it, each with its tool, for pictures of the overlay.
    pub(super) fn drawn(rect: Rect, base: Image, strokes: &[(Tool, [f32; 2], [f32; 2])]) -> Self {
        let mut edit = Self::new();
        edit.snapshot = Some(tests::frozen(rect, base));
        for &(tool, from, to) in strokes {
            edit.session.command(Command::Tool(tool));
            if from != to {
                edit.session.press(from, 7.);
                edit.session.moved(to, false);
                edit.session.release();
            }
        }
        edit.render().unwrap();
        edit
    }

    /// The text mode on a selection, for the same.
    pub(super) fn read(
        rect: Rect,
        base: Image,
        found: mdcap_recognize::Recognition,
        scale: f32,
        drag: Option<([f32; 2], [f32; 2])>,
    ) -> Self {
        let mut edit = Self::new();
        edit.scale = scale;
        edit.snapshot = Some(tests::frozen(rect, base));
        edit.read_as(found, drag);
        edit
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
