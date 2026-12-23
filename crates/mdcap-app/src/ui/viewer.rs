//! The open screenshot: its picture and annotations, where it is shown, and the bars round it.

use super::{
    library::paint_image,
    look::*,
    parts,
    shell::{self, ShellRects},
};
use mdcap_draw::toolbar::{self, Group, Item, Row, Strip};
use mdcap_library::Output;
use mdshared_text::image::Image;
use mdshared_ui::{
    gfx::{Face, Painter, Rect},
    glyph,
    tooltip::Over,
};
use std::io;

/// The status line's height.
const FOOT: f32 = 29.;

/// Where the editor's parts are on the card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct EditorRects {
    /// The tools and the deliveries, in the command bar's place.
    pub tools: Rect,
    /// The options of the tool in use.
    pub options: Rect,
    /// Everything under the bars down to the status line: the info bars and the canvas.
    pub content: Rect,
    /// The stage the picture is fitted and moved in.
    pub canvas: Rect,
    pub status: Rect,
}

/// Lays the editor out on the card, with `notices` of the content's top taken by info bars.
pub(super) fn layout(s: &ShellRects, notices: f32) -> EditorRects {
    let bar = shell::bar(s.card);
    let x = s.back.map_or(s.card.x + 1., |back| back.right() + S1);
    let w = (s.card.right() - S1 - x).max(0.);
    let row = |y: f32| Rect::new(x, y, w, toolbar::ROW);
    let under = shell::under(s.card, bar);
    let top = under.y + toolbar::ROW + 1.;
    let bottom = (s.card.bottom() - FOOT).max(top);
    let content = Rect::new(under.x, top, under.w, bottom - top);
    let room = notices.min(content.h);
    EditorRects {
        tools: row(bar.cy() - toolbar::ROW / 2.),
        options: Rect::new(under.x, under.y, (under.w - S1).max(0.), toolbar::ROW),
        content,
        canvas: Rect::new(content.x, top + room, content.w, content.h - room),
        status: Rect::new(under.x, bottom, under.w, FOOT),
    }
}

#[derive(Default)]
struct Viewport {
    zoom: Option<f32>,
    pan: (f32, f32),
    pub drag: Option<(f32, f32)>,
}

impl Viewport {
    fn scale(&self, canvas: Rect, image: &Image) -> f32 {
        self.zoom.unwrap_or_else(|| {
            ((canvas.w - 32.).max(1.) / image.width as f32)
                .min((canvas.h - 32.).max(1.) / image.height as f32)
                .min(1.)
        })
    }

    // The capture and future objects share this image-space to canvas transform.
    fn image_rect(&self, canvas: Rect, image: &Image) -> Rect {
        let scale = self.scale(canvas, image);
        let w = image.width as f32 * scale;
        let h = image.height as f32 * scale;
        Rect::new(
            canvas.cx() + self.pan.0 - w / 2.,
            canvas.cy() + self.pan.1 - h / 2.,
            w,
            h,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tool {
    ZoomOut,
    Fit,
    ZoomIn,
    Save,
    Copy,
    CopyFile,
    Drag,
    /// Give up the edits that could not be saved and load the capture as it is now.
    Reload,
}

/// What a toolbar item of the screenshot editor does: an annotation command, or one of the
/// viewer's own (zoom, Save As, Copy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Edit(crate::annotation::Command),
    View(Tool),
}

fn edits(group: Group<crate::annotation::Command>, enabled: bool) -> Group<Hit> {
    Group {
        joined: group.joined,
        kept: group.kept,
        items: group
            .items
            .into_iter()
            .map(|item| Item {
                key: item.key.map(Hit::Edit),
                art: item.art,
                tip: item.tip,
                on: item.on,
                enabled: item.enabled && enabled,
            })
            .collect(),
    }
}

/// Why the visible edits are not saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveFailure {
    /// Another window saved a different revision first. Saving again cannot succeed, so it
    /// is not tried again; the edits stay on screen until the user decides.
    Conflict,
    /// Anything else. The next edit and the next close try again.
    Other,
}

pub(super) struct Viewer {
    pub source: mdcap_library::ScreenshotSource,
    pub image: std::sync::Arc<Image>,
    viewport: Viewport,
    pub note: String,
    pub edit: crate::annotation::Session,
    pub saved: mdcap_library::annotations::Document,
    pub saving: bool,
    /// The last save failed and the edits on screen are still the user's own.
    pub save_failure: Option<SaveFailure>,
    /// The user was told that closing now discards those edits; the next close does.
    pub discard_on_close: bool,
    annotation_error: Option<String>,
    preview: mdcap_library::annotations::PreviewCache,
}

impl Viewer {
    pub fn new(image: Image, source: mdcap_library::ScreenshotSource) -> Self {
        let (saved, annotation_error) = match mdcap_library::annotations::load(source.entry()) {
            Ok(document) => (document, None),
            Err(error) => (Default::default(), Some(error.to_string())),
        };
        let mut viewer = Self {
            image: std::sync::Arc::new(image),
            source,
            viewport: Viewport::default(),
            note: String::new(),
            edit: crate::annotation::Session::new(saved.clone()),
            saved,
            saving: false,
            save_failure: None,
            discard_on_close: false,
            annotation_error,
            preview: Default::default(),
        };
        if let Err(error) = viewer.render() {
            viewer.annotation_error = Some(error.to_string());
        }
        viewer
    }

