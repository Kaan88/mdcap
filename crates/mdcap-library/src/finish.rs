//! R3a: finishing a recording.
//!
//! After [`crate::RecFileWorker::close`] reports `finished`, [`finish_recording`] turns
//! `clip.part.mp4` into `clip.mp4`, in this order, each step durable before the next:
//!
//! 1. the part's index is read by a streaming range scan ([`scan_recording_part`]);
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
    time::{Duration, Instant},
};

use mdcap_model::{ids::CaptureId, journal::Record};
use mdcap_mux::{
    movie::{Movie, Rewrite, progressive},
    reader::read_index,
    reader_frag::{Fragmented, movie_of, scan_recording_part},
};

use crate::{
    CloseReport, FreeSpace, StartedRecording, append, journal_tail,
    recording::{
        OwnedFile, RESERVATION_LOCK_WAIT, check_deadline, deadline_now, discard_empty_recording,
        is_deadline, lock_reservation, remove_owned,
    },
    sync_dir, verified_rewrite,
};

/// The name of a finished recording's file.
pub const CLIP_FILE: &str = "clip.mp4";

/// Free space that must remain beyond the rewritten file's size for the rewrite to run.
pub const SCRATCH_MARGIN: u64 = 64 << 20;

/// The copy buffer: source ranges are copied in pieces of at most this size.
const CHUNK: usize = 1 << 20;
const LIVE_REWRITE_LIMIT: Duration = Duration::from_secs(15);

// An effective rate for the rewrite and its verification together. The live deadline still
// stops a rewrite when the volume is slower than the estimate.
const REWRITE_BYTES_PER_SECOND: u64 = 16 << 20;

pub(crate) fn streaming_estimate(bytes: u64) -> Duration {
    Duration::from_millis(
        bytes
            .saturating_mul(1000)
            .div_ceil(REWRITE_BYTES_PER_SECOND),
    )
}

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
    /// Presentation length before rounding to milliseconds.
    pub duration_100ns: u64,
    pub bytes: u64,
    /// The clip is durable and its marker still needs normal recovery to index it.
    pub journal_pending: bool,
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
/// An empty file retires the take and returns `Ok(None)`. Other parts without a usable
/// header or video sample stay available for recovery.
/// If the part exists, create it through `RecFileWorker::start` so the reservation
/// owns its identity. An unverified empty part is kept for recovery.
pub fn finish_recording(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
) -> io::Result<Option<Finish>> {
    finish_with(root, started, close, space, |_| Ok(()))
}

/// Finishes and records the video drop counts in the Finished journal entry. An empty take
/// returns `Ok(None)`, as in [`finish_recording`].
pub fn finish_recording_with_drops(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    drops: RecordingDrops,
) -> io::Result<Option<Finish>> {
    finish_with_extra(root, started, close, space, drops.journal_fields(), |_| {
        Ok(())
    })
}

/// Publishes a drained take while leaving its marker leased by the recorder. This lets a
/// discard confirmed during finalization delete the same take. Retire it when control exits.
pub fn finish_active_recording(
    root: &Path,
    started: &StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    drops: RecordingDrops,
) -> io::Result<Finish> {
    finish_active_recording_with_copy(root, started, close, space, drops, true)
}

/// Publishes a drained take with the folder-copy choice recorded in the journal.
pub fn finish_active_recording_with_copy(
    root: &Path,
    started: &StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    drops: RecordingDrops,
    folder_copy: bool,
) -> io::Result<Finish> {
    require_drained(root, started, close)?;
    let (scan, len) = scan_finished_part(started, close)?;
    let scanned = movie_of(scan, len).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut fields = drops.journal_fields();
    if !folder_copy {
        fields.push("folder-copy=off".into());
    }
    finish_scanned(root, started, &scanned, space, fields, |_| Ok(()))
}

