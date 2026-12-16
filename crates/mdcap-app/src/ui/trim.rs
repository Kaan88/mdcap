//! The trim of a recording in the editor: its `cuts.txt`, picture-accurate marks, and stepping
//! by real presentation time. Nothing here touches the recording itself: the source MP4 is only
//! ever read, and the trim lives beside it in the recording's folder.
//!
//! # Model
//!
//! The kept pieces, their undo history and the text of `cuts.txt` are
//! [`mdcap_model::trim`]. A [`Range`] is `[start, end)` in 100 ns units on the movie timeline,
//! the units the preview and `cuts.txt` share. An out point is the end of the last kept frame
//! (the pts of the frame after it, or the end of the clip), so the picture on screen when `O`
//! is pressed stays in the clip. A mark for a cut (`Shift+I`, `Shift+O`) takes the picture on
//! screen out with the piece.
//!
//! # Who reads the trim
//!
//! - Playback starts at the in point, stops at the out point, and jumps over pieces cut from
//!   the middle (`Transport::kept`, [`Trim::resume_at`]). Sound outside the outer edges is
//!   muted.
//! - Export reads the kept pieces.
//!
//! # `cuts.txt`
//!
//! One piece is written with the version 1 header that mdcap 0.2.0 reads; several need
//! version 2 (see [`mdcap_model::trim`]). A missing file means the whole clip is kept; a file
//! that cannot be understood is reported, the whole clip is shown, and the bad file is set aside
//! as `cuts.txt.corrupt` before the first new save instead of being silently overwritten.

use mdcap_mux::movie::Track;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

use super::playback::pts as sample_pts;

pub(super) use mdcap_model::trim::{Handle, MIN_SPAN, Range, Trim, parse, render};

// The names cleanup and discard accept (`mdcap_library::owned`). The temporary is
// `cuts.txt.<pid>.<serial>.tmp` (`owned::is_cuts_temp`).
pub(super) const FILE_NAME: &str = mdcap_library::owned::CUTS;
const CORRUPT_NAME: &str = mdcap_library::owned::CUTS_CORRUPT;
const LOCK_NAME: &str = mdcap_library::owned::CUTS_LOCK;

/// Marks made at the picture on screen, snapped to real pictures.
pub(super) trait Marks {
    /// `I` or `O`: the indexed picture becomes the in or out point. Crossing the opposite
    /// edge resets it to the corresponding clip edge.
    fn mark(&mut self, handle: Handle, t: i64, frames: &Frames) -> bool;

    /// `Shift+I` or `Shift+O`: the piece to cut starts at the indexed picture or ends after
    /// it, so the picture on screen goes with the cut. Not an edit.
    fn mark_cut(&mut self, handle: Handle, t: i64, frames: &Frames);
}

impl Marks for Trim {
    fn mark(&mut self, handle: Handle, t: i64, frames: &Frames) -> bool {
        let Some(at) = frames.floor(t).or_else(|| frames.first()) else {
            return self.set_edge(handle, t, MIN_SPAN.min(self.duration()));
        };
        let edge = match handle {
            Handle::Start => frames.in_edge(at),
            Handle::End => frames.frame_end(at),
        };
        self.set_edge(handle, edge, 1)
    }

    fn mark_cut(&mut self, handle: Handle, t: i64, frames: &Frames) {
        let at = frames.floor(t).or_else(|| frames.first());
        let edge = match (handle, at) {
            (_, None) => t,
            (Handle::Start, Some(at)) => frames.in_edge(at),
            (Handle::End, Some(at)) => frames.frame_end(at),
        };
        self.set_mark(handle, edge);
    }
}

/// Every picture's presentation time, sorted, built once when the recording is opened
/// (8 bytes a sample). Stepping and snapping are binary searches in it, by real time, so
/// variable frame rate and B-frame reordering step correctly.
pub(super) struct Frames {
    pts: Vec<i64>,
    /// The end of the clip, the end of the last picture.
    end: i64,
}

impl Frames {
    pub fn new(track: &Track, end: i64) -> Self {
        let mut pts: Vec<_> = track
            .samples
            .iter()
            .map(|s| sample_pts(s, track.timescale))
            .collect();
        pts.sort_unstable();
        pts.dedup();
        Self { pts, end }
    }

    fn split(&self, t: i64) -> usize {
        self.pts.partition_point(|&p| p <= t)
    }

    /// The first picture.
    pub fn first(&self) -> Option<i64> {
        self.pts.first().copied()
    }

    /// The latest picture at or before `t`.
    pub fn floor(&self, t: i64) -> Option<i64> {
        self.split(t).checked_sub(1).map(|i| self.pts[i])
    }