    pub fn can_edit(&self) -> bool {
        self.output() == Output::Allowed && self.annotation_error.is_none()
    }

    pub fn render(&mut self) -> io::Result<()> {
        if !self.edit.document.is_empty() || self.preview.image().is_some() {
            self.preview.update(&self.image, &self.edit.document)?;
        }
        Ok(())
    }

    pub fn dirty(&self) -> bool {
        self.saving || self.saved != self.edit.document
    }

    /// Whether the edits on screen can no longer be saved and wait for the user's decision.
    pub fn conflicted(&self) -> bool {
        self.save_failure == Some(SaveFailure::Conflict)
    }

    /// Whether a save of the visible edits may be started now. A conflicting save is never
    /// repeated: it cannot succeed, and repeating it is what kept the window from closing.
    pub fn may_save(&self) -> bool {
        !self.saving
            && !self.conflicted()
            && self.saved != self.edit.document
            && !self.edit.active()
    }

    /// Records a failed save. The edits stay on screen. `closing` says the window was
    /// waiting for this save in order to close; that close is not repeated, and the note
    /// says what the next one will do.
    pub fn save_failed(&mut self, conflict: bool, error: &str, closing: bool) {
        self.save_failure = Some(if conflict {
            SaveFailure::Conflict
        } else {
            SaveFailure::Other
        });
        self.discard_on_close = closing;
        self.note = if conflict {
            format!(
                "Another window changed these annotations. Your changes are kept here but \
                 cannot be saved. Use \"Discard my changes and reload\"{}.",
                if closing {
                    ", or close again to discard them"
                } else {
                    ""
                }
            )
        } else {
            format!(
                "Annotation save failed: {error}{}",
                if closing {
                    ". Close again to discard your changes"
                } else {
                    ""
                }
            )
        };
    }

    /// Answers a request to close the window: whether closing may go on. Edits that could
    /// not be saved never keep the window open for good and are never dropped unannounced:
    /// the first close says what closing will do, the second one does it.
    pub fn close_requested(&mut self) -> bool {
        if self.save_failure.is_none() {
            return true;
        }
        if self.discard_on_close {
            self.abandon_edits();
            return true;
        }
        if self.conflicted() {
            self.discard_on_close = true;
            self.note = "Your changes conflict with another window and are not saved. Close \
                         again to discard them."
                .into();
            return false;
        }
        // Any other failure is tried once more by the close itself.
        true
    }

    /// Gives up the unsaved edits: the viewer shows the last revision it saved or loaded.
    pub fn abandon_edits(&mut self) {
        self.edit = crate::annotation::Session::new(self.saved.clone());
        self.save_failure = None;
        self.discard_on_close = false;
        let _ = self.render();
    }

    pub fn rendered(&self) -> &Image {
        self.preview.image().unwrap_or(&self.image)
    }

