//! The library as the window has it: the snapshot of its captures and their thumbnails.

use super::{CaptureId, Face, Painter, Palette, Rect, chrome};
use mdcap_library::HistoryEntry;
use mdcap_model::journal::CaptureKind;
use mdshared_text::{bitmap::Bitmap, image::Image};
use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub(super) const WIDTH: f32 = 156.;
pub(super) const TOP: f32 = chrome::TITLE_H + 44.;
const ROW: f32 = 104.;
pub(super) const FOOT: f32 = 29.;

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

pub(super) fn paint_image(
    p: &mut Painter,
    clip: Rect,
    placed: Rect,
    image: &Image,
    background: [u8; 3],
) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::journal::Capture;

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
