use super::{CaptureId, Face, Painter, Palette, Rect, chrome};
use mdcap_draw::toolbar::{self, Group, Item, Row, Strip};
use mdcap_library::{HistoryEntry, Output};
use mdcap_model::journal::CaptureKind;
use mdshared_text::{bitmap::Bitmap, image::Image};
use mdshared_ui::{glyph, tooltip::Over};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use windows::{
    Win32::Foundation::HWND,
    Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    },
    core::{PWSTR, w},
};

pub(super) const WIDTH: f32 = 156.;
pub(super) const TOP: f32 = chrome::TITLE_H + 44.;
const ROW: f32 = 104.;
const FOOT: f32 = 29.;

/// How many screenshot decodes the window runs at once, the selected capture's and the
/// thumbnails' together. Each can hold a full crop in memory, so this bounds the worst case
/// however fast the user moves through the strip.
const DECODES: usize = 2;

/// The window's decode permits.
pub(super) static DECODE_GATE: DecodeGate = DecodeGate::new(DECODES);

/// A counting gate whose waiters give up when their work is cancelled.
///
/// A load takes a permit before it opens a capture's pixels and holds it until the pixels are
/// decoded or the load is abandoned. A load that was superseded while it waited never starts.
pub(super) struct DecodeGate {
    free: Mutex<usize>,
    freed: Condvar,
}

/// One decode's place at the gate, given back when dropped.
pub(super) struct Permit<'a>(&'a DecodeGate);

impl DecodeGate {
    pub const fn new(permits: usize) -> Self {
        Self {
            free: Mutex::new(permits),
            freed: Condvar::new(),
        }
    }

    /// Wait for a permit. `None` once `cancel` is set, without having taken one.
    pub fn acquire(&self, cancel: &AtomicBool) -> Option<Permit<'_>> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if *free > 0 {
                *free -= 1;
                return Some(Permit(self));
            }
            // A cancelled waiter is not woken by anyone, so it looks again by itself.
            free = self
                .freed
                .wait_timeout(free, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0.freed.notify_one();
    }
}

/// The one batch of thumbnail jobs that may be running.
///
/// A batch is started only when none is recorded here, and the record is cleared only by the
/// batch's own report, which its worker always sends, cancelled or not. So two batches never
/// run together, and a history refresh cancels the running batch without forgetting it.
pub(super) struct ThumbnailBatch {
    pub id: u64,
    /// The history revision its jobs were read from; results for another revision are dropped.
    pub revision: u64,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(super) struct History {
    pub entries: Vec<HistoryEntry>,
    pub error: Option<String>,
    /// Unreadable journal lines in the snapshot: the Repair library button shows for them.
    pub damaged: usize,
    /// The journal's stamp when the snapshot was read; see [`History::unchanged`].
    pub stamp: Option<mdcap_library::JournalStamp>,
    pub has_snapshot: bool,
    pub revision: u64,
    pub reading: bool,
    pub refresh_requested: bool,
    /// Finished thumbnails with the entry each was made from. `None` is a placeholder.
    pub thumbnails: HashMap<CaptureId, (HistoryEntry, Option<Thumbnail>)>,
    pub batch: Option<ThumbnailBatch>,
    pub batches: u64,
    offset: usize,
}

impl History {
    fn visible(h: f32) -> usize {
        (((h - TOP - FOOT) / ROW).floor() as usize).max(1)
    }

    /// Whether the journal still is the one the snapshot was read from, so reading it again
    /// would list the same captures. `now` is the journal's stamp at this moment; an
    /// unreadable stamp never counts as unchanged.
    pub fn unchanged(&self, now: io::Result<Option<mdcap_library::JournalStamp>>) -> bool {
        self.has_snapshot && !self.reading && now.is_ok_and(|now| now == self.stamp)
    }

    /// The Repair library button, shown beside "Recent" while the journal has damage.
    pub fn repair_button() -> Rect {
        Rect::new(70., chrome::TITLE_H + 10., WIDTH - 78., 24.)
    }