    /// The row under the title: the tools, Undo and Redo on the left; the file handoff,
    /// Save As and Copy on the right. A view-only picture shows the right side disabled.
    fn tool_row(&self, rect: Rect) -> Strip<Hit> {
        let edit = self.can_edit();
        let left = if edit {
            self.edit
                .tool_groups(true)
                .into_iter()
                .map(|group| edits(group, true))
                .collect()
        } else {
            Vec::new()
        };
        // Save As and Copy go through the same edit gate as the tools: a picture whose
        // annotations failed to load is view-only, though its file itself may be written.
        let output = edit;
        let right = vec![
            edits(crate::annotation::Session::file_group(), edit),
            Group::new(vec![
                Item::button(
                    Hit::View(Tool::Save),
                    Some(glyph::SAVE_AS),
                    "Save As…",
                    false,
                    "Save As a PNG · Ctrl+S",
                )
                .enabled(output),
                Item::button(
                    Hit::View(Tool::Copy),
                    Some(glyph::COPY),
                    "Copy",
                    true,
                    "Copy · Ctrl+C",
                )
                .enabled(output),
            ]),
        ];
        Strip::layout(rect, Row { left, right })
    }

    /// The row above the picture: the colours and options of the tool in use or the selected
    /// object, and on the right what the selection allows. After a failed save its right side
    /// offers to discard the edits instead.
    fn options_row(&self, rect: Rect) -> Strip<Hit> {
        if !self.can_edit() {
            return Strip::layout(rect, Row::default());
        }
        let mut left: Vec<Group<Hit>> =
            vec![Group::new(vec![Item::caption(self.edit.options_caption())])];
        left.extend(
            self.edit
                .option_groups()
                .into_iter()
                .map(|g| edits(g, true)),
        );
        let right = if self.save_failure.is_some() {
            vec![Group::new(vec![Item::button(
                Hit::View(Tool::Reload),
                Some(glyph::RELOAD),
                "Discard my changes and reload",
                false,
                "Discard my changes and reload · Ctrl+R",
            )])]
        } else {
            vec![edits(self.edit.selection_group(true), true)]
        };
        Strip::layout(rect, Row { left, right })
    }

    /// The zoom controls at the right of the status line.
    fn zoom_row(&self, at: &EditorRects) -> Strip<Hit> {
        let scale = self.viewport.scale(at.canvas, self.rendered());
        let percent = format!("{:.0}%", scale * 100.);
        let w = 196_f32.min(at.status.w);
        let x = at.status.right() - S1 - w;
        let rect = Rect::new(x, at.status.y, w, FOOT);
        Strip::layout(
            rect,
            Row {
                left: Vec::new(),
                right: vec![Group::new(vec![
                    Item::icon(
                        Hit::View(Tool::ZoomOut),
                        glyph::ZOOM_OUT,
                        "Zoom out · Ctrl+−",
                    ),
                    Item::text(Hit::View(Tool::Fit), percent, "Fit to the window · Ctrl+0"),
                    Item::icon(Hit::View(Tool::ZoomIn), glyph::ZOOM, "Zoom in · Ctrl++"),
                ])],
            },
        )
    }

    fn strips(&self, at: &EditorRects) -> [Strip<Hit>; 3] {
        [
            self.tool_row(at.tools),
            self.options_row(at.options),
            self.zoom_row(at),
        ]
    }

    /// The toolbar item at a point, if it can be used.
    pub fn hit(&self, at: &EditorRects, x: f32, y: f32) -> Option<Hit> {
        self.strips(at).iter().find_map(|strip| strip.hit(x, y))
    }

    /// The item under the pointer that has a tip, for the tooltip.
    pub fn over(&self, at: &EditorRects, x: f32, y: f32) -> Option<Over<Hit>> {
        self.strips(at).iter().find_map(|strip| {
            let key = strip.hit(x, y)?;
            let (item, anchor) = strip.item(key)?;
            (!item.tip.is_empty()).then(|| Over {
                key,
                text: item.tip.clone(),
                anchor,
            })
        })
    }

    pub fn point(&self, canvas: Rect, (x, y): (f32, f32), clamp: bool) -> Option<[f32; 2]> {
        let image = self.rendered();
        let r = self.viewport.image_rect(canvas, image);
        if !clamp && !r.contains(x, y) {
            return None;
        }
        let crop = self.edit.document.crop;
        Some([
            ((x - r.x) * image.width as f32 / r.w).clamp(0., image.width as f32)
                + crop.map_or(0., |c| c.x as f32),
            ((y - r.y) * image.height as f32 / r.h).clamp(0., image.height as f32)
                + crop.map_or(0., |c| c.y as f32),
        ])
    }

    pub fn tolerance(&self, canvas: Rect) -> f32 {
        7. / self.viewport.scale(canvas, self.rendered())
    }