fn scan_finished_part(
    started: &StartedRecording,
    close: &CloseReport,
) -> io::Result<(mdcap_mux::scan::Scanned, u64)> {
    let part = started.part_path();
    if close.status.failed.is_some() {
        // A failed append or sync can leave otherwise valid unacknowledged bytes.
        if close.status.durable_end <= 0 || close.status.durable_bytes == 0 {
            return Err(io::Error::other(
                "The recorder did not acknowledge any video",
            ));
        }
        let mut options = File::options();
        options.read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            };
            options
                .share_mode(FILE_SHARE_READ.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
        }
        let mut file = options.open(&part)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || crate::is_reparse_point(&meta)
            || started.identity(crate::PART_FILE) != Some(OwnedFile::of(&file)?)
        {
            return Err(io::Error::other("The failed recording part was replaced"));
        }
        let end = close.status.durable_bytes;
        match file.metadata()?.len().cmp(&end) {
            std::cmp::Ordering::Less => {
                return Err(io::Error::other("The recording lost acknowledged bytes"));
            }
            std::cmp::Ordering::Greater => {
                file.set_len(end)?;
                file.sync_data()?;
            }
            std::cmp::Ordering::Equal => {}
        }
        return scan_recording_part(&mut file);
    }
    scan_recording_part(&mut File::open(&part)?)
}

pub(crate) fn finish_with(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<Option<Finish>> {
    finish_with_extra(root, started, close, space, Vec::new(), checkpoint)
}

fn require_drained(root: &Path, started: &StartedRecording, close: &CloseReport) -> io::Result<()> {
    if !close.finished || !started.owns_lease_alone() {
        return Err(io::Error::other(
            "The file worker did not drain; the part is left for recovery",
        ));
    }
    if started.discard_requested(root)? {
        return Err(io::Error::other("The recording has a discard intent"));
    }
    Ok(())
}

fn finish_with_extra(
    root: &Path,
    started: StartedRecording,
    close: &CloseReport,
    space: &dyn FreeSpace,
    extra: Vec<String>,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<Option<Finish>> {
    require_drained(root, &started, close)?;
    let (scan, len) = scan_finished_part(&started, close)?;
    if len == 0 {
        discard_empty_recording(root, &started)?;
        return Ok(None);
    }
    let scanned = movie_of(scan, len).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let finished = finish_scanned(root, &started, &scanned, space, extra, checkpoint)?;
    if !finished.journal_pending && !started.part_path().try_exists()? {
        started.retire(root)?;
    }
    Ok(Some(finished))
}

fn finish_scanned(
    root: &Path,
    started: &StartedRecording,
    scanned: &Fragmented,
    space: &dyn FreeSpace,
    extra: Vec<String>,
    checkpoint: impl Fn(Step) -> io::Result<()>,
) -> io::Result<Finish> {
    let directory = &started.directory;
    let part = started.part_path();
    let options = RewriteOptions {
        space,
        deadline: Some(deadline_now() + LIVE_REWRITE_LIMIT),
        checkpoint: &checkpoint,
    };
    let prepared = if started.has_unverified_media() {
        PreparedPart::Fragmented("the part has no verified file identity".into())
    } else {
        prepare_part(&part, directory, scanned, false, &options)?
    };
    let mut finished = publish_part(&part, directory, &scanned.movie, prepared, Some(started))?;
    checkpoint(Step::Published)?;
    {
        let _lock = match lock_reservation(root, deadline_now() + RESERVATION_LOCK_WAIT) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                finished.journal_pending = true;
                return Ok(finished);
            }
            Err(error) => return Err(error),
        };
        append_finished(root, started.id, &finished, extra)?;
    }
    checkpoint(Step::Journaled)?;
    if finished.published == Published::Progressive || cfg!(not(windows)) {
        if let Some(owned) = started.identity(crate::PART_FILE) {
            remove_owned(&part, owned)?;
        }
        if let Some(owned) = started.identity(verified_rewrite::RECEIPT) {
            match remove_owned(&directory.join(verified_rewrite::RECEIPT), owned) {
                // A replaced receipt is irrelevant once the clip has been journaled.
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                result => result?,
            }
        }
        sync_dir(directory)?;
    }
    checkpoint(Step::PartRetired)?;
    Ok(finished)
}