    /// Take a fresh snapshot. Thumbnails stay for entries that did not change; a placeholder
    /// is forgotten so a file that has since appeared is tried again. The running batch read
    /// the old snapshot: it is cancelled, and stays recorded until it reports.
    pub fn replace(&mut self, entries: Vec<HistoryEntry>) {
        self.revision += 1;
        self.has_snapshot = true;
        self.thumbnails.retain(|id, (from, image)| {
            image.is_some()
                && entries
                    .iter()
                    .any(|entry| entry.capture.id == *id && entry == from)
        });
        self.entries = entries;
        if let Some(batch) = &self.batch {
            batch.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The visible entries without a thumbnail, as a new batch; `None` while a batch runs or
    /// when nothing is missing.
    pub fn next_batch(&mut self, h: f32) -> Option<(u64, Arc<AtomicBool>, Vec<HistoryEntry>)> {
        if self.batch.is_some() {
            return None;
        }
        let page = self.page(h);
        let jobs: Vec<_> = page
            .iter()
            .filter(|entry| !self.thumbnails.contains_key(&entry.capture.id))
            .cloned()
            .collect();
        if jobs.is_empty() {
            return None;
        }
        if self.thumbnails.len() > 128 {
            let keep: Vec<_> = page.iter().map(|entry| entry.capture.id).collect();
            self.thumbnails.retain(|id, _| keep.contains(id));
        }
        self.batches += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.batch = Some(ThumbnailBatch {
            id: self.batches,
            revision: self.revision,
            cancel: Arc::clone(&cancel),
        });
        Some((self.batches, cancel, jobs))
    }

    /// A batch reported. Its results are kept when they were made from the current snapshot.
    /// False for a report that is not the running batch's.
    pub fn finish_batch(
        &mut self,
        id: u64,
        results: Vec<(HistoryEntry, Option<Thumbnail>)>,
    ) -> bool {
        if self.batch.as_ref().is_none_or(|batch| batch.id != id) {
            return false;
        }
        let batch = self.batch.take().expect("checked above");
        if batch.revision == self.revision {
            self.thumbnails.extend(
                results
                    .into_iter()
                    .map(|(entry, image)| (entry.capture.id, (entry, image))),
            );
        }
        true
    }

    pub fn page(&self, h: f32) -> &[HistoryEntry] {
        let start = self
            .offset
            .min(self.entries.len().saturating_sub(Self::visible(h)));
        &self.entries[start..(start + Self::visible(h)).min(self.entries.len())]
    }

    pub fn scroll(&mut self, h: f32, delta: isize) {
        let max = self.entries.len().saturating_sub(Self::visible(h));
        self.offset = self.offset.min(max).saturating_add_signed(delta).min(max);
    }

    pub fn reveal(&mut self, h: f32, id: CaptureId) {
        if let Some(index) = self.entries.iter().position(|entry| entry.capture.id == id) {
            let visible = Self::visible(h);
            self.offset = self
                .offset
                .min(index)
                .max((index + 1).saturating_sub(visible));
        }
    }

    pub fn hit(&self, h: f32, x: f32, y: f32) -> Option<CaptureId> {
        if x >= WIDTH || y < TOP || y >= h - FOOT {
            return None;
        }
        self.page(h)
            .get(((y - TOP) / ROW) as usize)
            .map(|entry| entry.capture.id)
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, h: f32, selected: Option<CaptureId>) {
        let pane = Rect::new(0., TOP, WIDTH, (h - TOP - FOOT).max(0.));
        p.fill(pane, pal.bar);
        p.fill(Rect::new(WIDTH - 1., TOP, 1., pane.h), pal.line);
        let clip = p.clip(pane);
        for (i, entry) in self.page(h).iter().enumerate() {
            let capture = &entry.capture;
            let r = Rect::new(16., TOP + 9. + i as f32 * ROW, 124., 72.);
            if Some(capture.id) == selected {
                p.rbox(r.inset(-3.), 7., pal.accent);
            }
            p.rbox(r, 4., pal.field);
            let recording = capture.kind == CaptureKind::Recording;
            if let Some((_, Some(thumbnail))) = self.thumbnails.get(&capture.id) {
                let thumbnail = &thumbnail.image;
                let aspect = thumbnail.width as f32 / thumbnail.height as f32;
                let width = r.w.min(r.h * aspect);
                let height = width / aspect;
                paint_image(
                    p,
                    r,
                    Rect::new(r.cx() - width / 2., r.cy() - height / 2., width, height),
                    thumbnail,
                    pal.field,
                );
            } else {
                let label = if entry.directory.is_none() {
                    "Missing files"
                } else if recording {
                    "Recording"
                } else {
                    "Screenshot"
                };
                p.text_center(Face::Ui, 12., r, label, pal.muted);
            }
            if let Some(finished) = &capture.finished {
                let seconds = finished.duration_ms / 1000;
                let label = format!("{}:{:02}", seconds / 60, seconds % 60);
                let plate = Rect::new(r.right() - 49., r.bottom() - 21., 45., 17.);
                p.rbox(plate, 4., mdshared_ui::gfx::rgb(0x16181c));
                p.text_center(
                    Face::Semibold,
                    11.,
                    plate,
                    &label,
                    mdshared_ui::gfx::rgb(0xffffff),
                );
            }
            let when = mdcap_library::local_fields(capture.time_ms).map_or_else(
                |_| capture.id.to_text(),
                |f| format!("{:02}/{:02}  {:02}:{:02}", f.day, f.month, f.hour, f.minute),
            );
            p.text(
                Face::Ui,
                11.5,
                r.x + 2.,
                r.bottom() + 11.,
                &when,
                pal.text,
                r.w,
            );
        }
        p.restore(clip);
        if self.entries.len() > Self::visible(h) {
            let fraction = Self::visible(h) as f32 / self.entries.len() as f32;
            let position = self.offset.min(self.entries.len() - Self::visible(h)) as f32
                / self.entries.len() as f32;
            p.rbox(
                Rect::new(
                    WIDTH - 7.,
                    TOP + pane.h * position,
                    3.,
                    (pane.h * fraction).max(8.),
                ),
                2.,
                pal.muted,
            );
        }
    }
}

/// One strip thumbnail. A screenshot's is decoded under a permit of `gate` and stops between
/// rows once `cancel` is set; a recording's is a small bounded file.
#[derive(Clone)]
pub(super) struct Thumbnail {
    pub image: Image,
    pub base: Option<mdcap_library::annotations::BaseDigest>,
}

pub(super) fn thumbnail(
    root: &Path,
    entry: &HistoryEntry,
    gate: &DecodeGate,
    cancel: &AtomicBool,
) -> Option<Thumbnail> {
    let (picture, base) = if entry.capture.kind == CaptureKind::Recording {
        (mdcap_library::thumbnail_picture(entry).ok()?, None)
    } else {
        let _permit = gate.acquire(cancel)?;
        let source = mdcap_library::screenshot_source(entry).ok()?;
        let verified = mdcap_library::annotations::output_checked(root, &source, None, &|| {
            super::check_load(cancel)
        })
        .ok()?;
        let base = verified.base_digest().ok();
        (verified.into_image(), base)
    };
    Some(Thumbnail {
        image: picture.scaled_to_fit(248, 144)?,
        base,
    })
}

/// Run a batch's jobs in order, stopping at the first one that finds the batch cancelled.
pub(super) fn thumbnails(
    jobs: Vec<HistoryEntry>,
    cancel: &AtomicBool,
    mut make: impl FnMut(&HistoryEntry) -> Option<Thumbnail>,
) -> Vec<(HistoryEntry, Option<Thumbnail>)> {
    let mut results = Vec::with_capacity(jobs.len());
    for entry in jobs {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let image = make(&entry);
        // A job cut short by the cancellation has no result, not an empty one.
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        results.push((entry, image));
    }
    results
}

fn paint_image(p: &mut Painter, clip: Rect, placed: Rect, image: &Image, background: [u8; 3]) {
    let (left, top, right, bottom) = p.dev_rect(clip);
    let (x, y, x1, y1) = p.dev_rect(placed);
    let left = left.max(x);
    let top = top.max(y);
    let right = right.min(x1);
    let bottom = bottom.min(y1);
    if left >= right || top >= bottom {
        return;
    }
    let mut bitmap = Bitmap::new((right - left) as u32, (bottom - top) as u32);
    bitmap.clear(background);
    bitmap.image(
        &image.rgba,
        image.width,
        image.height,
        (x - left) as f32,
        (y - top) as f32,
        (x1 - x) as f32,
        (y1 - y) as f32,
    );
    p.blit(&bitmap, 0, bottom - top, left, top);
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
    /// Pin the saved picture to the screen.
    Pin,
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
    /// The text mode, while it is on.
    pub text: Option<crate::recognise::TextMode>,
    /// The lines Redact all did not cover for certain, marked until the user has covered them.
    pub leftover: Option<crate::recognise::Leftover>,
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
            text: None,
            leftover: None,
        };
        if let Err(error) = viewer.render() {
            viewer.annotation_error = Some(error.to_string());
        }
        viewer
    }