    pub fn pixel(&self, point: [f32; 2]) -> Option<[u8; 3]> {
        let crop = self.edit.document.crop;
        let x = (point[0] as u32).saturating_sub(crop.map_or(0, |c| c.x));
        let y = (point[1] as u32).saturating_sub(crop.map_or(0, |c| c.y));
        let image = self.rendered();
        if x >= image.width || y >= image.height {
            return None;
        }
        let at = ((y * image.width + x) * 4) as usize;
        let [r, g, b, a] = image.rgba[at..][..4].try_into().ok()?;
        (a != 0).then_some([r, g, b])
    }

    /// Whether Copy and Save As are offered, and if not, why.
    pub fn output(&self) -> Output {
        self.source.output()
    }

    /// The status line's last part: the reason the picture is view-only, else the last note.
    fn status(&self) -> String {
        match self.output() {
            Output::ViewOnly(reason) => format!(
                "View only: {}.",
                self.source
                    .view_only_reason()
                    .unwrap_or_else(|| reason.to_string())
            ),
            Output::Allowed => self
                .annotation_error
                .as_ref()
                .map_or_else(|| self.note.clone(), |error| format!("View only: {error}")),
        }
    }

    pub fn fit(&mut self) {
        self.viewport = Viewport::default();
    }

    pub fn zoom(&mut self, canvas: Rect, at: (f32, f32), factor: f32) {
        let scale = self.viewport.scale(canvas, self.rendered());
        let zoom = (scale * factor).clamp(scale.min(0.02), 8.);
        let ratio = zoom / scale;
        let (dx, dy) = (at.0 - canvas.cx(), at.1 - canvas.cy());
        self.viewport.pan = (
            dx + (self.viewport.pan.0 - dx) * ratio,
            dy + (self.viewport.pan.1 - dy) * ratio,
        );
        self.viewport.zoom = Some(zoom);
        self.clamp_pan(canvas);
    }

    pub fn drag(&mut self, at: Option<(f32, f32)>) {
        self.viewport.drag = at;
    }

    /// Whether the picture is being dragged, or an annotation on it.
    pub fn held(&self) -> bool {
        self.viewport.drag.is_some() || self.edit.active()
    }

    pub fn pan(&mut self, canvas: Rect, at: (f32, f32)) -> bool {
        let Some(last) = self.viewport.drag else {
            return false;
        };
        self.viewport.pan.0 += at.0 - last.0;
        self.viewport.pan.1 += at.1 - last.1;
        self.viewport.drag = Some(at);
        self.clamp_pan(canvas);
        true
    }

    fn clamp_pan(&mut self, canvas: Rect) {
        let placed = self.viewport.image_rect(canvas, self.rendered());
        let x = (canvas.w + placed.w) / 2. - 32.;
        let y = (canvas.h + placed.h) / 2. - 32.;
        self.viewport.pan.0 = self.viewport.pan.0.clamp(-x.max(0.), x.max(0.));
        self.viewport.pan.1 = self.viewport.pan.1.clamp(-y.max(0.), y.max(0.));
    }