/// The caller holds the journal lock.
pub(crate) fn append_finished(
    root: &Path,
    id: CaptureId,
    finish: &Finish,
    mut extra: Vec<String>,
) -> io::Result<()> {
    if !extra.iter().any(|field| field == "folder-copy=off") {
        extra.push(crate::completion::EXPORT_OWED.into());
    }
    // The receipt is created by completion after the take's lease is settled. Finished
    // alone is enough to rediscover the obligation if the handoff fails.
    let (mut file, tail) = journal_tail(root)?;
    append(
        &mut file,
        &tail,
        [Record::Finished {
            id,
            duration_ms: finish.duration_ms,
            bytes: finish.bytes,
            extra,
        }],
    )
}

pub(crate) fn retire_part(part: &Path, directory: &Path) -> io::Result<()> {
    // The non-Windows publisher leaves the original hard link in place. Retire it only
    // after the destination is durable and Finished has been journaled.
    crate::remove(part)?;
    verified_rewrite::remove(directory)?;
    sync_dir(directory)
}

pub(crate) fn finish_details(
    path: PathBuf,
    movie: &Movie,
    published: Published,
    fallback: Option<String>,
) -> io::Result<Finish> {
    let bytes = fs::metadata(&path)?.len();
    let duration_100ns = presentation_end(movie);
    Ok(Finish {
        path,
        published,
        duration_ms: duration_100ns.div_ceil(10_000),
        duration_100ns,
        bytes,
        journal_pending: false,
        fallback,
    })
}

pub(crate) struct RewriteOptions<'a> {
    pub space: &'a dyn FreeSpace,
    pub deadline: Option<Instant>,
    pub checkpoint: &'a dyn Fn(Step) -> io::Result<()>,
}

pub(crate) enum PreparedPart {
    Progressive(RewriteTemp),
    Fragmented(String),
}

pub(crate) struct RewriteTemp {
    path: PathBuf,
    receipt: Option<String>,
    file: File,
}

impl Drop for RewriteTemp {
    fn drop(&mut self) {
        let _ = crate::remove(&self.path);
    }
}

pub(crate) fn prepare_part(
    part: &Path,
    directory: &Path,
    scanned: &Fragmented,
    allow_torn_tail: bool,
    options: &RewriteOptions<'_>,
) -> io::Result<PreparedPart> {
    if !(complete_part(scanned) || allow_torn_tail && scanned.truncated_at_eof) {
        let why = scanned.problem.unwrap_or("unindexed bytes at end of file");
        return Ok(PreparedPart::Fragmented(format!(
            "fragment scan stopped after {} of {} bytes: {why}",
            scanned.whole_end, scanned.file_len
        )));
    }
    match rewrite(part, directory, &scanned.movie, options) {
        Ok(temp) => Ok(PreparedPart::Progressive(temp)),
        Err(Rewrote::Skipped(why)) => Ok(PreparedPart::Fragmented(why)),
        Err(Rewrote::Stopped(error)) if is_deadline(&error) => Ok(PreparedPart::Fragmented(
            "the rewrite ran out of time before publication".into(),
        )),
        Err(Rewrote::Stopped(error)) => Err(error),
    }
}

pub(crate) fn complete_part(part: &Fragmented) -> bool {
    part.problem.is_none() && part.lost_bytes() == 0
}