    pub fn can_edit(&self) -> bool {
        self.output() == Output::Allowed && self.annotation_error.is_none()
    }

    /// Shows or hides the pointer that was stored with the screenshot.
    pub fn toggle_pointer(&mut self) {
        self.edit.picture = Some([self.image.width as f32, self.image.height as f32]);
        self.edit.toggle_pointer(|| {
            mdcap_library::annotations::pointer::stored(&self.source)
                .map_err(|error| error.to_string())
        });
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

    /// Answers the updater's request to close the window. It is neither of the two closes that
    /// give edits up: whatever the user was told before, they are told again on their own next
    /// close. A save that can still succeed is tried once more, as by any close.
    pub fn update_requested(&mut self) -> bool {
        self.discard_on_close = false;
        if self.conflicted() {
            self.note = "Your changes conflict with another window and are not saved, so mdcap \
                         stays open. Use \"Discard my changes and reload\", then close it to \
                         update."
                .into();
            return false;
        }
        true
    }

    /// Gives up the unsaved edits: the viewer shows the last revision it saved or loaded.
    pub fn abandon_edits(&mut self) {
        self.text = None;
        self.leftover = None;
        self.edit = crate::annotation::Session::new(self.saved.clone());
        self.save_failure = None;
        self.discard_on_close = false;
        let _ = self.render();
    }

    pub fn rendered(&self) -> &std::sync::Arc<Image> {
        self.preview.image().unwrap_or(&self.image)
    }

    /// The row under the title: the tools, Undo and Redo on the left; the file handoff,
    /// Save As and Copy on the right. A view-only picture shows the right side disabled.
    fn tool_row(&self, w: f32) -> Strip<Hit> {
        let edit = self.can_edit();
        let rect = Rect::new(
            WIDTH,
            chrome::TITLE_H + 2.,
            (w - WIDTH - 4.).max(0.),
            toolbar::ROW,
        );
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
            // No key: `P` shows the pointer here.
            edits(
                crate::annotation::Session::pin_group("Pin to the screen"),
                edit,
            ),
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
    fn options_row(&self, w: f32) -> Strip<Hit> {
        let rect = Rect::new(WIDTH, TOP, (w - WIDTH - 4.).max(0.), toolbar::ROW);
        if !self.can_edit() {
            return Strip::layout(rect, Row::default());
        }
        if let Some(text) = &self.text {
            let (left, right) = text.groups();
            let row = |groups: Vec<_>| groups.into_iter().map(|g| edits(g, true)).collect();
            return Strip::layout(
                rect,
                Row {
                    left: row(left),
                    right: row(right),
                },
            );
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
    fn zoom_row(&self, w: f32, h: f32) -> Strip<Hit> {
        let canvas = Self::canvas(w, h);
        let percent = format!(
            "{:.0}%",
            self.viewport.scale(canvas, self.rendered()) * 100.
        );
        let rect = Rect::new((w - 200.).max(0.), h - FOOT, 196.0_f32.min(w), FOOT);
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

    fn strips(&self, w: f32, h: f32) -> [Strip<Hit>; 3] {
        [self.tool_row(w), self.options_row(w), self.zoom_row(w, h)]
    }

    /// The toolbar item at a point, if it can be used.
    pub fn hit(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Hit> {
        self.strips(w, h).iter().find_map(|strip| strip.hit(x, y))
    }

    /// The item under the pointer that has a tip, for the tooltip.
    pub fn over(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Over<Hit>> {
        self.strips(w, h).iter().find_map(|strip| {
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

    /// Where the picture is in the window.
    pub fn placed(&self, canvas: Rect) -> Rect {
        self.viewport.image_rect(canvas, self.rendered())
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

    pub fn canvas(w: f32, h: f32) -> Rect {
        let top = TOP + toolbar::ROW + 1.;
        Rect::new(WIDTH, top, (w - WIDTH).max(0.), (h - top - FOOT).max(0.))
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
    pub fn draw(&self, p: &mut Painter, pal: &Palette, w: f32, h: f32, hover: Option<Hit>) {
        let canvas = Self::canvas(w, h);
        let image = self.rendered();
        let placed = self.viewport.image_rect(canvas, image);
        let clip = p.clip(canvas);
        p.shadow(placed, 0., pal.dark);
        paint_image(p, canvas, placed, image, pal.field);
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
        self.draw_text_marks(p, canvas);
        p.restore(clip);
        // The options row continues the tool row's band; a line closes both off the canvas.
        p.fill(Rect::new(WIDTH, TOP, w - WIDTH, toolbar::ROW), pal.bar);
        p.fill(
            Rect::new(WIDTH, TOP + toolbar::ROW, w - WIDTH, 1.),
            pal.line,
        );
        let status = Rect::new(0., h - FOOT, w, FOOT);
        p.fill(status, pal.bar);
        for strip in self.strips(w, h) {
            strip.draw(p, pal, hover, None);
        }
        let detail = format!(
            "{} × {}   PNG   {}",
            image.width,
            image.height,
            self.status()
        );
        let room = self.zoom_row(w, h).rect().x - 32.;
        p.text(
            Face::Ui,
            12.,
            16.,
            status.cy(),
            &detail,
            pal.muted,
            room.max(0.),
        );
    }
}

pub(super) fn copy(image: &Image) -> Result<(), String> {
    let png = mdcap_library::png(image).map_err(|e| e.to_string())?;
    mdcap_capture::publish_clipboard(&crate::annotation::picture_formats(image, png)?)
        .map_err(|e| e.to_string())
}

pub(super) fn output_pixels(
    root: &Path,
    source: &mdcap_library::ScreenshotSource,
    expected: Option<(&Image, &mdcap_library::annotations::Document)>,
) -> io::Result<mdcap_library::annotations::VerifiedOutput> {
    let cancel = AtomicBool::new(false);
    let _permit = DECODE_GATE
        .acquire(&cancel)
        .expect("output is not cancellable");
    mdcap_library::annotations::output_checked(root, source, expected, &|| Ok(()))
}

pub(super) fn copy_colour(value: &str) -> Result<(), String> {
    mdcap_capture::publish_clipboard(&mdcap_clip::Formats::text(value)).map_err(|e| e.to_string())
}

pub(super) fn copy_text(text: &str) -> Result<(), String> {
    mdcap_capture::publish_clipboard(&mdcap_clip::Formats::text(text)).map_err(|e| e.to_string())
}

/// Stages the outgoing file in the library's handoff area and offers it. The file is
/// pinned against the sweeper until the clipboard names it, or until the shell's drag loop
/// has returned.
pub(super) fn handoff(
    root: &Path,
    prepared: &mdcap_library::annotations::VerifiedOutput,
    drag: bool,
) -> Result<String, String> {
    let staged = mdcap_library::handoff::stage(root, prepared, &crate::annotation::advertised)
        .map_err(|e| e.to_string())?;
    if drag {
        mdcap_capture::drag_file(staged.path()).map_err(|e| e.to_string())?;
        Ok("File offered to the drop target".into())
    } else {
        crate::annotation::copy_file(staged.path())?;
        Ok("Copied as file".into())
    }
}

/// The Save As destination and whether the user agreed to replace a file that is there.
///
/// The dialog asks before an existing file is chosen and adds `.png` to a name without an
/// extension. The name is then used exactly as the dialog returned it: a name with another
/// extension is refused instead of being quietly renamed to a file the dialog never asked
/// about.
pub(super) fn chosen(path: PathBuf) -> io::Result<(PathBuf, bool)> {
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
    {
        return Err(io::Error::other(
            "mdcap saves screenshots as PNG. Use a name ending in .png",
        ));
    }
    let replace = path.exists();
    Ok((path, replace))
}

/// Ask for a folder: the Settings page's "Choose folder" for copies that wait for the user.
/// `None` when the dialog was dismissed or no file-system folder was picked.
pub(super) fn choose_folder(parent: HWND, title: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        Win32::UI::Shell::{
            BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, ILFree, SHBrowseForFolderW,
            SHGetPathFromIDListW,
        },
        core::PCWSTR,
    };
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mut name = [0u16; 260];
    let info = BROWSEINFOW {
        hwndOwner: parent,
        pszDisplayName: PWSTR(name.as_mut_ptr()),
        lpszTitle: PCWSTR(title.as_ptr()),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        ..Default::default()
    };
    // SAFETY: the modal dialog runs on the UI thread (OLE is initialised there), with a live
    // owner and buffers that outlive the call.
    let picked = unsafe { SHBrowseForFolderW(&info) };
    if picked.is_null() {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `picked` came from the dialog above and is freed once, here.
    let ok = unsafe { SHGetPathFromIDListW(picked, &mut path) }.as_bool();
    unsafe { ILFree(Some(picked)) };
    let len = path
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(path.len());
    (ok && len > 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&path[..len])))
}

/// Ask where to export a recording, for the editor when no verified recording folder is
/// known. `None` when the dialog was dismissed.
pub(super) fn choose_export_path(parent: HWND, name: &str) -> io::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = vec![0u16; 32768];
    for (slot, unit) in buffer
        .iter_mut()
        .zip(name.encode_utf16().take(240).filter(|unit| *unit != 0))
    {
        *slot = unit;
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: parent,
        lpstrFilter: w!("MP4 video\0*.mp4\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("mp4"),
        Flags: OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT,
        ..Default::default()
    };
    // SAFETY: The modal dialog runs on the UI thread, with a live owner and output buffer.
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        let code = unsafe { CommDlgExtendedError() }.0;
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("Save dialog error {code}")))
        };
    }
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(
        &buffer[..len],
    ))))
}

pub(super) fn choose_path(parent: HWND, id: CaptureId) -> io::Result<Option<(PathBuf, bool)>> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = vec![0u16; 32768];
    let name = format!("mdcap-{}.png", id.to_text());
    for (slot, unit) in buffer.iter_mut().zip(name.encode_utf16()) {
        *slot = unit;
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: parent,
        lpstrFilter: w!("PNG image\0*.png\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("png"),
        Flags: OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT,
        ..Default::default()
    };
    // SAFETY: The modal dialog runs on the UI thread, with a live owner and output buffer.
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        let code = unsafe { CommDlgExtendedError() }.0;
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("Save dialog error {code}")))
        };
    }
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    chosen(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len]))).map(Some)
}