    /// Draws the picture, the toolbars and the status line. `hover` is the toolbar item under
    /// the pointer.
    pub fn draw(&self, p: &mut Painter, look: &Look, at: &EditorRects, hover: Option<Hit>) {
        let pal = &look.pal;
        let canvas = at.canvas;
        p.fill(at.content, look.stage());
        let image = self.rendered();
        let placed = self.viewport.image_rect(canvas, image);
        let clip = p.clip(canvas);
        parts::lift(p, look, placed);
        paint_image(p, canvas, placed, image, look.stage());
        if let Some((low, high)) = self.edit.handle() {
            let scale = self.viewport.scale(canvas, image);
            let crop = self.edit.document.crop;
            let point = |[x, y]: [f32; 2]| {
                (
                    placed.x + (x - crop.map_or(0., |c| c.x as f32)) * scale,
                    placed.y + (y - crop.map_or(0., |c| c.y as f32)) * scale,
                )
            };
            let (x, y) = point(low);
            let (right, bottom) = point(high);
            p.frame_dashed(
                Rect::new(x, y, (right - x).max(1.), (bottom - y).max(1.)),
                0.,
                1.,
                3.,
                2.,
                pal.accent,
            );
            p.rbox(Rect::new(right - 4., bottom - 4., 8., 8.), 1., pal.accent);
        }
        p.restore(clip);
        // A line closes the options off the stage, another the stage off the status line.
        let (x, w) = (at.content.x, at.content.w);
        parts::hline(p, pal.line, x, at.content.y - 1., w);
        parts::hline(p, pal.line, x, at.status.y, w);
        for strip in self.strips(at) {
            strip.draw(p, pal, hover, None);
        }
        let detail = format!(
            "{} × {}   PNG   {}",
            image.width,
            image.height,
            self.status()
        );
        let x = at.status.x + S4 - 1.;
        let room = self.zoom_row(at).rect().x - S4 - x;
        p.text(
            Face::Ui,
            T_META,
            x,
            at.status.cy(),
            &detail,
            pal.muted,
            room.max(0.),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::deliver::{output_pixels, save};
    use super::super::shell::{View, Words};
    use super::super::{grid, library::DECODE_GATE, outgoing, thumbnails};
    use super::*;

    #[test]
    fn a_save_conflict_keeps_the_edits_and_never_loops_on_close() {
        use crate::annotation::{Command, Tool as Pen};
        let directory = crate::annotation::TestDirectory::new("conflict");
        let library = directory.path().join("library");
        let bounds = mdcap_model::geom::Rect::new(0, 0, 40, 30);
        let stored = mdcap_library::store(
            &library,
            &mdcap_library::Shot {
                time_ms: 10,
                fields: mdcap_model::names::Fields {
                    year: 2026,
                    month: 12,
                    day: 11,
                    ..Default::default()
                },
                bounds,
                pointer: None,
                displays: "",
                coverage: &[bounds],
                cursor: None,
            },
            &vec![0x00405060; 40 * 30],
        )
        .unwrap();
        mdcap_library::finish(
            &library,
            &stored,
            Some(bounds),
            "confirmed-key",
            None,
            "gdi",
            &[
                "selection_rounding=none".into(),
                "picture_file=original.png".into(),
            ],
        )
        .unwrap();
        let open = || {
            let (image, source) = mdcap_library::load_stored_screenshot(&library, &stored).unwrap();
            Viewer::new(image, source)
        };
        let draw = |viewer: &mut Viewer, to: [f32; 2]| {
            viewer.edit.command(Command::Tool(Pen::Line));
            viewer.edit.press([2., 2.], 5.);
            viewer.edit.moved(to, false);
            viewer.edit.release();
            viewer.render().unwrap();
        };
        // Two windows open the same capture and both draw.
        let (mut mine, mut theirs) = (open(), open());
        draw(&mut theirs, [30., 20.]);
        let saved = mdcap_library::annotations::save(
            &library,
            &theirs.source,
            &theirs.saved,
            &theirs.edit.document,
        );
        super::super::editor::log_annotation_save(&library, &theirs.source, &saved);
        saved.unwrap();
        draw(&mut mine, [10., 25.]);
        let edits = mine.edit.document.clone();
        assert!(mine.may_save());
        let refused = mdcap_library::annotations::save(
            &library,
            &mine.source,
            &mine.saved,
            &mine.edit.document,
        );
        super::super::editor::log_annotation_save(&library, &mine.source, &refused);
        // One line per save: the lock time of the one that published, the reason of the other.
        let log = std::fs::read_to_string(library.join("log").join("annotation-save.log")).unwrap();
        let lines: Vec<_> = log.lines().collect();
        let id = stored.id.to_text();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(
            lines[0].starts_with(&format!("annotation_save id={id} lock_held_us=")),
            "{log}"
        );
        assert!(
            lines[1].starts_with(&format!("annotation_save id={id} failed:")),
            "{log}"
        );
        let error = refused.unwrap_err();
        assert!(mdcap_library::annotations::is_conflict(&error));
        mine.save_failed(true, &error.to_string(), false);
        assert_eq!(mine.edit.document, edits);
        assert!(mine.dirty() && mine.conflicted());
        // The same save is not started again, whatever asks for it.
        assert!(!mine.may_save());
        assert!(mine.note.contains("Discard my changes and reload"));
        // The explicit way out is offered where the pointer can reach it.
        let window = shell::shell(1200., 800., View::Editor, Words::default());
        let at = layout(&window, 0.);
        let (_, button) = mine
            .options_row(at.options)
            .item(Hit::View(Tool::Reload))
            .unwrap();
        assert_eq!(
            mine.hit(&at, button.cx(), button.cy()),
            Some(Hit::View(Tool::Reload))
        );
        assert!(!matches!(
            theirs.hit(&at, button.cx(), button.cy()),
            Some(Hit::View(Tool::Reload))
        ));
        // Closing: told once, then it closes without the edits and without another save.
        assert!(!mine.close_requested());
        assert!(mine.note.contains("Close again"));
        assert_eq!(mine.edit.document, edits);
        assert!(mine.close_requested());
        assert!(!mine.dirty() && mine.save_failure.is_none());
        assert_ne!(mine.edit.document, edits);

        // The other way out: discard and reload shows the other window's revision.
        let mut mine = open();
        assert_eq!(mine.saved, theirs.edit.document);
        draw(&mut mine, [5., 5.]);
        mine.save_failed(true, "conflict", false);
        mine.abandon_edits();
        assert!(!mine.dirty() && !mine.conflicted());
        assert_eq!(mine.edit.document, theirs.edit.document);
        assert!(mine.close_requested());

        // A failure that is not a conflict is tried again; one that fails a close is not
        // repeated behind the user's back either.
        draw(&mut mine, [8., 12.]);
        mine.save_failed(false, "disk full", false);
        assert!(mine.may_save() && mine.close_requested() && mine.dirty());
        mine.save_failed(false, "disk full", true);
        assert!(mine.note.contains("Close again to discard"));
        assert!(mine.close_requested() && !mine.dirty());
    }

    #[test]
    fn annotated_handoffs_match_the_compositor() {
        use crate::annotation::{file_formats, note_thumbnail, picture_formats};
        use mdcap_clip::FormatId;
        use mdcap_library::annotations::{self, Document, Geometry, Object};
        use mdcap_model::{geom::Rect as Area, names::Fields};
        use std::fs;

        let directory = crate::annotation::TestDirectory::new("handoff");
        let root = directory.path();
        let library = root.join("library");
        let bounds = Area::new(-23, 15, 340, 186);
        let fields = Fields {
            year: 2026,
            month: 12,
            day: 11,
            width: 340,
            height: 186,
            ..Fields::default()
        };
        let stored = mdcap_library::store(
            &library,
            &mdcap_library::Shot {
                time_ms: 10,
                fields: fields.clone(),
                bounds,
                pointer: None,
                displays: "",
                coverage: &[Area::new(-23, 15, 337, 186)],
                cursor: None,
            },
            &vec![0x0072a5b2; 340 * 186],
        )
        .unwrap();
        mdcap_library::finish(
            &library,
            &stored,
            Some(bounds),
            "confirmed-key",
            None,
            "gdi",
            &[
                "selection_rounding=none".into(),
                "picture_file=original.png".into(),
            ],
        )
        .unwrap();
        let (base, source) = mdcap_library::load_stored_screenshot(&library, &stored).unwrap();
        let document = Document {
            crop: None,
            objects: vec![Object {
                colour: [231, 17, 42],
                shape: Geometry::Arrow {
                    from: [5., 40.],
                    to: [300., 153.],
                    width: 8.,
                },
            }],
        };
        annotations::save(&library, &source, &Document::default(), &document).unwrap();
        let expected = annotations::composite(base.clone(), &document).unwrap();
        let png = mdcap_library::png(&expected).unwrap();
        let (_, source) = mdcap_library::load_stored_screenshot(&library, &stored).unwrap();
        let viewer = Viewer::new(base, source);
        assert_eq!(viewer.rendered().rgba, expected.rgba);
        let prepared =
            output_pixels(&library, &viewer.source, Some((&viewer.image, &document))).unwrap();
        let outbound = prepared.image();
        let outbound_png = mdcap_library::png(outbound).unwrap();
        let formats = picture_formats(outbound, outbound_png.clone()).unwrap();
        assert_eq!(formats[0], (FormatId::Png, png.clone()));
        let expected_pixels =
            mdcap_clip::Pixels::new(expected.width, expected.height, &expected.rgba).unwrap();
        assert_eq!(
            formats[1],
            (FormatId::DibV5, mdcap_clip::dibv5(&expected_pixels))
        );
        assert_eq!(
            formats[2],
            (FormatId::Dib, mdcap_clip::dib(&expected_pixels))
        );
        let save_as = root.join("Save As.png");
        save(outbound, &save_as, &library, false).unwrap();
        assert_eq!(fs::read(save_as).unwrap(), png);
        let folder_copy =
            mdcap_library::save(&library, &root.join("Pictures"), &fields, &outbound_png).unwrap();
        assert_eq!(fs::read(folder_copy).unwrap(), png);
        let staged =
            mdcap_library::handoff::stage(&library, &prepared, &|| Ok(Vec::new())).unwrap();
        let prepared = staged.path();
        assert!(prepared.starts_with(library.join(mdcap_library::handoff::DIR)));
        let formats = file_formats(prepared).unwrap();
        assert_eq!(formats[0].0, FormatId::HDrop);
        let words: Vec<_> = formats[0].1[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .take_while(|word| *word != 0)
            .collect();
        let path = String::from_utf16(&words).unwrap();
        assert_eq!(fs::read(path).unwrap(), png);
        assert_eq!(fs::read(prepared).unwrap(), png);
        let entry = viewer.source.entry();
        let aspect = expected.width as f32 / expected.height as f32;
        let want = grid::want(entry.capture.id, aspect, 1.);
        let job = thumbnails::Job::new(entry.clone(), want);
        let mut thumb = thumbnails::make(&job, &DECODE_GATE).unwrap();
        let cut = grid::cut_thumbnail(&expected, want).unwrap();
        assert_eq!(thumb.image.rgba, cut.rgba);
        // The file a drag offers is refused once its pixels are not the thumbnail's.
        let now = output_pixels(&library, &viewer.source, None).unwrap();
        assert!(outgoing::is_seen(&now, &thumb).unwrap());
        thumb.image = std::sync::Arc::new(viewer.image.scaled(1, 1).unwrap());
        assert!(!outgoing::is_seen(&now, &thumb).unwrap());
        let quiet = note_thumbnail(outbound).unwrap();
        assert_eq!(quiet.rgba, expected.scaled_to_fit(308, 171).unwrap().rgba);
        drop(viewer);
    }

    #[test]
    fn a_view_only_screenshot_shows_its_reason_and_offers_no_output() {
        use mdcap_model::{geom::Rect as Area, names::Fields};
        let directory = crate::annotation::TestDirectory::new("view-only");
        let root = directory.path().to_path_buf();
        let bounds = Area::new(0, 0, 2, 1);
        let shot = mdcap_library::Shot {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 11,
                ..Fields::default()
            },
            bounds,
            pointer: None,
            displays: "",
            coverage: &[bounds],
            cursor: None,
        };
        let stored = mdcap_library::store(&root, &shot, &[0x010203, 0x040506]).unwrap();
        let load = || {
            let entry = mdcap_library::history(&root).unwrap().entries.remove(0);
            let (image, source) = mdcap_library::load_screenshot(&entry, &|| Ok(())).unwrap();
            Viewer::new(image, source)
        };
        // Not confirmed yet: the whole original, to look at only.
        let mut unused = load();
        unused.note = "Copied".into();
        assert!(matches!(unused.output(), Output::ViewOnly(_)));
        assert_eq!(
            unused.status(),
            "View only: no selection was confirmed for this screenshot."
        );
        let rounding = ["selection_rounding=none".to_string()];
        let crop = Area::new(1, 0, 1, 1);
        mdcap_library::finish(&root, &stored, Some(crop), "copied", None, "sdr", &rounding)
            .unwrap();
        let mut confirmed = load();
        assert_eq!(confirmed.output(), Output::Allowed);
        assert_eq!(confirmed.image.rgba, [4, 5, 6, 255]);
        confirmed.note = "Copied".into();
        assert_eq!(confirmed.status(), "Copied");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_editors_parts_follow_each_other_down_the_card() {
        for (w, h) in [(560., 360.), (720., 520.), (1120., 740.), (1720., 960.)] {
            let s = shell::shell(w, h, View::Editor, Words::default());
            for notices in [0., 70., 2000.] {
                let at = layout(&s, notices);
                assert_eq!(at.tools.cy(), shell::bar(s.card).cy());
                assert!(at.tools.x >= s.back.map_or(s.card.x, Rect::right));
                assert!(at.options.y >= shell::bar(s.card).bottom());
                assert!(at.content.y >= at.options.bottom());
                assert!(at.canvas.y >= at.content.y && at.canvas.h >= 0.);
                assert_eq!(at.canvas.bottom(), at.status.y);
                assert_eq!(at.status.bottom(), h);
                for r in [at.tools, at.options, at.canvas, at.status] {
                    assert!(r.x >= s.card.x && r.right() <= w && r.w > 0.);
                }
            }
            let moved = layout(&s, 70.).canvas.y - layout(&s, 0.).canvas.y;
            assert_eq!(moved, 70., "the picture is fitted under the info bars");
        }
    }
}