pub(crate) fn publish_part(
    part: &Path,
    directory: &Path,
    movie: &Movie,
    prepared: PreparedPart,
    recording: Option<&StartedRecording>,
) -> io::Result<Finish> {
    let clip = directory.join(CLIP_FILE);
    let fallback = match prepared {
        PreparedPart::Progressive(temp) => {
            let saved = temp
                .receipt
                .as_deref()
                .and_then(|receipt| verified_rewrite::save(directory, receipt).ok().flatten());
            if let (Some(recording), Some(owned)) = (recording, saved) {
                recording.register(verified_rewrite::RECEIPT, owned);
            }
            match crate::publish(&temp.path, &clip, false) {
                Ok(()) => {
                    if let Some(recording) = recording {
                        recording.register_media(CLIP_FILE, OwnedFile::of(&temp.file).ok());
                    }
                    sync_dir(directory)?;
                    #[cfg(not(windows))]
                    crate::remove(&temp.path)?;
                    return finish_details(clip, movie, Published::Progressive, None);
                }
                Err(error) => {
                    if let Some(owned) = saved {
                        remove_owned(&directory.join(verified_rewrite::RECEIPT), owned)?;
                    }
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        return Err(error);
                    }
                    format!("could not publish the rewrite: {error}")
                }
            }
        }
        PreparedPart::Fragmented(why) => why,
    };
    let owned_part = recording.and_then(|recording| {
        let identity = recording.identity(crate::PART_FILE)?;
        let file = File::open(part).ok()?;
        (OwnedFile::of(&file).ok() == Some(identity)).then_some(file)
    });
    crate::publish(part, &clip, false)?;
    if let Some(recording) = recording
        && recording.identity(crate::PART_FILE).is_some()
    {
        recording.register_media(
            CLIP_FILE,
            owned_part.and_then(|file| OwnedFile::of(&file).ok()),
        );
    }
    sync_dir(directory)?;
    finish_details(clip, movie, Published::Fragmented, Some(fallback))
}

/// The movie's presentation length in 100 ns units.
fn presentation_end(movie: &Movie) -> u64 {
    let end = movie
        .tracks
        .iter()
        .map(|t| t.presentation_end_100ns())
        .max()
        .unwrap_or(0);
    end.max(0) as u64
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
    options: &RewriteOptions<'_>,
) -> Result<RewriteTemp, Rewrote> {
    let check = || check_deadline(options.deadline).map_err(Rewrote::Stopped);
    check()?;
    let plan = progressive(movie).map_err(|e| Rewrote::Skipped(format!("no rewrite: {e}")))?;
    let estimate = streaming_estimate(plan.len());
    if options
        .deadline
        .is_some_and(|end| end.saturating_duration_since(deadline_now()) < estimate)
    {
        return Err(Rewrote::Skipped(
            "insufficient time to rewrite and verify the part".into(),
        ));
    }
    let needed = plan.len().saturating_add(SCRATCH_MARGIN);
    check()?;
    match options.space.free_bytes(directory) {
        Ok(free) if free >= needed => {}
        Ok(free) => {
            return Err(Rewrote::Skipped(format!(
                "{free} bytes free, {needed} needed for the rewrite"
            )));
        }
        Err(e) => return Err(Rewrote::Skipped(format!("free space unknown: {e}"))),
    }
    check()?;
    let (temp, out) = crate::create_sibling_temp(directory, false, &crate::NEXT_TEMP)
        .map_err(skip("create the temp"))?;
    let mut temp = RewriteTemp {
        path: temp,
        receipt: None,
        file: out,
    };
    let mut src = CheckedReader::new(
        File::open(part).map_err(skip("open the part"))?,
        options.deadline,
    );
    copy_plan(&mut src, &mut temp.file, &plan).map_err(skip("write the temp"))?;
    check()?;
    temp.file.sync_all().map_err(skip("sync the temp"))?;
    (options.checkpoint)(Step::Written).map_err(Rewrote::Stopped)?;
    temp.receipt = verify(&mut src, &temp.path, movie, &plan, options.deadline)?;
    (options.checkpoint)(Step::Verified).map_err(Rewrote::Stopped)?;
    check()?;
    Ok(temp)
}

fn skip(what: &'static str) -> impl Fn(io::Error) -> Rewrote {
    move |e| {
        if is_deadline(&e) {
            Rewrote::Stopped(e)
        } else {
            Rewrote::Skipped(format!("could not {what}: {e}"))
        }
    }
}