/// [`choose_path`] for a process without a main window, on a worker thread of its own.
pub(crate) fn choose_path_alone(id: CaptureId) -> io::Result<Option<(PathBuf, bool)>> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    // SAFETY: the shell parts of the dialog need an apartment, which this thread enters and
    // leaves once.
    let entered = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let chosen = choose_path(HWND::default(), id);
    if entered {
        // SAFETY: balances the call above.
        unsafe { CoUninitialize() };
    }
    chosen
}

pub(crate) fn save(image: &Image, path: &Path, library: &Path, replace: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Choose a destination folder"))?
        .canonicalize()?;
    if parent.starts_with(library.canonicalize()?) {
        return Err(io::Error::other(
            "Choose a folder outside the mdcap library",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("Choose a file name"))?;
    mdcap_library::save_png_as_from(library, &parent.join(name), image, replace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::journal::Capture;

    #[test]
    fn save_as_keeps_the_chosen_name_and_refuses_another_extension() {
        let dir = std::env::temp_dir().join(format!("mdcap-chosen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fresh = dir.join("Shot.PNG");
        assert_eq!(chosen(fresh.clone()).unwrap(), (fresh.clone(), false));
        std::fs::write(&fresh, b"x").unwrap();
        // The dialog asked about this very file, so replacing it is the user's choice.
        assert_eq!(chosen(fresh.clone()).unwrap(), (fresh, true));
        assert!(chosen(dir.join("shot.jpg")).is_err());
        assert!(chosen(dir.join("shot")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_window_skips_reading_a_library_whose_journal_has_not_changed() {
        let dir = std::env::temp_dir().join(format!("mdcap-stamp-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stamp = || mdcap_library::journal_stamp(&dir);
        let mut history = History::default();
        // No snapshot yet: always read.
        assert!(!history.unchanged(stamp()));
        history.replace(Vec::new());
        history.stamp = stamp().unwrap();
        assert!(history.unchanged(stamp()));
        std::fs::write(dir.join("journal.txt"), b"a line\n").unwrap();
        assert!(!history.unchanged(stamp()));
        history.stamp = stamp().unwrap();
        assert!(history.unchanged(stamp()));
        // A read in progress, or a stamp that cannot be read, never counts as unchanged.
        history.reading = true;
        assert!(!history.unchanged(stamp()));
        history.reading = false;
        assert!(!history.unchanged(Err(io::Error::other("unreadable"))));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn entry(n: u64) -> HistoryEntry {
        HistoryEntry {
            capture: Capture::new(CaptureId::new(n, 0), n, CaptureKind::Screenshot),
            directory: None,
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        }
    }

    fn picture() -> Option<Thumbnail> {
        Some(Thumbnail {
            image: Image::new(1, 1, vec![1, 2, 3, 255])?,
            base: None,
        })
    }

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
        super::super::log_annotation_save(&library, &theirs.source, &saved);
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
        super::super::log_annotation_save(&library, &mine.source, &refused);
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
        let (_, button) = mine
            .options_row(1200.)
            .item(Hit::View(Tool::Reload))
            .unwrap();
        assert_eq!(
            mine.hit(1200., 800., button.cx(), button.cy()),
            Some(Hit::View(Tool::Reload))
        );
        assert!(!matches!(
            theirs.hit(1200., 800., button.cx(), button.cy()),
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
        let cancel = AtomicBool::new(false);
        let thumb = thumbnail(&library, viewer.source.entry(), &DECODE_GATE, &cancel).unwrap();
        assert_eq!(
            thumb.image.rgba,
            expected.scaled_to_fit(248, 144).unwrap().rgba
        );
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
    fn the_gate_never_lets_more_decodes_run_than_it_has_permits() {
        static GATE: DecodeGate = DecodeGate::new(2);
        let running = std::sync::atomic::AtomicUsize::new(0);
        let most = std::sync::atomic::AtomicUsize::new(0);
        let never = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| {
                    let _permit = GATE.acquire(&never).unwrap();
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(5));
                    running.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 2);
        assert_eq!(*GATE.free.lock().unwrap(), 2);
    }

    #[test]
    fn a_cancelled_load_leaves_the_gate_without_decoding() {
        let gate = DecodeGate::new(1);
        let never = AtomicBool::new(false);
        let held = gate.acquire(&never).unwrap();
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| gate.acquire(&cancel).is_some());
            std::thread::sleep(Duration::from_millis(30));
            cancel.store(true, Ordering::Relaxed);
            assert!(!waiter.join().unwrap());
        });
        // A load cancelled before it asks does not take a free permit either.
        drop(held);
        assert!(gate.acquire(&cancel).is_none());
        assert_eq!(*gate.free.lock().unwrap(), 1);
    }

    #[test]
    fn one_thumbnail_batch_runs_at_a_time_and_a_refresh_does_not_forget_it() {
        let mut history = History::default();
        history.replace(vec![entry(2), entry(1)]);
        let (first, cancel, jobs) = history.next_batch(740.).unwrap();
        assert_eq!(jobs.len(), 2);
        // While it runs, nothing else starts, before or after a refresh.
        assert!(history.next_batch(740.).is_none());
        history.replace(vec![entry(3), entry(2), entry(1)]);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(history.next_batch(740.).is_none());
        // A stray report does not clear the record.
        assert!(!history.finish_batch(first + 1, Vec::new()));
        assert!(history.next_batch(740.).is_none());
        // Its own report does, and results from the old snapshot are dropped.
        assert!(history.finish_batch(first, vec![(entry(2), picture())]));
        assert!(history.thumbnails.is_empty());
        let (second, cancel, jobs) = history.next_batch(740.).unwrap();
        assert_eq!(jobs.len(), 3);
        assert!(!cancel.load(Ordering::Relaxed));
        assert!(history.finish_batch(second, vec![(entry(3), picture()), (entry(2), None)]));
        assert_eq!(history.thumbnails.len(), 2);
    }

    #[test]
    fn a_refresh_keeps_thumbnails_of_unchanged_entries_and_retries_placeholders() {
        let mut history = History::default();
        history.replace(vec![entry(3), entry(2), entry(1)]);
        let (batch, _, _) = history.next_batch(740.).unwrap();
        let results = vec![
            (entry(3), picture()),
            (entry(2), picture()),
            (entry(1), None),
        ];
        assert!(history.finish_batch(batch, results));
        let mut changed = entry(2);
        changed.capture.used = false;
        history.replace(vec![entry(3), changed, entry(1)]);
        // Unchanged with a picture: kept. Changed: remade. Placeholder: tried again.
        assert_eq!(
            history.thumbnails.keys().copied().collect::<Vec<_>>(),
            [CaptureId::new(3, 0)]
        );
        let (_, _, jobs) = history.next_batch(740.).unwrap();
        let ids: Vec<_> = jobs.iter().map(|entry| entry.capture.id).collect();
        assert_eq!(ids, [CaptureId::new(2, 0), CaptureId::new(1, 0)]);
    }

    #[test]
    fn a_cancelled_batch_stops_between_jobs() {
        let cancel = AtomicBool::new(false);
        let mut made = 0;
        let results = thumbnails(vec![entry(3), entry(2), entry(1)], &cancel, |_| {
            made += 1;
            if made == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
            picture()
        });
        // The second job was cut short; the third never started.
        assert_eq!(made, 2);
        assert_eq!(results.len(), 1);
    }
}
