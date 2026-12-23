//! The captures' thumbnails: which are made, which are being made and which are still wanted.
//!
//! The open view says what it shows ([`Thumbnails::want`]), what is in view first. That list is
//! the queue: a capture that scrolled away leaves it, and a decode that has begun for one stops
//! at its next row. Two workers take from the queue, report each picture by itself and end when
//! the queue is empty, so nothing runs while nothing is wanted. Every job ends in a report: the
//! picture, none (it cannot be made; the views draw a plain block), or cut short.
//!
//! The library page and the strip share them. They are asked for at the page's size and cut to
//! its shapes ([`super::grid::cut_thumbnail`]), which has room for the strip's 104 px at any
//! height it draws.

use super::{
    CaptureId,
    grid::{Want, cut_thumbnail},
    library::DecodeGate,
};
use mdcap_library::{HistoryEntry, annotations};
use mdcap_model::journal::CaptureKind;
use mdshared_text::image::Image;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

/// How many are made at once. The decode gate also counts the capture being opened.
const WORKERS: usize = 2;
/// The bytes kept beside what the open view shows now.
const KEEP_BYTES: usize = 64 * 1024 * 1024;

/// One finished thumbnail.
#[derive(Clone)]
pub(super) struct Thumbnail {
    pub image: Arc<Image>,
    /// What it was asked for with, to cut the same picture again.
    pub want: Want,
    /// The evidence of the screenshot's whole base; none for a recording.
    pub base: Option<annotations::BaseDigest>,
}

/// One thumbnail to make.
pub(super) struct Job {
    serial: u64,
    pub entry: HistoryEntry,
    pub want: Want,
    pub cancel: Arc<AtomicBool>,
}

/// What became of a job.
pub(super) struct Report {
    serial: u64,
    entry: HistoryEntry,
    want: Want,
    cut_short: bool,
    picture: Option<Thumbnail>,
}

/// What the workers share with the window.
#[derive(Default)]
pub(super) struct Queue {
    jobs: VecDeque<Job>,
    workers: usize,
}

/// A picture that was made, or that could not be.
struct Made {
    entry: HistoryEntry,
    want: Want,
    /// `None`: it cannot be made.
    picture: Option<Thumbnail>,
    /// The capture changed since. It is shown until the new one is there.
    old: bool,
    used: u64,
}

/// A job that is queued or running.
struct Asked {
    serial: u64,
    entry: HistoryEntry,
    want: Want,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(super) struct Thumbnails {
    made: HashMap<CaptureId, Made>,
    asked: HashMap<CaptureId, Asked>,
    wanted: HashSet<CaptureId>,
    queue: Arc<Mutex<Queue>>,
    bytes: usize,
    clock: u64,
    serial: u64,
}

/// What there is of a thumbnail.
pub(super) enum State<'a> {
    Ready(&'a Thumbnail),
    Coming,
    Failed,
}

fn locked(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(|e| e.into_inner())
}

impl Want {
    /// Whether a thumbnail made for this is as good as one made for `other`.
    fn covers(&self, other: &Want) -> bool {
        self.width >= other.width && self.height >= other.height
    }
}

fn size(picture: &Option<Thumbnail>) -> usize {
    picture.as_ref().map_or(0, |t| t.image.rgba.len())
}

impl Thumbnails {
    pub fn state(&self, id: CaptureId) -> State<'_> {
        match self.made.get(&id) {
            Some(made) => match &made.picture {
                Some(picture) => State::Ready(picture),
                None if made.old => State::Coming,
                None => State::Failed,
            },
            None => State::Coming,
        }
    }

    /// The finished thumbnail of a capture, with the entry it was made from.
    pub fn finished(&self, id: CaptureId) -> Option<(&HistoryEntry, &Thumbnail)> {
        let made = self.made.get(&id)?;
        Some((&made.entry, made.picture.as_ref()?))
    }