fn copy_plan(src: &mut CheckedReader<File>, out: &mut File, plan: &Rewrite) -> io::Result<()> {
    for chunk in plan.header.chunks(CHUNK) {
        check_deadline(src.deadline)?;
        out.write_all(chunk)?;
    }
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

/// Lets the range readers and payload comparisons stop between bounded I/O operations.
pub(crate) struct CheckedReader<R> {
    inner: R,
    deadline: Option<Instant>,
}

impl<R> CheckedReader<R> {
    pub(crate) fn new(inner: R, deadline: Option<Instant>) -> Self {
        Self { inner, deadline }
    }

    pub(crate) fn inner(&self) -> &R {
        &self.inner
    }

    pub(crate) fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }
}

impl<R: Read> Read for CheckedReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        check_deadline(self.deadline)?;
        let len = bytes.len().min(CHUNK);
        self.inner.read(&mut bytes[..len])
    }
}

impl<R: Seek> Seek for CheckedReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        check_deadline(self.deadline)?;
        self.inner.seek(pos)
    }
}

/// Reads the temp back and checks its length and the source-to-destination mapping.
fn verify(
    part: &mut CheckedReader<File>,
    temp: &Path,
    movie: &Movie,
    plan: &Rewrite,
    deadline: Option<Instant>,
) -> Result<Option<String>, Rewrote> {
    let mut verify = || -> io::Result<Option<String>> {
        let file = File::open(temp)?;
        if file.metadata()?.len() != plan.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "wrong length"));
        }
        let mut file = CheckedReader::new(file, deadline);
        let read = read_index(&mut file)?;
        compare_samples(movie, &read, (part, &mut file), Some(plan), deadline)?;
        Ok(verified_rewrite::receipt(part.inner(), file.inner()).ok())
    };
    verify().map_err(skip("verify the rewrite"))
}

/// Checks that the destination covers every source sample and that its payload bytes match.
/// With a rewrite plan the destination must also have exactly the planned sample offsets.
pub(crate) fn compare_samples(
    movie: &Movie,
    dest_movie: &Movie,
    (part, clip): (&mut CheckedReader<File>, &mut CheckedReader<File>),
    plan: Option<&Rewrite>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let bad = |why| io::Error::new(io::ErrorKind::InvalidData, why);
    if dest_movie.tracks.len() != movie.tracks.len() {
        return Err(bad("track count"));
    }
    let mut source = vec![0u8; CHUNK];
    let mut rewritten = vec![0u8; CHUNK];
    for (a, b) in movie.tracks.iter().zip(&dest_movie.tracks) {
        if (a.id, a.kind, a.timescale, a.width, a.height, &a.entry)
            != (b.id, b.kind, b.timescale, b.width, b.height, &b.entry)
            || a.samples.len() > b.samples.len()
            || (plan.is_some() && a.samples.len() != b.samples.len())
        {
            return Err(bad("track description or sample count"));
        }
        // The plan's copy ranges and each track's source offsets are in file order.
        let mut copies = plan.into_iter().flat_map(|plan| &plan.copies).peekable();
        let mut dest = plan.map_or(0, |plan| plan.header.len() as u64);
        for (x, y) in a.samples.iter().zip(&b.samples) {
            check_deadline(deadline)?;
            if (x.size, x.time, x.duration, x.cto, x.key)
                != (y.size, y.time, y.duration, y.cto, y.key)
            {
                return Err(bad("sample table"));
            }
            if plan.is_some() {
                let end = x.offset + u64::from(x.size);
                while let Some(range) = copies.next_if(|range| end > range.offset + range.len) {
                    dest += range.len;
                }
                let range = copies.peek().ok_or_else(|| bad("sample offset"))?;
                if x.offset < range.offset || y.offset != dest + (x.offset - range.offset) {
                    return Err(bad("sample offset"));
                }
            }
            part.seek(SeekFrom::Start(x.offset))?;
            clip.seek(SeekFrom::Start(y.offset))?;
            let mut left = x.size as usize;
            while left > 0 {
                let n = left.min(CHUNK);
                part.read_exact(&mut source[..n])?;
                clip.read_exact(&mut rewritten[..n])?;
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
