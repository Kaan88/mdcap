//! R3a: finishing a recording.
//!
//! After [`crate::RecFileWorker::close`] reports `finished`, [`finish_recording`] turns
//! `clip.part.mp4` into `clip.mp4`, in this order, each step durable before the next:
//!
//! 1. the part's index is read by a streaming range scan ([`read_fragmented_index`]);
//! 2. if free space allows, [`progressive`] describes the ordinary file and it is written to a
//!    sibling temp: the header, then each source range copied in bounded chunks;
//! 3. the temp is read back with the finished-file reader and its sample table compared with
//!    the part's (count, sizes, times, durations, offsets, keys), plus the first and last
//!    sample's bytes of every track;
//! 4. the temp is published as `clip.mp4` by atomic rename (never over an existing file) and
//!    the folder is synced;
//! 5. `Finished` is journaled, the part is deleted, and the marker (the lease) is retired.
//!
//! If space is short, or the rewrite or its check fails, the fragmented part itself is renamed
//! to `clip.mp4`: it still plays and [`mdcap_mux::reader_frag`] reads it. The part is only
//! ever deleted after a verified replacement is published, so an interruption anywhere leaves
//! the part, the published clip, or both, for recovery (R3b).

use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use mdcap_model::journal::Record;
use mdcap_mux::{
    movie::{Movie, progressive},
    reader::{read_index, read_sample},
    reader_frag::read_fragmented_index,
};

use crate::{CloseReport, FreeSpace, StartedRecording, append, journal_tail, lock, sync_dir};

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

/// Finishes the recording; see the module doc. When `close.finished` is false the worker may
/// still be writing, so nothing is touched: the lease is released and the error says to leave
/// the part for recovery. A part without a usable header or video sample is an error too and
/// is left as it is (discarding an empty take is R14c).
pub fn finish_recording(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
) -> io::Result<Finish> {
    finish_with(root, started, close, space, |_| Ok(()))
}

pub(crate) fn finish_with(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<Finish> {
    if !close.finished {
        started.release();
        return Err(io::Error::other(
            "The file worker did not drain; the part is left for recovery",
        ));
    }
    let directory = started.directory.clone();
    let part = started.part_path();
    let clip = directory.join(CLIP_FILE);
    let movie = read_fragmented_index(&mut File::open(&part)?)?.movie;
    let duration_ms = duration_ms(&movie);

    let mut fallback = None;
    let published = match rewrite(&part, &directory, &movie, space, &checkpoint) {
        Ok(temp) => {
            let done = crate::publish(&temp, &clip, false).and_then(|()| sync_dir(&directory));
            if done.is_err() {
                let _ = fs::remove_file(&temp);
            }
            done?;
            Published::Progressive
        }
        Err(Rewrote::Stopped(e)) => return Err(e),
        Err(Rewrote::Skipped(why)) => {
            fallback = Some(why);
            publish_part(&part, &clip)?;
            sync_dir(&directory)?;
            Published::Fragmented
        }
    };
    checkpoint(Step::Published)?;
    let bytes = fs::metadata(&clip)?.len();
    {
        let _lock = lock(root)?;
        let (mut file, tail) = journal_tail(root)?;
        append(
            &mut file,
            &tail,
            [Record::Finished {
                id: started.id,
                duration_ms,
                bytes,
                extra: vec![],
            }],
        )?;
    }
    checkpoint(Step::Journaled)?;
    if published == Published::Progressive {
        crate::remove(&part)?;
        sync_dir(&directory)?;
    }
    checkpoint(Step::PartRetired)?;
    started.retire()?;
    Ok(Finish {
        path: clip,
        published,
        duration_ms,
        bytes,
        fallback,
    })
}

/// The movie's length: the furthest track end, in milliseconds.
fn duration_ms(movie: &Movie) -> u64 {
    let end = movie
        .tracks
        .iter()
        .map(|t| t.end_100ns())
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

static NEXT: AtomicU64 = AtomicU64::new(0);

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
    let temp = directory.join(format!(
        ".mdcap-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut out = crate::create_temp(&temp, false).map_err(skip("create the temp"))?;
        let mut src = File::open(part).map_err(skip("open the part"))?;
        copy_plan(&mut src, &mut out, &plan).map_err(skip("write the temp"))?;
        out.sync_all().map_err(skip("sync the temp"))?;
        drop(out);
        checkpoint(Step::Written).map_err(Rewrote::Stopped)?;
        verify(&mut src, &temp, movie, plan.len())?;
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

fn copy_plan(src: &mut File, out: &mut File, plan: &mdcap_mux::movie::Rewrite) -> io::Result<()> {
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
fn verify(part: &mut File, temp: &Path, movie: &Movie, len: u64) -> Result<(), Rewrote> {
    let bad = |why: &str| Rewrote::Skipped(format!("the rewrite did not verify: {why}"));
    let mut file = File::open(temp).map_err(skip("open the temp"))?;
    if file.metadata().map_err(skip("read the temp"))?.len() != len {
        return Err(bad("wrong length"));
    }
    let read = read_index(&mut file).map_err(|e| bad(&e.to_string()))?;
    if read.tracks.len() != movie.tracks.len() {
        return Err(bad("track count"));
    }
    for (a, b) in movie.tracks.iter().zip(&read.tracks) {
        if (a.id, a.kind, a.timescale, &a.entry) != (b.id, b.kind, b.timescale, &b.entry)
            || a.samples.len() != b.samples.len()
        {
            return Err(bad("track description or sample count"));
        }
        let same = a.samples.iter().zip(&b.samples).all(|(x, y)| {
            (x.size, x.time, x.duration, x.cto, x.key) == (y.size, y.time, y.duration, y.cto, y.key)
        });
        if !same {
            return Err(bad("sample table"));
        }
        let ends = [
            a.samples.first().zip(b.samples.first()),
            a.samples.last().zip(b.samples.last()),
        ];
        for (x, y) in ends.into_iter().flatten() {
            let px = read_sample(part, x).map_err(skip("read the part"))?;
            let py = read_sample(&mut file, y).map_err(skip("read the temp"))?;
            if px != py {
                return Err(bad("sample bytes"));
            }
        }
    }
    Ok(())
}

/// The low-space form: renames the part to `clip.mp4` (never over an existing file).
fn publish_part(part: &Path, clip: &Path) -> io::Result<()> {
    crate::publish(part, clip, false)?;
    // Off Windows `publish` links; the clip now holds the same file, so the name can go.
    #[cfg(not(windows))]
    crate::remove(part)?;
    Ok(())
}

#[cfg(test)]
#[path = "finish_tests.rs"]
mod tests;