    /// The first picture after `t`.
    pub fn after(&self, t: i64) -> Option<i64> {
        self.pts.get(self.split(t)).copied()
    }

    /// The picture to step to with Right.
    pub fn next(&self, current: i64) -> Option<i64> {
        self.after(current)
    }

    /// The picture to step to with Left.
    pub fn previous(&self, current: i64) -> Option<i64> {
        self.floor(current.saturating_sub(1))
    }

    /// The picture closest to `t`; the earlier one on a tie.
    pub fn nearest(&self, t: i64) -> Option<i64> {
        match (self.floor(t), self.after(t)) {
            (Some(a), Some(b)) => Some(if t - a <= b - t { a } else { b }),
            (a, b) => a.or(b),
        }
    }

    /// Where the picture at `pts` stops being shown: the next picture, or the clip's end.
    pub fn frame_end(&self, pts: i64) -> i64 {
        self.after(pts).unwrap_or(self.end)
    }

    /// Snap an out handle to the nearest exclusive picture boundary.
    pub fn out_edge(&self, t: i64) -> i64 {
        self.nearest(t)
            .filter(|&edge| edge.abs_diff(t) <= self.end.abs_diff(t))
            .unwrap_or(self.end)
    }

    /// Keep the selected pictures in a saved range. If it falls entirely in a
    /// presentation gap, restore the closest preceding picture (or the first).
    pub fn normalize(&self, range: Range) -> Range {
        let start = range.start.clamp(0, self.end);
        let end = range.end.clamp(0, self.end);
        if end <= start {
            return Range {
                start: 0,
                end: self.end,
            };
        }
        if let Some(pts) = self.after(start - 1).filter(|&pts| pts < end) {
            return Range {
                start: if start == 0 { 0 } else { pts },
                end,
            };
        }
        match self.floor(start).or_else(|| self.first()) {
            Some(pts) => Range {
                start: self.in_edge(pts),
                end: self.frame_end(pts),
            },
            None => Range {
                start: 0,
                end: self.end,
            },
        }
    }

    /// [`normalize`](Self::normalize) for each saved piece: pieces wholly past this clip's end
    /// are left out, and with none left the whole clip is kept.
    pub fn normalize_kept(&self, kept: &[Range]) -> Vec<Range> {
        let ranges: Vec<Range> = kept
            .iter()
            .filter(|r| r.start.clamp(0, self.end) < r.end.clamp(0, self.end))
            .map(|&r| self.normalize(r))
            .collect();
        if ranges.is_empty() {
            vec![Range {
                start: 0,
                end: self.end,
            }]
        } else {
            mdcap_model::trim::normalize(&ranges)
        }
    }

    /// An in point at `t`. A recording whose first picture comes late starts at 0 when the
    /// in point is at or before that picture, so the whole clip stays "whole".
    pub fn in_edge(&self, t: i64) -> i64 {
        if self.first().is_some_and(|first| t <= first) {
            0
        } else {
            t
        }
    }

    /// The furthest the in point may go for a range ending at `end`: the last picture in it.
    pub fn latest_in(&self, end: i64) -> Option<i64> {
        self.floor(end - 1)
    }

    /// The least the out point may be for a range starting at `start`: the end of the first
    /// picture in it.
    pub fn earliest_out(&self, start: i64) -> Option<i64> {
        self.after(start - 1).map(|p| self.frame_end(p))
    }
}

/// What reading `cuts.txt` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Cuts {
    /// No file: the whole clip.
    None,
    /// The kept pieces, in order.
    Kept(Vec<Range>),
    /// A file that was read and is not a trim, and why. It is set aside before a new one is
    /// written.
    Corrupt(String),
    /// A file that could not be read (sharing violation, access denied, ...), and why. It
    /// may be fine, so nothing is written over it until it can be read.
    Unreadable(String),
}

