//! The library as the window has it: the snapshot of its captures and the decode gate. Their
//! thumbnails are `thumbnails.rs`'s.

use super::{
    CaptureId, Painter, Rect,
    grid::Want,
    thumbnails::{Report, Thumbnails},
};
use mdcap_library::HistoryEntry;
use mdshared_text::{bitmap::Bitmap, image::Image};
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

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

#[derive(Default)]
pub(super) struct History {
    pub entries: Vec<HistoryEntry>,
    pub error: Option<String>,
    /// Unreadable journal lines in the snapshot: the Repair library button shows for them.
    pub damaged: usize,
    /// The journal's stamp when the snapshot was read; see [`History::unchanged`].
    pub stamp: Option<mdcap_library::JournalStamp>,
    pub has_snapshot: bool,
    pub reading: bool,
    /// The journal's stamp just before the running read began; `None` when it is not known.
    pub reading_from: Option<Option<mdcap_library::JournalStamp>>,
    pub refresh_requested: bool,
    pub thumbnails: Thumbnails,
    /// Counts the changes of `entries`: what was made from them is out of date when it moves.
    pub revision: u64,
    /// Where each capture is in `entries`.
    places: HashMap<CaptureId, usize>,
    /// Captures on their way out ([`History::hide`]), and the entries kept back for them with
    /// the places they had.
    hidden: HashSet<CaptureId>,
    aside: Vec<(usize, HistoryEntry)>,
}

impl History {
    /// Whether the journal still is the one the snapshot was read from, so reading it again
    /// would list the same captures. `now` is the journal's stamp at this moment; an
    /// unreadable stamp never counts as unchanged.
    ///
    /// While a read runs it is that one's journal that counts: the window gets the keyboard
    /// just after it opens, and need not read the library twice for it.
    pub fn unchanged(&self, now: io::Result<Option<mdcap_library::JournalStamp>>) -> bool {
        if self.reading {
            return now.is_ok_and(|now| self.reading_from.as_ref() == Some(&now));
        }
        self.has_snapshot && now.is_ok_and(|now| now == self.stamp)
    }

    /// Take a fresh snapshot. Thumbnails stay for captures whose pixels did not change; one that
    /// could not be made is forgotten, so a file that has since appeared is tried again.
    pub fn replace(&mut self, entries: Vec<HistoryEntry>) {
        self.has_snapshot = true;
        let count = entries.len();
        self.aside.clear();
        self.entries.clear();
        self.entries.reserve(count);
        for (at, entry) in entries.into_iter().enumerate() {
            if self.hidden.contains(&entry.capture.id) {
                self.aside.push((at, entry));
            } else {
                self.entries.push(entry);
            }
        }
        self.place();
        let (entries, places) = (&self.entries, &self.places);
        self.thumbnails.renew(|id| entries.get(*places.get(&id)?));
    }

    fn place(&mut self) {
        self.revision += 1;
        let ids = self.entries.iter().map(|entry| entry.capture.id);
        self.places = ids.enumerate().map(|(at, id)| (id, at)).collect();
    }

    /// The snapshot's entry of a capture that is not hidden.
    pub fn entry(&self, id: CaptureId) -> Option<&HistoryEntry> {
        self.entries.get(*self.places.get(&id)?)
    }

    /// Takes captures off every list, now and in later snapshots.
    pub fn hide(&mut self, ids: &[CaptureId]) {
        self.hidden.extend(ids);
        let mut kept = Vec::with_capacity(self.entries.len());
        let mut before = self.aside.iter().map(|(at, _)| *at).peekable();
        let mut gone = Vec::new();
        let mut at = 0;
        for entry in std::mem::take(&mut self.entries) {
            while before.next_if_eq(&at).is_some() {
                at += 1;
            }
            if self.hidden.contains(&entry.capture.id) {
                gone.push((at, entry));
            } else {
                kept.push(entry);
            }
            at += 1;
        }
        self.aside.extend(gone);
        self.aside.sort_by_key(|(at, _)| *at);
        self.entries = kept;
        self.place();
    }

    /// Lists hidden captures again, where they were.
    pub fn show_again(&mut self, ids: &[CaptureId]) {
        for id in ids {
            self.hidden.remove(id);
        }
        let mut still = Vec::new();
        for (at, entry) in std::mem::take(&mut self.aside) {
            if self.hidden.contains(&entry.capture.id) {
                still.push((at, entry));
            } else {
                // Those still hidden before it leave no room in the list.
                let place = (at - still.len()).min(self.entries.len());
                self.entries.insert(place, entry);
            }
        }
        self.aside = still;
        self.place();
    }

    /// Shows a star that is being written, before the library is read again.
    pub fn star(&mut self, ids: &[CaptureId], on: bool) {
        for id in ids {
            if let Some(&at) = self.places.get(id) {
                self.entries[at].capture.starred = on;
            }
        }
    }

    /// Asks for these thumbnails and no others. Returns how many workers to start.
    pub fn want(&mut self, wants: &[Want]) -> usize {
        let (entries, places) = (&self.entries, &self.places);
        self.thumbnails
            .want(wants, |id| entries.get(*places.get(&id)?))
    }

    /// A thumbnail job ended. Whether something shown has to be drawn or asked for again.
    pub fn receive(&mut self, report: Report) -> bool {
        let (entries, places) = (&self.entries, &self.places);
        self.thumbnails
            .receive(report, |id| entries.get(*places.get(&id)?))
    }

    /// A capture's finished thumbnail.
    pub fn picture(&self, id: CaptureId) -> Option<&Image> {
        let (_, thumbnail) = self.thumbnails.finished(id)?;
        Some(&thumbnail.image)
    }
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
    use mdcap_model::journal::{Capture, CaptureKind};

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
        // A read in progress counts for the journal it began with, and only for that.
        history.reading = true;
        assert!(!history.unchanged(stamp()));
        history.reading_from = stamp().ok();
        assert!(history.unchanged(stamp()));
        std::fs::write(dir.join("journal.txt"), b"a line\nand another\n").unwrap();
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

    fn times(history: &History) -> Vec<u64> {
        let entries = history.entries.iter();
        entries.map(|e| e.capture.id.time_ms()).collect()
    }

    #[test]
    fn hidden_captures_come_back_where_they_were() {
        let id = |n| CaptureId::new(n, 0);
        let mut history = History::default();
        let all = || (1..=7).rev().map(entry).collect::<Vec<_>>();
        history.replace(all());
        history.hide(&[id(6), id(3)]);
        history.hide(&[id(5), id(1)]);
        assert_eq!(times(&history), [7, 4, 2]);
        assert!(history.entry(id(3)).is_none());
        assert_eq!(history.entry(id(2)).unwrap().capture.id, id(2));
        history.show_again(&[id(5), id(3)]);
        assert_eq!(times(&history), [7, 5, 4, 3, 2]);
        // A snapshot read meanwhile still leaves the others out.
        history.replace(std::iter::once(entry(8)).chain(all()).collect());
        assert_eq!(times(&history), [8, 7, 5, 4, 3, 2]);
        history.show_again(&[id(1), id(6)]);
        assert_eq!(times(&history), [8, 7, 6, 5, 4, 3, 2, 1]);
    }
}
