//! R3a: finishing a recording.
//!
//! After [`crate::RecFileWorker::close`] reports `finished`, [`finish_recording`] turns
//! `clip.part.mp4` into `clip.mp4`, in this order, each step durable before the next:
//!
//! 1. the part's index is read by a streaming range scan ([`read_fragmented_index`]);
//! 2. if the scan covers the whole part and free space allows, [`progressive`] describes the
//!    ordinary file and it is written to a sibling temp: the header, then each source range
//!    copied in bounded chunks;
//! 3. the temp is read back with the finished-file reader and its sample table compared with
//!    the part's, including every sample's bytes;
//! 4. the temp is published as `clip.mp4` by atomic rename (never over an existing file) and
//!    the folder is synced;
//! 5. `Finished` is journaled, the part is deleted, and the marker (the lease) is retired.
//!
//! If the scan stops early, space is short, or the rewrite or its check fails, the fragmented
//! part itself is renamed to `clip.mp4` and retains all its bytes. The part is only
//! ever deleted after a verified replacement is published, so an interruption anywhere leaves
//! the part, the published clip, or both, for recovery (R3b).

use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use mdcap_model::journal::Record;
use mdcap_mux::{
    movie::{Movie, Rewrite, progressive},
    reader::read_index,
    reader_frag::read_fragmented_index,
};

use crate::{
    CloseReport, FreeSpace, StartedRecording, append, journal_tail, recording::lock_journal,
    sync_dir,
};

/// The name of a finished recording's file.
pub const CLIP_FILE: &str = "clip.mp4";

/// Free space that must remain beyond the rewritten file's size for the rewrite to run.
pub const SCRATCH_MARGIN: u64 = 64 << 20;

/// The copy buffer: source ranges are copied in pieces of at most this size.
const CHUNK: usize = 1 << 20;

/// Which form `clip.mp4` was published in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Published {
    /// An ordinary MP4 with the index at the front, verified against the part.
    Progressive,
    /// The fragmented part itself, renamed.
    Fragmented,
}

/// What [`finish_recording`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finish {
    pub path: PathBuf,
    pub published: Published,
    pub duration_ms: u64,
    pub bytes: u64,
    /// Why the progressive rewrite was skipped or abandoned, when it was.
    pub fallback: Option<String>,
}

/// Frames the video pipeline could not keep, grouped by the admission stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordingDrops {
    pub encoder_credit: u64,
    pub encoder_surface: u64,
    pub encoder_key_wait: u64,
    pub disk: u64,
    pub capture: u64,
    pub mux: u64,
}

impl RecordingDrops {
    pub fn total(self) -> u64 {
        self.encoder_credit
            + self.encoder_surface
            + self.encoder_key_wait
            + self.disk
            + self.capture
            + self.mux
    }

    fn journal_fields(self) -> Vec<String> {
        [
            ("drop_encoder_credit", self.encoder_credit),
            ("drop_encoder_surface", self.encoder_surface),
            ("drop_encoder_key_wait", self.encoder_key_wait),
            ("drop_disk", self.disk),
            ("drop_capture", self.capture),
            ("drop_mux", self.mux),
        ]
        .map(|(key, value)| format!("{key}={value}"))
        .into()
    }
}

/// The points of the finish where a test can stop it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Step {
    /// The temp is written and synced.
    Written,
    /// The temp matched the part.
    Verified,
    /// `clip.mp4` exists and the folder is synced.
    Published,
    /// `Finished` is in the journal.
    Journaled,
    /// The part is gone.
    PartRetired,
}

/// Finishes the recording once close reports success and the worker has released its share
/// of the lease. Otherwise the part stays available for recovery when the worker exits.
/// A part without a usable header or video sample is also left for recovery.
pub fn finish_recording(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
) -> io::Result<Finish> {
    finish_with(root, started, close, space, |_| Ok(()))
}

/// Finishes and records the video drop counts in the Finished journal entry.
pub fn finish_recording_with_drops(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    drops: RecordingDrops,
) -> io::Result<Finish> {
    finish_with_extra(root, started, close, space, drops.journal_fields(), |_| {
        Ok(())
    })
}