/// A byte-for-byte snapshot. An unreadable file has no known revision.
#[derive(Debug, Clone)]
pub(super) struct Snapshot {
    pub cuts: Cuts,
    revision: Option<Revision>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Revision {
    Missing,
    Present(Vec<u8>),
}

fn revision(dir: &Path) -> io::Result<Revision> {
    match fs::read(dir.join(FILE_NAME)) {
        Ok(bytes) => Ok(Revision::Present(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Revision::Missing),
        Err(e) => Err(e),
    }
}

/// Reads the trim in a recording's folder.
pub(super) fn load(dir: &Path) -> Snapshot {
    let (cuts, revision) = match revision(dir) {
        Ok(Revision::Missing) => (Cuts::None, Some(Revision::Missing)),
        Ok(Revision::Present(bytes)) => {
            let cuts = match std::str::from_utf8(&bytes) {
                Ok(text) => parse(text).map_or_else(Cuts::Corrupt, Cuts::Kept),
                Err(_) => Cuts::Corrupt("the file is not text".into()),
            };
            (cuts, Some(Revision::Present(bytes)))
        }
        Err(e) => (Cuts::Unreadable(e.to_string()), None),
    };
    Snapshot { cuts, revision }
}

static TEMPS: AtomicU64 = AtomicU64::new(0);

/// The temporary a save goes through: `cuts.txt.<pid>.<serial>.tmp`, a name cleanup and
/// discard know as the trim's.
fn temp_name(serial: u64) -> String {
    format!("{FILE_NAME}.{}.{serial}.tmp", std::process::id())
}

fn write_atomic(path: &Path, bytes: &[u8], sequence: &AtomicU64) -> io::Result<()> {
    let (temp, mut file) = loop {
        let temp = path.with_file_name(temp_name(sequence.fetch_add(1, Ordering::Relaxed)));
        match fs::File::create_new(&temp) {
            Ok(file) => break (temp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    };
    let written = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        mdcap_library::replace_file(&temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

#[derive(Debug)]
struct TrimConflict;

impl std::fmt::Display for TrimConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "cuts.txt changed since it was read. Reopen the recording to load the saved trim.",
        )
    }
}

impl std::error::Error for TrimConflict {}

pub(super) fn is_conflict(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|cause| cause.is::<TrimConflict>())
}

fn save(dir: &Path, kept: Option<Vec<Range>>, snapshot: &mut Snapshot) -> io::Result<()> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_NAME))?;
    lock.lock()?;
    let current = revision(dir)?;
    if snapshot.revision.as_ref().unwrap_or(&Revision::Missing) != &current {
        return Err(io::Error::other(TrimConflict));
    }
    if matches!(snapshot.cuts, Cuts::Corrupt(_))
        && let Revision::Present(bytes) = &current
    {
        // Keep the original active until the replacement succeeds.
        write_atomic(&dir.join(CORRUPT_NAME), bytes, &TEMPS)?;
    }
    let path = dir.join(FILE_NAME);
    if let Some(kept) = kept {
        let bytes = render(&kept).into_bytes();
        write_atomic(&path, &bytes, &TEMPS)?;
        snapshot.cuts = Cuts::Kept(kept);
        snapshot.revision = Some(Revision::Present(bytes));
    } else {
        if current != Revision::Missing {
            fs::remove_file(path)?;
        }
        snapshot.cuts = Cuts::None;
        snapshot.revision = Some(Revision::Missing);
    }
    Ok(())
}

/// Writes `cuts.txt` off the window thread. Saves in flight are coalesced to the latest, and
/// each acknowledgement identifies the edit written, so the shell can finish closing
/// only once the latest edit is confirmed.
pub(super) struct Saver {
    sender: mpsc::Sender<(u64, Option<Vec<Range>>)>,
}