    /// The library was read again. Pictures of captures that changed are made again when they
    /// are next wanted, and so is what could not be made: its file may be there now.
    pub fn renew<'a>(&mut self, entry: impl Fn(CaptureId) -> Option<&'a HistoryEntry>) {
        let current =
            |id: CaptureId, from: &HistoryEntry| entry(id).map(|now| now.same_picture(from));
        self.made.retain(|&id, made| {
            let current = current(id, &made.entry);
            made.old |= current == Some(false);
            current.is_some() && made.picture.is_some()
        });
        self.bytes = self.made.values().map(|made| size(&made.picture)).sum();
        for (&id, asked) in &self.asked {
            if current(id, &asked.entry) != Some(true) {
                asked.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Asks for these, in this order, and for nothing else any more. Returns how many workers
    /// to start.
    pub fn want<'a>(
        &mut self,
        wants: &[Want],
        entry: impl Fn(CaptureId) -> Option<&'a HistoryEntry>,
    ) -> usize {
        self.clock += 1;
        self.wanted = wants.iter().map(|want| want.id).collect();
        if wants.is_empty() && self.asked.is_empty() {
            return 0;
        }
        let shared = Arc::clone(&self.queue);
        let mut queue = locked(&shared);
        // What is still queued is asked for anew below, in the new order.
        let mut waiting: HashMap<u64, Job> =
            queue.jobs.drain(..).map(|job| (job.serial, job)).collect();
        self.asked.retain(|id, asked| {
            let queued = waiting.contains_key(&asked.serial);
            if !self.wanted.contains(id) {
                asked.cancel.store(true, Ordering::Relaxed);
            }
            !queued || !asked.cancel.load(Ordering::Relaxed)
        });
        for want in wants {
            let Some(entry) = entry(want.id) else {
                continue;
            };
            if let Some(made) = self.made.get_mut(&want.id) {
                made.used = self.clock;
                if !made.old && made.want.covers(want) {
                    continue;
                }
            }
            if let Some(asked) = self.asked.get(&want.id) {
                let queued = waiting.remove(&asked.serial);
                let good = asked.want.covers(want) && asked.entry.same_picture(entry);
                match queued {
                    Some(job) if good => {
                        queue.jobs.push_back(job);
                        continue;
                    }
                    // It is being made, or is ending: its report asks again if need be.
                    None => {
                        if !good {
                            asked.cancel.store(true, Ordering::Relaxed);
                        }
                        continue;
                    }
                    Some(_) => {}
                }
            }
            self.serial += 1;
            let cancel = Arc::new(AtomicBool::new(false));
            queue.jobs.push_back(Job {
                serial: self.serial,
                entry: entry.clone(),
                want: *want,
                cancel: Arc::clone(&cancel),
            });
            self.asked.insert(
                want.id,
                Asked {
                    serial: self.serial,
                    entry: entry.clone(),
                    want: *want,
                    cancel,
                },
            );
        }
        let more = WORKERS.saturating_sub(queue.workers).min(queue.jobs.len());
        queue.workers += more;
        more
    }

    /// What a worker takes its jobs from.
    pub fn queue(&self) -> Arc<Mutex<Queue>> {
        Arc::clone(&self.queue)
    }

    /// A worker could not be started. Without any, nothing would answer for what is queued: it
    /// has failed.
    pub fn no_worker(&mut self) -> Vec<Report> {
        let mut queue = locked(&self.queue);
        queue.workers -= 1;
        if queue.workers > 0 {
            return Vec::new();
        }
        queue.jobs.drain(..).map(|job| job.report(None)).collect()
    }

    /// A job ended. Returns whether something the open view wants came of it: there is a picture
    /// to draw, or the capture has to be asked for again.
    pub fn receive<'a>(
        &mut self,
        report: Report,
        entry: impl Fn(CaptureId) -> Option<&'a HistoryEntry>,
    ) -> bool {
        let id = report.want.id;
        if self
            .asked
            .get(&id)
            .is_some_and(|a| a.serial == report.serial)
        {
            self.asked.remove(&id);
        }
        let wanted = self.wanted.contains(&id);
        let current = entry(id).is_some_and(|now| now.same_picture(&report.entry));
        if !current || report.cut_short {
            return wanted;
        }
        self.bytes += size(&report.picture);
        let made = Made {
            entry: report.entry,
            want: report.want,
            picture: report.picture,
            old: false,
            used: self.clock,
        };
        if let Some(before) = self.made.insert(id, made) {
            self.bytes -= size(&before.picture);
        }
        self.drop_oldest(KEEP_BYTES);
        wanted
    }

    /// Lets go of what was not shown for longest until the rest fits, never of what is shown.
    fn drop_oldest(&mut self, keep: usize) {
        if self.bytes <= keep {
            return;
        }
        let mut spare: Vec<(u64, CaptureId)> = self
            .made
            .iter()
            .filter(|(id, _)| !self.wanted.contains(id))
            .map(|(&id, made)| (made.used, id))
            .collect();
        spare.sort_unstable();
        for (_, id) in spare {
            if self.bytes <= keep {
                break;
            }
            if let Some(made) = self.made.remove(&id) {
                self.bytes -= size(&made.picture);
            }
        }
    }

    /// The window is closing: nothing more is made.
    pub fn stop(&mut self) {
        locked(&self.queue).jobs.clear();
        for asked in self.asked.values() {
            asked.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Job {
    /// A job of its own, without a queue.
    #[cfg(test)]
    pub fn new(entry: HistoryEntry, want: Want) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        Self {
            serial: 0,
            entry,
            want,
            cancel,
        }
    }

    fn report(self, picture: Option<Thumbnail>) -> Report {
        Report {
            serial: self.serial,
            // Without a picture a cancelled job says nothing about the capture.
            cut_short: picture.is_none() && self.cancel.load(Ordering::Relaxed),
            entry: self.entry,
            want: self.want,
            picture,
        }
    }
}

/// What a worker does: makes one after another until the queue is empty.
pub(super) fn work(
    queue: &Mutex<Queue>,
    mut make: impl FnMut(&Job) -> Option<Thumbnail>,
    mut report: impl FnMut(Report),
) {
    loop {
        let job = {
            let mut queue = locked(queue);
            let Some(job) = queue.jobs.pop_front() else {
                queue.workers -= 1;
                return;
            };
            job
        };
        let picture = catch_unwind(AssertUnwindSafe(|| make(&job))).unwrap_or(None);
        report(job.report(picture));
    }
}

/// Makes one thumbnail: the pixels the editor would show, cut and scaled. A screenshot is
/// decoded under a permit of `gate` and stops between rows once the job is cancelled; a
/// recording's frame is a small bounded file.
pub(super) fn make(job: &Job, gate: &DecodeGate) -> Option<Thumbnail> {
    let entry = &job.entry;
    let (whole, base) = if entry.capture.kind == CaptureKind::Recording {
        (mdcap_library::thumbnail_picture(entry).ok()?, None)
    } else {
        let _permit = gate.acquire(&job.cancel)?;
        let (image, base) = shown(entry, &|| super::check_load(&job.cancel)).ok()?;
        (image, Some(base))
    };
    Some(Thumbnail {
        image: Arc::new(cut_thumbnail(&whole, job.want)?),
        want: job.want,
        base,
    })
}

/// A screenshot as its viewer shows it, from the snapshot's entry alone: a library of thousands
/// is not read again for each thumbnail. What leaves the window is verified when it does.
fn shown(
    entry: &HistoryEntry,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<(Image, annotations::BaseDigest)> {
    let (base, _) = mdcap_library::load_screenshot(entry, check)?;
    let digest = annotations::BaseDigest::of(&base)?;
    let doubtful = entry.journal_uncertain || entry.annotation_uncertain || entry.stray_damage;
    let image = match annotations::load(entry) {
        Ok(document) => annotations::composite_checked(base, &document, check)?,
        // The viewer shows such a capture without its annotations, too.
        Err(_) if doubtful => base,
        Err(error) => return Err(error),
    };
    Ok((image, digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::journal::Capture;

    fn entry(n: u64) -> HistoryEntry {
        HistoryEntry {
            capture: Capture::new(CaptureId::new(n, 0), n, CaptureKind::Screenshot),
            directory: None,
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        }
    }

    fn want(n: u64) -> Want {
        Want {
            id: CaptureId::new(n, 0),
            width: 250,
            height: 156,
        }
    }

    fn picture(job: &Job) -> Option<Thumbnail> {
        let image = Image::new(1_000, 1, vec![7; 4_000])?;
        Some(Thumbnail {
            image: Arc::new(image),
            want: job.want,
            base: None,
        })
    }

    /// The library, and what a worker of the queue would do next.
    struct Bench {
        entries: Vec<HistoryEntry>,
        thumbs: Thumbnails,
    }

    impl Bench {
        fn new(count: u64) -> Self {
            Self {
                entries: (0..count).map(entry).collect(),
                thumbs: Thumbnails::default(),
            }
        }
        fn want(&mut self, ids: &[u64]) -> usize {
            let wants: Vec<_> = ids.iter().copied().map(want).collect();
            let entries = &self.entries;
            self.thumbs
                .want(&wants, |id| entries.iter().find(|e| e.capture.id == id))
        }
        fn take(&self) -> Option<Job> {
            locked(&self.thumbs.queue).jobs.pop_front()
        }
        fn queued(&self) -> Vec<u64> {
            let queue = locked(&self.thumbs.queue);
            queue.jobs.iter().map(|job| job.want.id.time_ms()).collect()
        }
        fn receive(&mut self, report: Report) -> bool {
            let entries = &self.entries;
            self.thumbs
                .receive(report, |id| entries.iter().find(|e| e.capture.id == id))
        }
        fn renew(&mut self) {
            let entries = &self.entries;
            self.thumbs
                .renew(|id| entries.iter().find(|e| e.capture.id == id));
        }
        fn state(&self, n: u64) -> &'static str {
            match self.thumbs.state(CaptureId::new(n, 0)) {
                State::Ready(_) => "ready",
                State::Coming => "coming",
                State::Failed => "failed",
            }
        }
    }

    #[test]
    fn what_scrolled_away_leaves_the_queue_and_a_running_one_is_stopped() {
        let mut bench = Bench::new(9);
        assert_eq!(bench.want(&[1, 2, 3, 4]), 2);
        let running = bench.take().unwrap();
        assert_eq!(bench.want(&[4, 5]), 0, "both workers are there already");
        assert_eq!(bench.queued(), [4, 5]);
        assert!(running.cancel.load(Ordering::Relaxed));
        // It is asked for again only once it has ended.
        bench.want(&[1, 4]);
        assert_eq!(bench.queued(), [4]);
        assert!(bench.receive(running.report(None)));
        assert_eq!(bench.state(1), "coming", "cut short is not a failure");
        bench.want(&[1, 4]);
        assert_eq!(bench.queued(), [1, 4]);
    }

    #[test]
    fn every_job_ends_as_a_picture_or_a_failure_a_panic_too() {
        let mut bench = Bench::new(5);
        bench.want(&[0, 1, 2]);
        let mut reports = Vec::new();
        work(
            &bench.thumbs.queue(),
            |job| match job.want.id.time_ms() {
                0 => picture(job),
                1 => None,
                _ => panic!("a damaged file"),
            },
            |report| reports.push(report),
        );
        // The second worker finds nothing left and ends.
        work(&bench.thumbs.queue(), picture, |_| unreachable!());
        assert_eq!(locked(&bench.thumbs.queue).workers, 0);
        for report in reports {
            assert!(bench.receive(report));
        }
        assert_eq!(
            [0, 1, 2].map(|n| bench.state(n)),
            ["ready", "failed", "failed"]
        );
        // A failure is not tried again until the library is read again.
        assert_eq!(bench.want(&[0, 1, 2]), 0);
        bench.renew();
        assert_eq!(bench.want(&[0, 1, 2]), 2);
        assert_eq!(bench.queued(), [1, 2]);
        // No worker can be started at all: what waits has failed.
        assert!(bench.thumbs.no_worker().is_empty());
        let failed = bench.thumbs.no_worker();
        assert_eq!(failed.len(), 2);
        for report in failed {
            bench.receive(report);
        }
        assert_eq!(bench.state(2), "failed");
    }

    #[test]
    fn a_changed_capture_shows_its_old_picture_until_the_new_one_is_there() {
        let mut bench = Bench::new(3);
        bench.want(&[1, 2]);
        while let Some(job) = bench.take() {
            let made = picture(&job);
            bench.receive(job.report(made));
        }
        // A star changes no pixel.
        bench.entries[1].capture.starred = true;
        bench.entries[2].capture.used = false;
        bench.renew();
        assert_eq!((bench.state(1), bench.state(2)), ("ready", "ready"));
        bench.want(&[1, 2]);
        assert_eq!(bench.queued(), [2]);
        // A report from before a further change is not taken.
        let job = bench.take().unwrap();
        bench.entries[2].capture.used = true;
        let made = picture(&job);
        assert!(bench.receive(job.report(made)));
        bench.entries.remove(0);
        bench.renew();
        bench.entries[1].capture.used = false;
        bench.renew();
        bench.want(&[2]);
        assert_eq!(bench.queued(), [2]);
    }

    #[test]
    fn a_larger_screen_asks_for_a_larger_picture() {
        let mut bench = Bench::new(2);
        bench.want(&[1]);
        let job = bench.take().unwrap();
        let made = picture(&job);
        bench.receive(job.report(made));
        let large = Want {
            width: 500,
            height: 312,
            ..want(1)
        };
        let entries = bench.entries.clone();
        let find = |id| entries.iter().find(|e| e.capture.id == id);
        assert_eq!(bench.thumbs.want(&[large], find), 1);
        assert_eq!(bench.state(1), "ready");
    }

    #[test]
    fn the_oldest_pictures_go_first_and_those_shown_never() {
        let mut bench = Bench::new(9);
        for n in 0..6 {
            bench.want(&[n]);
            let job = bench.take().unwrap();
            let made = picture(&job);
            bench.receive(job.report(made));
        }
        assert_eq!(bench.thumbs.bytes, 24_000);
        bench.want(&[0, 1]);
        bench.thumbs.drop_oldest(13_000);
        assert_eq!(bench.thumbs.bytes, 12_000);
        let left = [0, 1, 2, 3, 4, 5].map(|n| bench.state(n) == "ready");
        assert_eq!(left, [true, true, false, false, false, true]);
        bench.thumbs.drop_oldest(0);
        assert_eq!(bench.thumbs.bytes, 8_000);
    }
}
