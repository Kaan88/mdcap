use super::{CaptureId, Face, Painter, Palette, Rect, chrome};
use mdcap_library::{HistoryEntry, Output};
use mdcap_model::journal::CaptureKind;
use mdshared_text::{bitmap::Bitmap, image::Image};
use mdshared_ui::overlay::{draw_dialog_button, draw_dialog_button_disabled};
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
    pub thumbnails: HashMap<CaptureId, (HistoryEntry, Option<Image>)>,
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
    pub fn finish_batch(&mut self, id: u64, results: Vec<(HistoryEntry, Option<Image>)>) -> bool {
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
pub(super) fn thumbnail(
    entry: &HistoryEntry,
    gate: &DecodeGate,
    cancel: &AtomicBool,
) -> Option<Image> {
    let picture = if entry.capture.kind == CaptureKind::Recording {
        mdcap_library::thumbnail_picture(entry).ok()?
    } else {
        let _permit = gate.acquire(cancel)?;
        mdcap_library::screenshot_picture(entry, &|| super::check_load(cancel)).ok()?
    };
    picture.scaled_to_fit(248, 144)
}

/// Run a batch's jobs in order, stopping at the first one that finds the batch cancelled.
pub(super) fn thumbnails(
    jobs: Vec<HistoryEntry>,
    cancel: &AtomicBool,
    mut make: impl FnMut(&HistoryEntry) -> Option<Image>,
) -> Vec<(HistoryEntry, Option<Image>)> {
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

#[derive(Clone, Copy)]
pub(super) enum Tool {
    ZoomOut,
    Fit,
    ZoomIn,
    Save,
    Copy,
}

pub(super) struct Viewer {
    pub source: mdcap_library::ScreenshotSource,
    pub image: std::sync::Arc<Image>,
    viewport: Viewport,
    pub note: String,
}

impl Viewer {
    pub fn new(image: Image, source: mdcap_library::ScreenshotSource) -> Self {
        Self {
            image: std::sync::Arc::new(image),
            source,
            viewport: Viewport::default(),
            note: String::new(),
        }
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
            Output::Allowed => self.note.clone(),
        }
    }

    pub fn canvas(w: f32, h: f32) -> Rect {
        Rect::new(WIDTH, TOP, (w - WIDTH).max(0.), (h - TOP - FOOT).max(0.))
    }

    fn buttons(w: f32) -> [(Tool, &'static str, Rect); 5] {
        let y = chrome::TITLE_H + 6.;
        [
            (Tool::ZoomOut, "−", Rect::new(WIDTH + 12., y, 32., 32.)),
            (Tool::Fit, "Fit", Rect::new(WIDTH + 48., y, 44., 32.)),
            (Tool::ZoomIn, "+", Rect::new(WIDTH + 96., y, 32., 32.)),
            (Tool::Save, "Save As…", Rect::new(w - 184., y, 94., 32.)),
            (Tool::Copy, "Copy", Rect::new(w - 82., y, 70., 32.)),
        ]
    }

    pub fn hit(w: f32, x: f32, y: f32) -> Option<Tool> {
        Self::buttons(w)
            .into_iter()
            .find(|(_, _, r)| r.contains(x, y))
            .map(|(tool, _, _)| tool)
    }

    pub fn fit(&mut self) {
        self.viewport = Viewport::default();
    }

    pub fn zoom(&mut self, canvas: Rect, at: (f32, f32), factor: f32) {
        let scale = self.viewport.scale(canvas, &self.image);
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
        let placed = self.viewport.image_rect(canvas, &self.image);
        let x = (canvas.w + placed.w) / 2. - 32.;
        let y = (canvas.h + placed.h) / 2. - 32.;
        self.viewport.pan.0 = self.viewport.pan.0.clamp(-x.max(0.), x.max(0.));
        self.viewport.pan.1 = self.viewport.pan.1.clamp(-y.max(0.), y.max(0.));
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, w: f32, h: f32) {
        let canvas = Self::canvas(w, h);
        let placed = self.viewport.image_rect(canvas, &self.image);
        let clip = p.clip(canvas);
        p.shadow(placed, 0., pal.dark);
        paint_image(p, canvas, placed, &self.image, pal.field);
        p.restore(clip);
        let view_only = matches!(self.output(), Output::ViewOnly(_));
        for (tool, label, r) in Self::buttons(w) {
            let primary = matches!(tool, Tool::Copy);
            if view_only && matches!(tool, Tool::Copy | Tool::Save) {
                draw_dialog_button_disabled(p, pal, r, label, primary);
            } else {
                draw_dialog_button(p, pal, r, label, primary, false, false);
            }
        }
        let status = Rect::new(0., h - FOOT, w, FOOT);
        p.fill(status, pal.bar);
        let detail = format!(
            "{} × {}   PNG   {:.0}%     {}",
            self.image.width,
            self.image.height,
            self.viewport.scale(canvas, &self.image) * 100.,
            self.status()
        );
        p.text(Face::Ui, 12., 16., status.cy(), &detail, pal.muted, w - 32.);
    }
}

pub(super) fn copy(image: &Image) -> Result<(), String> {
    let pixels = mdcap_clip::Pixels::new(image.width, image.height, &image.rgba)
        .ok_or_else(|| "Invalid screenshot pixels".to_string())?;
    let png = mdcap_library::png(image).map_err(|e| e.to_string())?;
    mdcap_capture::publish_clipboard(&mdcap_clip::Formats::picture_with_png(&pixels, png))
        .map_err(|e| e.to_string())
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

pub(super) fn save(image: &Image, path: &Path, library: &Path, replace: bool) -> io::Result<()> {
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
        }
    }

    fn picture() -> Option<Image> {
        Image::new(1, 1, vec![1, 2, 3, 255])
    }

    #[test]
    fn a_view_only_screenshot_shows_its_reason_and_offers_no_output() {
        use mdcap_model::{geom::Rect as Area, names::Fields};
        let root = std::env::temp_dir().join(format!("mdcap-view-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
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