impl Saver {
    pub fn start(
        dir: PathBuf,
        mut snapshot: Snapshot,
        report: impl Fn(u64, io::Result<()>) + Send + 'static,
    ) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<(u64, Option<Vec<Range>>)>();
        thread::Builder::new()
            .name("trim-save".into())
            .spawn(move || {
                while let Ok(mut latest) = receiver.recv() {
                    while let Ok(newer) = receiver.try_recv() {
                        latest = newer;
                    }
                    report(latest.0, save(&dir, latest.1, &mut snapshot));
                }
            })?;
        Ok(Self { sender })
    }

    pub fn save(&self, edit: u64, kept: Option<Vec<Range>>) -> io::Result<()> {
        self.sender
            .send((edit, kept))
            .map_err(|_| io::Error::other("The trim save worker stopped."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_mux::movie::{Kind, Sample, to_100ns};

    const S: i64 = 10_000_000;

    fn trim() -> Trim {
        Trim::new(10 * S, None)
    }

    fn save_current(dir: &Path, range: Option<Range>) -> io::Result<()> {
        save(dir, range.map(|r| vec![r]), &mut load(dir))
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mdcap-trim-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn new_trim_keeps_everything_and_a_saved_range_is_clamped() {
        assert!(trim().is_full());
        assert_eq!(trim().saved(), None);
        let t = Trim::new(
            10 * S,
            Some(Range {
                start: -5,
                end: 99 * S,
            }),
        );
        assert!(t.is_full());
        let t = Trim::new(
            10 * S,
            Some(Range {
                start: 2 * S,
                end: 99 * S,
            }),
        );
        assert_eq!(
            t.range(),
            Range {
                start: 2 * S,
                end: 10 * S
            }
        );
        // A range wholly past this clip's end is ignored.
        let t = Trim::new(
            10 * S,
            Some(Range {
                start: 11 * S,
                end: 12 * S,
            }),
        );
        assert!(t.is_full());
        // So is an empty clip.
        assert!(Trim::new(0, None).is_full());
    }

    #[test]
    fn in_and_out_are_clamped_to_the_clip() {
        let mut t = trim();
        t.set_in(3 * S);
        assert!(t.set_in(-S));
        assert_eq!(t.range().start, 0);
        assert!(!t.set_in(0), "no change is no edit");
        assert!(t.set_in(99 * S));
        assert_eq!(
            t.range(),
            Range {
                start: 10 * S - MIN_SPAN,
                end: 10 * S
            }
        );
        let mut t = trim();
        assert!(t.set_out(-S));
        assert_eq!(
            t.range(),
            Range {
                start: 0,
                end: MIN_SPAN
            }
        );
        let mut t = trim();
        assert!(!t.set_out(99 * S));
        assert!(t.is_full());
    }

    #[test]
    fn in_after_out_moves_the_out_point_to_the_end_and_out_before_in_the_in_point_to_the_start() {
        let mut t = trim();
        t.set_in(2 * S);
        t.set_out(5 * S);
        t.set_in(7 * S);
        assert_eq!(
            t.range(),
            Range {
                start: 7 * S,
                end: 10 * S
            }
        );
        t.set_out(3 * S);
        assert_eq!(
            t.range(),
            Range {
                start: 0,
                end: 3 * S
            }
        );
        // Exactly at the other point is also "after".
        t.set_in(3 * S);
        assert_eq!(
            t.range(),
            Range {
                start: 3 * S,
                end: 10 * S
            }
        );
        t.set_out(3 * S);
        assert_eq!(
            t.range(),
            Range {
                start: 0,
                end: 3 * S
            }
        );
    }

    #[test]
    fn handles_cannot_cross() {
        let mut t = trim();
        t.set_in(2 * S);
        t.set_out(6 * S);
        t.begin_drag();
        t.drag(Handle::Start, 9 * S, None);
        assert_eq!(
            t.range(),
            Range {
                start: 6 * S - MIN_SPAN,
                end: 6 * S
            }
        );
        t.drag(Handle::Start, -3 * S, None);
        assert_eq!(t.range().start, 0);
        t.drag(Handle::End, -S, None);
        assert_eq!(
            t.range(),
            Range {
                start: 0,
                end: MIN_SPAN
            }
        );
        t.drag(Handle::End, 50 * S, None);
        assert_eq!(t.range().end, 10 * S);
        assert!(t.end_drag());
        // The whole drag is one step.
        assert!(t.undo());
        assert_eq!(
            t.range(),
            Range {
                start: 2 * S,
                end: 6 * S
            }
        );
        assert!(t.undo());
        assert_eq!(
            t.range(),
            Range {
                start: 2 * S,
                end: 10 * S
            }
        );
        assert!(t.undo());
        assert!(t.is_full());
        assert!(!t.undo());
    }

    #[test]
    fn a_drag_that_ends_where_it_began_is_not_an_edit_and_drags_need_a_grab() {
        let mut t = trim();
        t.drag(Handle::Start, 4 * S, None);
        assert!(t.is_full(), "no grab, no move");
        t.begin_drag();
        t.drag(Handle::Start, 4 * S, None);
        t.drag(Handle::Start, 0, None);
        assert!(!t.end_drag());
        assert!(!t.undo());
        assert!(!t.end_drag());
    }

    #[test]
    fn undo_takes_back_edits_one_at_a_time_up_to_a_depth() {
        let mut t = trim();
        for i in 1..=5 {
            assert!(t.set_in(i * S));
        }
        for i in (0..5).rev() {
            assert!(t.undo());
            assert_eq!(t.range().start, i * S);
        }
        assert!(!t.undo());
        for i in 0..150 {
            t.set_in(S + i * 1000);
        }
        let mut steps = 0;
        while t.undo() {
            steps += 1;
        }
        assert_eq!(steps, mdcap_model::trim::UNDO_DEPTH);
    }

    #[test]
    fn undo_is_ignored_during_a_drag() {
        let mut t = trim();
        t.set_in(S);
        t.begin_drag();
        t.drag(Handle::Start, 3 * S, None);
        assert!(!t.undo());
        assert_eq!(t.range().start, 3 * S);
    }

    #[test]
    fn cuts_text_round_trips() {
        let r = Range {
            start: 12_345,
            end: 98_765_432,
        };
        assert_eq!(parse(&render(&[r])), Ok(vec![r]));
        assert_eq!(
            parse("# note\r\n\r\nmdcap-cuts 1\r\n keep 1 2 \r\n"),
            Ok(vec![Range { start: 1, end: 2 }])
        );
    }

    #[test]
    fn corrupt_cuts_text_is_rejected() {
        for bad in [
            "",
            "\n\n",
            "keep 1 2\n",
            "mdcap-cuts 1\n",
            "mdcap-cuts 1\nkeep 1\n",
            "mdcap-cuts 1\nkeep 1 2 3\n",
            "mdcap-cuts 1\nkeep a b\n",
            "mdcap-cuts 1\nkeep 5 5\n",
            "mdcap-cuts 1\nkeep 9 5\n",
            "mdcap-cuts 1\nkeep -1 5\n",
            "mdcap-cuts 1\nkeep 0 99999999999999999999999\n",
            "mdcap-cuts 1\nkeep 1 2\nkeep 3 4\n",
            "mdcap-cuts 1\ncut 1 2\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn every_name_the_writer_uses_is_one_cleanup_knows() {
        for name in [FILE_NAME, CORRUPT_NAME, LOCK_NAME] {
            assert!(mdcap_library::owned::RECORDING.contains(&name), "{name}");
        }
        for serial in [0, 1, u64::MAX] {
            assert!(mdcap_library::owned::is_cuts_temp(&temp_name(serial)));
        }
    }

    #[test]
    fn save_and_load_round_trip_with_no_temp_left_behind() {
        let d = dir("roundtrip");
        assert_eq!(load(&d).cuts, Cuts::None);
        let a = Range {
            start: S,
            end: 5 * S,
        };
        save_current(&d, Some(a)).unwrap();
        assert_eq!(load(&d).cuts, Cuts::Kept(vec![a]));
        let b = Range {
            start: 2 * S,
            end: 3 * S,
        };
        save_current(&d, Some(b)).unwrap();
        assert_eq!(load(&d).cuts, Cuts::Kept(vec![b]));
        let mut names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, [FILE_NAME, LOCK_NAME]);
        save_current(&d, None).unwrap();
        assert_eq!(load(&d).cuts, Cuts::None);
        save_current(&d, None).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn several_kept_pieces_round_trip_as_version_2() {
        let d = dir("pieces");
        let pieces = vec![
            Range { start: 0, end: S },
            Range {
                start: 2 * S,
                end: 3 * S,
            },
        ];
        save(&d, Some(pieces.clone()), &mut load(&d)).unwrap();
        assert!(
            fs::read_to_string(d.join(FILE_NAME))
                .unwrap()
                .starts_with("mdcap-cuts 2\n")
        );
        assert_eq!(load(&d).cuts, Cuts::Kept(pieces));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn marking_and_cutting_a_piece_closes_up_around_whole_pictures() {
        let (t, duration) = thirty();
        let frames = Frames::new(&t, duration);
        let at = |n: u64| to_100ns(n * 1000 / 30, 1000);
        let mut trim = Trim::new(duration, None);
        // Pictures 30 to 59 marked: the cut runs from picture 30 to where 59 stops showing.
        trim.mark_cut(Handle::Start, at(30), &frames);
        trim.mark_cut(Handle::End, at(59), &frames);
        assert!(trim.cut_marked());
        assert_eq!(
            trim.kept(),
            [
                Range {
                    start: 0,
                    end: at(30)
                },
                Range {
                    start: frames.frame_end(at(59)),
                    end: duration
                },
            ]
        );
        assert_eq!(trim.marks(), (None, None));
        // A saved file with pieces between pictures opens on whole pictures.
        let loose = [
            Range {
                start: 0,
                end: at(30) - 1,
            },
            Range {
                start: at(60) + 1,
                end: duration,
            },
        ];
        let normal = frames.normalize_kept(&loose);
        assert_eq!(normal.len(), 2);
        assert_eq!(normal[1].start, at(61));
        assert!(trim.restore(at(45)));
        assert!(trim.is_full());
    }

    #[test]
    fn a_failed_write_leaves_the_old_file_and_no_temp() {
        let d = dir("failed");
        // The destination is a directory, so the final rename fails.
        fs::create_dir(d.join(FILE_NAME)).unwrap();
        assert!(save_current(&d, Some(Range { start: 0, end: S })).is_err());
        let mut names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, [FILE_NAME, LOCK_NAME], "no temp file is left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn temp_names_are_unique_and_never_reuse_a_leftover() {
        let d = dir("temps");
        // A leftover of an older crashed save does not stop a new one.
        let leftover = d.join(format!("{FILE_NAME}.{}.0.tmp", std::process::id()));
        fs::write(&leftover, "old").unwrap();
        let range = Range { start: 3, end: 9 };
        write_atomic(
            &d.join(FILE_NAME),
            render(&[range]).as_bytes(),
            &AtomicU64::new(0),
        )
        .unwrap();
        assert_eq!(load(&d).cuts, Cuts::Kept(vec![range]));
        assert_eq!(fs::read(&leftover).unwrap(), b"old");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_quarantine_does_not_overwrite_the_bad_file() {
        let d = dir("quarantine-fail");
        fs::write(d.join(FILE_NAME), "garbage").unwrap();
        // The set-aside name is taken by a non-empty directory, so the rename fails.
        fs::create_dir(d.join(CORRUPT_NAME)).unwrap();
        fs::write(d.join(CORRUPT_NAME).join("x"), "x").unwrap();
        assert!(save_current(&d, Some(Range { start: 1, end: 2 })).is_err());
        assert_eq!(fs::read_to_string(d.join(FILE_NAME)).unwrap(), "garbage");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_saver_keeps_the_quarantine_pending_until_a_save_succeeds() {
        let d = dir("pending-quarantine");
        fs::write(d.join(FILE_NAME), "garbage").unwrap();
        fs::create_dir(d.join(CORRUPT_NAME)).unwrap();
        fs::write(d.join(CORRUPT_NAME).join("x"), "x").unwrap();
        let (tx, rx) = mpsc::channel();
        let saver =
            Saver::start(d.clone(), load(&d), move |_, r| tx.send(r.is_ok()).unwrap()).unwrap();
        saver
            .save(1, Some(vec![Range { start: 1, end: 2 }]))
            .unwrap();
        assert!(!rx.recv().unwrap());
        assert_eq!(fs::read_to_string(d.join(FILE_NAME)).unwrap(), "garbage");
        fs::remove_dir_all(d.join(CORRUPT_NAME)).unwrap();
        saver
            .save(2, Some(vec![Range { start: 1, end: 2 }]))
            .unwrap();
        assert!(rx.recv().unwrap());
        drop(saver);
        assert_eq!(fs::read_to_string(d.join(CORRUPT_NAME)).unwrap(), "garbage");
        assert_eq!(load(&d).cuts, Cuts::Kept(vec![Range { start: 1, end: 2 }]));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_read_error_is_not_a_corrupt_file() {
        let d = dir("unreadable");
        // A directory named cuts.txt cannot be read as a file.
        fs::create_dir(d.join(FILE_NAME)).unwrap();
        assert!(matches!(load(&d).cuts, Cuts::Unreadable(_)));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn redo_puts_back_what_undo_took_until_a_new_edit() {
        let mut t = trim();
        t.set_in(S);
        t.set_out(5 * S);
        let edited = t.range();
        assert!(!t.redo());
        assert!(t.undo() && t.undo());
        assert!(t.redo());
        assert_eq!(t.range().start, S);
        assert!(t.redo());
        assert_eq!(t.range(), edited);
        assert!(!t.redo());
        assert!(t.undo());
        t.set_in(2 * S);
        assert!(!t.redo(), "a new edit forgets the undone ones");
    }

    /// 30 pictures a second for 3 s.
    fn thirty() -> (Track, i64) {
        let frames: Vec<_> = (0..90u64).map(|i| (i * 1000 / 30, 0)).collect();
        (track(1000, &frames), 3 * S)
    }

    #[test]
    fn a_dragged_range_always_holds_a_picture() {
        let (t, duration) = thirty();
        let frames = Frames::new(&t, duration);
        let mut trim = Trim::new(duration, None);
        let at = |n: u64| to_100ns(n * 1000 / 30, 1000);
        // Keep pictures 30 to 33 (the end is where picture 33 stops being shown).
        trim.set_in(at(30));
        trim.set_out(frames.frame_end(at(33)));
        // The in handle dragged far to the right stops on the last picture in the range.
        trim.begin_drag();
        let edge = frames.nearest(at(60)).unwrap();
        trim.drag(Handle::Start, edge, frames.latest_in(trim.range().end));
        assert_eq!(trim.range().start, at(33));
        assert!(trim.end_drag());
        assert!(trim.undo());
        // The out handle dragged far to the left stops after the first picture in it.
        trim.begin_drag();
        let edge = frames.frame_end(frames.floor(at(3)).unwrap());
        trim.drag(Handle::End, edge, frames.earliest_out(trim.range().start));
        assert_eq!(trim.range().end, frames.frame_end(at(30)));
        assert!(trim.end_drag());
        // Between two pictures there is still one inside.
        let r = trim.range();
        assert!(frames.floor(r.end - 1).is_some_and(|p| r.contains(p)));
    }

    #[test]
    fn keyboard_marks_preserve_a_single_high_rate_frame() {
        let track = track(1_000, &[(0, 0), (7, 0), (14, 0)]);
        let frames = Frames::new(&track, 210_000);
        let mut trim = Trim::new(210_000, None);
        assert!(trim.mark(Handle::End, 0, &frames));
        assert_eq!(
            trim.range(),
            Range {
                start: 0,
                end: 70_000
            }
        );
        assert!(trim.mark(Handle::Start, 140_000, &frames));
        assert_eq!(
            trim.range(),
            Range {
                start: 140_000,
                end: 210_000
            }
        );
        assert_eq!(frames.out_edge(140_000), 140_000);
    }

    #[test]
    fn pre_first_seek_and_saved_gap_both_keep_an_indexed_picture() {
        let track = track(1_000, &[(50, 0), (83, 0), (116, 0)]);
        let frames = Frames::new(&track, 1_500_000);
        let mut trim = Trim::new(1_500_000, None);
        assert!(trim.mark(Handle::End, 0, &frames));
        assert_eq!(
            trim.range(),
            Range {
                start: 0,
                end: 830_000
            }
        );
        assert_eq!(
            frames.normalize(Range {
                start: 0,
                end: 500_000
            }),
            trim.range()
        );
        assert_eq!(
            frames.normalize(Range {
                start: 510_000,
                end: 900_000
            }),
            Range {
                start: 830_000,
                end: 900_000
            }
        );
    }

    #[test]
    fn a_late_first_picture_keeps_the_whole_clip_whole() {
        // The first picture comes 50 ms in.
        let t = track(1000, &[(50, 0), (83, 0), (116, 0)]);
        let frames = Frames::new(&t, 150 * 10_000);
        assert_eq!(frames.in_edge(frames.first().unwrap()), 0);
        assert_eq!(frames.in_edge(-1), 0);
        assert_eq!(
            frames.in_edge(frames.next(frames.first().unwrap()).unwrap()),
            830_000
        );
        let mut trim = Trim::new(150 * 10_000, None);
        assert!(!trim.set_in(frames.in_edge(frames.first().unwrap())));
        assert!(trim.is_full());
    }

    #[test]
    fn a_corrupt_file_is_reported_then_set_aside_by_the_first_save() {
        let d = dir("corrupt");
        fs::write(d.join(FILE_NAME), "garbage").unwrap();
        assert!(matches!(load(&d).cuts, Cuts::Corrupt(_)));
        fs::write(d.join(FILE_NAME), [0xff, 0xfe, 0]).unwrap();
        assert!(matches!(load(&d).cuts, Cuts::Corrupt(_)));
        fs::write(d.join(FILE_NAME), "garbage").unwrap();
        let r = Range {
            start: S,
            end: 2 * S,
        };
        save_current(&d, Some(r)).unwrap();
        assert_eq!(load(&d).cuts, Cuts::Kept(vec![r]));
        assert_eq!(fs::read_to_string(d.join(CORRUPT_NAME)).unwrap(), "garbage");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_saver_acknowledges_the_latest_edit() {
        let d = dir("saver");
        let (sent, reports) = mpsc::channel();
        let saver = Saver::start(d.clone(), load(&d), move |edit, result| {
            sent.send((edit, result)).unwrap();
        })
        .unwrap();
        for edit in 1..=20 {
            saver
                .save(
                    edit,
                    Some(vec![Range {
                        start: edit as i64,
                        end: 100,
                    }]),
                )
                .unwrap();
        }
        loop {
            let (edit, result) = reports
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            result.unwrap();
            if edit == 20 {
                break;
            }
        }
        assert_eq!(
            load(&d).cuts,
            Cuts::Kept(vec![Range {
                start: 20,
                end: 100
            }])
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stale_editors_cannot_replace_or_remove_another_edit() {
        let d = dir("stale");
        fs::write(d.join(FILE_NAME), b"bad cuts").unwrap();
        let mut first = load(&d);
        let mut second = load(&d);
        let range = Range {
            start: 10,
            end: 100,
        };
        save(&d, Some(vec![range]), &mut first).unwrap();
        assert!(is_conflict(&save(&d, None, &mut second).unwrap_err()));
        assert!(
            save(
                &d,
                Some(vec![Range {
                    start: 20,
                    end: 100
                }]),
                &mut second
            )
            .is_err()
        );
        assert_eq!(load(&d).cuts, Cuts::Kept(vec![range]));
        assert_eq!(fs::read(d.join(CORRUPT_NAME)).unwrap(), b"bad cuts");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn formerly_unreadable_cuts_are_preserved_on_retry() {
        let d = dir("retry");
        let path = d.join(FILE_NAME);
        fs::create_dir(&path).unwrap();
        let mut opened = load(&d);
        assert!(matches!(opened.cuts, Cuts::Unreadable(_)));
        assert!(save(&d, None, &mut opened).is_err());
        fs::remove_dir(&path).unwrap();
        let saved = Range {
            start: 10,
            end: 100,
        };
        fs::write(&path, render(&[saved])).unwrap();
        assert!(save(&d, None, &mut opened).is_err());
        assert_eq!(load(&d).cuts, Cuts::Kept(vec![saved]));
        fs::remove_dir_all(&d).unwrap();
    }

    fn track(timescale: u32, frames: &[(u64, i32)]) -> Track {
        let mut samples = Vec::new();
        for (i, &(time, cto)) in frames.iter().enumerate() {
            let next = frames.get(i + 1).map_or(time + 1, |f| f.0);
            samples.push(Sample {
                offset: 0,
                size: 1,
                time,
                duration: (next - time) as u32,
                cto,
                key: i == 0,
            });
        }
        Track {
            id: 1,
            kind: Kind::Video,
            timescale,
            width: 16,
            height: 16,
            entry: Vec::new(),
            samples,
        }
    }

    /// A variable frame rate clip with B-frame reordering: decode order I P B B P B, gaps
    /// of 1, 2, 5, 1 and 3 ticks of 1/1000 s between presentations.
    fn vfr() -> (Track, Vec<i64>) {
        // (dts, cto) in decode order; pts = dts + cto.
        let frames = [(0, 0), (10, 30), (20, -10), (30, -10), (40, 70), (50, 0)];
        let t = track(1000, &frames);
        let mut expected: Vec<_> = frames
            .iter()
            .map(|&(d, c)| to_100ns((d as i64 + i64::from(c)) as u64, 1000))
            .collect();
        expected.sort_unstable();
        (t, expected)
    }

    #[test]
    fn stepping_follows_real_presentation_time_in_both_directions() {
        let (t, pts) = vfr();
        assert!(pts.windows(2).all(|w| w[0] < w[1]), "distinct pts");
        let end = 120 * 10_000;
        let frames = Frames::new(&t, end);
        let mut seen = vec![pts[0]];
        while let Some(next) = frames.next(*seen.last().unwrap()) {
            seen.push(next);
        }
        assert_eq!(seen, pts);
        let mut back = vec![*pts.last().unwrap()];
        while let Some(previous) = frames.previous(*back.last().unwrap()) {
            back.push(previous);
        }
        back.reverse();
        assert_eq!(back, pts);
        // Uneven gaps are really stepped over one frame at a time.
        let gaps: Vec<_> = pts.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().any(|g| *g != gaps[0]));
        assert_eq!(frames.previous(pts[0]), None);
        assert_eq!(frames.next(*pts.last().unwrap()), None);
    }

    #[test]
    fn frame_lookup_between_frames_and_the_end_of_the_last() {
        let (t, pts) = vfr();
        let end = 120 * 10_000;
        let frames = Frames::new(&t, end);
        let mid = (pts[2] + pts[3]) / 2;
        assert_eq!(frames.floor(mid), Some(pts[2]));
        assert_eq!(frames.after(mid), Some(pts[3]));
        assert_eq!(frames.nearest(pts[2] + 1), Some(pts[2]));
        assert_eq!(frames.nearest(pts[3] - 1), Some(pts[3]));
        assert_eq!(frames.nearest(-5), Some(pts[0]));
        assert_eq!(frames.nearest(1_000 * S), Some(*pts.last().unwrap()));
        assert_eq!(frames.frame_end(pts[1]), pts[2]);
        assert_eq!(frames.frame_end(*pts.last().unwrap()), end);
        assert_eq!(frames.floor(-1), None);
    }

    #[test]
    fn stepping_a_long_clip_with_reordering_finds_every_frame() {
        // A 60 fps clip with a repeating I B B P pattern and some dropped frames.
        let mut frames = Vec::new();
        let mut pts_list = Vec::new();
        let mut slot = 0u64;
        for gop in 0..400u64 {
            let base = gop * 4 + slot;
            // Presentation slots base..base+3; decoded as slot 3, 0, 1, 2.
            let order = [3u64, 0, 1, 2];
            for (n, p) in order.iter().enumerate() {
                let dts = base + n as u64;
                frames.push((dts * 16, ((base + p) as i64 - dts as i64) as i32 * 16));
                pts_list.push((base + p) * 16);
            }
            slot += u64::from(gop % 7 == 0);
        }
        let t = track(1000, &frames);
        pts_list.sort_unstable();
        let expect: Vec<_> = pts_list.iter().map(|&p| to_100ns(p, 1000)).collect();
        let f = Frames::new(&t, i64::MAX);
        let mut at = expect[0];
        let mut count = 1;
        while let Some(n) = f.next(at) {
            assert_eq!(n, expect[count]);
            at = n;
            count += 1;
        }
        assert_eq!(count, expect.len());
    }
}