pub(crate) fn finish_with(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<Finish> {
    finish_with_extra(root, started, close, space, Vec::new(), checkpoint)
}

fn finish_with_extra(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    extra: Vec<String>,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<Finish> {
    if !close.finished || !started.owns_lease_alone() {
        return Err(io::Error::other(
            "The file worker did not drain; the part is left for recovery",
        ));
    }
    let directory = started.directory.clone();
    let part = started.part_path();
    let clip = directory.join(CLIP_FILE);
    let scanned = read_fragmented_index(&mut File::open(&part)?)?;
    let duration_ms = duration_ms(&scanned.movie);
    let rewritten = if scanned.problem.is_none() && scanned.whole_end == scanned.file_len {
        rewrite(&part, &directory, &scanned.movie, space, &checkpoint)
    } else {
        let why = scanned.problem.unwrap_or("unindexed bytes at end of file");
        Err(Rewrote::Skipped(format!(
            "fragment scan stopped after {} of {} bytes: {why}",
            scanned.whole_end, scanned.file_len
        )))
    };
    let rewritten = rewritten.and_then(|temp| {
        if let Err(error) = crate::publish(&temp, &clip, false) {
            let _ = fs::remove_file(&temp);
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Err(Rewrote::Stopped(error));
            }
            return Err(skip("publish the rewrite")(error));
        }
        sync_dir(&directory).map_err(Rewrote::Stopped)?;
        #[cfg(not(windows))]
        crate::remove(&temp).map_err(Rewrote::Stopped)?;
        Ok(())
    });

    let mut fallback = None;
    let published = match rewritten {
        Ok(()) => Published::Progressive,
        Err(Rewrote::Stopped(e)) => return Err(e),
        Err(Rewrote::Skipped(why)) => {
            fallback = Some(why);
            crate::publish(&part, &clip, false)?;
            sync_dir(&directory)?;
            Published::Fragmented
        }
    };
    checkpoint(Step::Published)?;
    let bytes = fs::metadata(&clip)?.len();
    {
        let _lock = lock_journal(root)?;
        let (mut file, tail) = journal_tail(root)?;
        append(
            &mut file,
            &tail,
            [Record::Finished {
                id: started.id,
                duration_ms,
                bytes,
                extra,
            }],
        )?;
    }
    checkpoint(Step::Journaled)?;
    // The non-Windows publisher leaves the original hard link in place. Retire it only
    // after the destination is durable and Finished has been journaled.
    if published == Published::Progressive || cfg!(not(windows)) {
        crate::remove(&part)?;
        sync_dir(&directory)?;
    }
    checkpoint(Step::PartRetired)?;
    started.retire(root)?;
    Ok(Finish {
        path: clip,
        published,
        duration_ms,
        bytes,
        fallback,
    })
}

/// The movie's presentation length, rounded up to a millisecond.
fn duration_ms(movie: &Movie) -> u64 {
    let end = movie
        .tracks
        .iter()
        .map(|t| t.presentation_end_100ns())
        .max()
        .unwrap_or(0);
    (end.max(0) as u64).div_ceil(10_000)
}

enum Rewrote {
    /// A test stop or an error after which nothing should be published.
    Stopped(io::Error),
    /// The rewrite could not run or did not verify; publish the part instead.
    Skipped(String),
}

/// Writes and verifies the progressive temp; returns its path.
fn rewrite(
    part: &Path,
    directory: &Path,
    movie: &Movie,
    space: &dyn FreeSpace,
    checkpoint: &impl Fn(Step) -> io::Result<()>,
) -> Result<PathBuf, Rewrote> {
    let plan = progressive(movie).map_err(|e| Rewrote::Skipped(format!("no rewrite: {e}")))?;
    let needed = plan.len().saturating_add(SCRATCH_MARGIN);
    match space.free_bytes(directory) {
        Ok(free) if free >= needed => {}
        Ok(free) => {
            return Err(Rewrote::Skipped(format!(
                "{free} bytes free, {needed} needed for the rewrite"
            )));
        }
        Err(e) => return Err(Rewrote::Skipped(format!("free space unknown: {e}"))),
    }
    let (temp, out) = crate::create_sibling_temp(directory, false, &crate::NEXT_TEMP)
        .map_err(skip("create the temp"))?;
    let result = (|| {
        let mut out = out;
        let mut src = File::open(part).map_err(skip("open the part"))?;
        copy_plan(&mut src, &mut out, &plan).map_err(skip("write the temp"))?;
        out.sync_all().map_err(skip("sync the temp"))?;
        drop(out);
        checkpoint(Step::Written).map_err(Rewrote::Stopped)?;
        verify(&mut src, &temp, movie, &plan)?;
        checkpoint(Step::Verified).map_err(Rewrote::Stopped)
    })();
    match result {
        Ok(()) => Ok(temp),
        Err(e) => {
            let _ = fs::remove_file(&temp);
            Err(e)
        }
    }
}

fn skip(what: &'static str) -> impl Fn(io::Error) -> Rewrote {
    move |e| Rewrote::Skipped(format!("could not {what}: {e}"))
}

fn copy_plan(src: &mut File, out: &mut File, plan: &Rewrite) -> io::Result<()> {
    out.write_all(&plan.header)?;
    let mut buf = vec![0u8; CHUNK];
    for c in &plan.copies {
        src.seek(SeekFrom::Start(c.offset))?;
        let mut left = c.len;
        while left > 0 {
            let n = left.min(CHUNK as u64) as usize;
            src.read_exact(&mut buf[..n])?;
            out.write_all(&buf[..n])?;
            left -= n as u64;
        }
    }
    Ok(())
}

/// Reads the temp back with the finished-file reader and compares it with the part's movie.
fn verify(part: &mut File, temp: &Path, movie: &Movie, plan: &Rewrite) -> Result<(), Rewrote> {
    let bad = |why: &str| Rewrote::Skipped(format!("the rewrite did not verify: {why}"));
    let mut file = File::open(temp).map_err(skip("open the temp"))?;
    if file.metadata().map_err(skip("read the temp"))?.len() != plan.len() {
        return Err(bad("wrong length"));
    }
    let read = read_index(&mut file).map_err(|e| bad(&e.to_string()))?;
    if read.tracks.len() != movie.tracks.len() {
        return Err(bad("track count"));
    }
    let mut source = vec![0u8; CHUNK];
    let mut rewritten = vec![0u8; CHUNK];
    for (a, b) in movie.tracks.iter().zip(&read.tracks) {
        if (a.id, a.kind, a.timescale, a.width, a.height, &a.entry)
            != (b.id, b.kind, b.timescale, b.width, b.height, &b.entry)
            || a.samples.len() != b.samples.len()
        {
            return Err(bad("track description or sample count"));
        }
        // The plan's copy ranges and each track's source offsets are in file order.
        let mut copies = plan.copies.iter();
        let mut copy = copies.next();
        let mut dest = plan.header.len() as u64;
        for (x, y) in a.samples.iter().zip(&b.samples) {
            if (x.size, x.time, x.duration, x.cto, x.key)
                != (y.size, y.time, y.duration, y.cto, y.key)
            {
                return Err(bad("sample table"));
            }
            let end = x.offset + u64::from(x.size);
            while let Some(range) = copy {
                if end <= range.offset + range.len {
                    break;
                }
                dest += range.len;
                copy = copies.next();
            }
            let range = copy.ok_or_else(|| bad("sample offset"))?;
            if x.offset < range.offset || y.offset != dest + (x.offset - range.offset) {
                return Err(bad("sample offset"));
            }
            part.seek(SeekFrom::Start(x.offset))
                .map_err(skip("seek the part"))?;
            file.seek(SeekFrom::Start(y.offset))
                .map_err(skip("seek the temp"))?;
            let mut left = x.size as usize;
            while left > 0 {
                let n = left.min(CHUNK);
                part.read_exact(&mut source[..n])
                    .map_err(skip("read the part"))?;
                file.read_exact(&mut rewritten[..n])
                    .map_err(skip("read the temp"))?;
                if source[..n] != rewritten[..n] {
                    return Err(bad("sample bytes"));
                }
                left -= n;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "finish_tests.rs"]
mod tests;
