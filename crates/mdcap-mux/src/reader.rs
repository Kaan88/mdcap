//! Reading the index of a finished, ordinary MP4 back into a [`Movie`], for trim and export.
//!
//! [`Reader`] walks the file's top-level boxes the way [`crate::scan::Scan`] does: it asks for
//! each box header, reads the whole `moov`, and only notes where each `mdat` lies. The media
//! data is never read. The caller owns the file and answers each [`Need`]; [`read_index`] does
//! that for anything that can seek, and [`read_sample`] reads one sample's bytes.
//!
//! The `moov`'s sample tables (`stsz`, `stsc`, `stco` or `co64`, `stts`, `ctts`, `stss`) expand
//! into one [`Sample`] per sample, with its offset in this file. An empty edit in `elst` becomes
//! the first sample's decode time, which is how [`crate::movie::progressive`] writes a delayed
//! track. Every sample must lie inside one `mdat` of the file.
//!
//! The first video sample need not be a key frame: callers that decode (R22) must look for the
//! first sync sample rather than assume `samples[0]` is one. The `mdat` check is linear in the
//! number of `mdat` boxes per sample; finished files have one, so that is left for later.
//!
//! Deliberately not here: fragmented files (that is [`crate::reader_frag`]), more than one sample description
//! per track, edit lists other than an empty edit followed by one edit of the whole media at
//! normal rate, and tracks that are neither picture nor sound (they are skipped).

use std::io::{self, Read, Seek, SeekFrom};

use crate::Error;
use crate::boxes::{be32, be64, child, children, header};
use crate::movie::{Kind, Movie, Sample, Track, rescale};
use crate::scan::Need;

/// The largest `moov` the reader accepts. A finished file's index grows with its length (about
/// 1.6 MiB per hour at 143 fps with sound), so this is far above the fragment cap of
/// [`crate::scan::MAX_HEADER_BOX`]: about 90 hours at 143 fps still fits.
pub const MAX_MOOV: u64 = 512 << 20;

/// The most samples one track may hold (about 130 hours at 143 fps), checked before any table
/// is expanded.
pub const MAX_SAMPLES: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Header,
    Moov { start: u64, end: u64 },
}

/// A walk over an ordinary MP4; see the module doc.
pub struct Reader {
    file_len: u64,
    pos: u64,
    step: Step,
    done: bool,
    moov: Option<Vec<u8>>,
    mdats: Vec<(u64, u64)>,
    error: Option<Error>,
}

impl Reader {
    /// A walk over a file of `file_len` bytes.
    pub fn new(file_len: u64) -> Reader {
        Reader {
            file_len,
            pos: 0,
            step: Step::Header,
            done: file_len == 0,
            moov: None,
            mdats: Vec::new(),
            error: None,
        }
    }

    /// What the walk wants next.
    pub fn need(&self) -> Need {
        if self.done {
            return Need::Done;
        }
        match self.step {
            Step::Header => Need::Read {
                offset: self.pos,
                len: (self.file_len - self.pos).min(16),
            },
            Step::Moov { start, end } => Need::Read {
                offset: start,
                len: end - start,
            },
        }
    }

    fn fail(&mut self, why: &'static str) {
        self.done = true;
        self.error = Some(Error::Malformed(why));
    }

    /// Gives the walk the bytes it asked for in [`Reader::need`]. Fewer bytes than asked mean
    /// the file is cut short, which is an error for a finished file.
    pub fn supply(&mut self, bytes: &[u8]) {
        if self.done {
            return;
        }
        match self.step {
            Step::Header => {
                let Some((kind, hdr, size)) = header(bytes) else {
                    return self.fail("a top-level box header is cut short or invalid");
                };
                let start = self.pos;
                let end = match size {
                    Some(s) => match start.checked_add(s) {
                        Some(e) if e <= self.file_len => e,
                        _ => return self.fail("a top-level box runs past the end of the file"),
                    },
                    None => self.file_len,
                };
                let body = start + hdr as u64;
                match &kind {
                    b"moof" => return self.fail("a fragmented file; recover it with scan"),
                    b"moov" => {
                        if self.moov.is_some() {
                            return self.fail("more than one moov");
                        }
                        if end - body > MAX_MOOV {
                            return self.fail("the moov is too large");
                        }
                        self.step = Step::Moov { start: body, end };
                        self.pos = end;
                        return;
                    }
                    b"mdat" => self.mdats.push((body, end)),
                    _ => {}
                }
                self.pos = end;
                self.done = end == self.file_len;
            }
            Step::Moov { start, end } => {
                if bytes.len() as u64 != end - start {
                    return self.fail("the moov is cut short");
                }
                self.moov = Some(bytes.to_vec());
                self.step = Step::Header;
                self.done = self.pos == self.file_len;
            }
        }
    }

    /// The movie, its samples pointing into this file. Call when [`Reader::need`] says
    /// [`Need::Done`].
    pub fn result(&self) -> Result<Movie, Error> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        if !self.done {
            return Err(Error::Malformed("the walk is not finished"));
        }
        let moov = self
            .moov
            .as_deref()
            .ok_or(Error::Malformed("no moov in the file"))?;
        let movie = parse_moov(moov, &self.mdats)?;
        validate(&movie)?;
        Ok(movie)
    }
}

/// A walk over a file's boxes that asks for byte ranges: [`Reader`] or [`crate::scan::Scan`].
pub(crate) trait Walk {
    fn need(&self) -> Need;
    fn supply(&mut self, bytes: &[u8]);
}

impl Walk for Reader {
    fn need(&self) -> Need {
        Reader::need(self)
    }
    fn supply(&mut self, bytes: &[u8]) {
        Reader::supply(self, bytes)
    }
}

/// Answers every [`Need`] of `walk` from `file`. Each read is one box header or one header
/// box, so it is bounded by the walk's own caps.
pub(crate) fn drive<R: Read + Seek, W: Walk>(file: &mut R, walk: &mut W) -> io::Result<()> {
    let mut buf = Vec::new();
    while let Need::Read { offset, len } = walk.need() {
        file.seek(SeekFrom::Start(offset))?;
        buf.clear();
        file.by_ref().take(len).read_to_end(&mut buf)?;
        walk.supply(&buf);
    }
    Ok(())
}

/// The checks every movie read from a file must pass before trim and export use it: usable
/// and distinct track IDs, at most [`MAX_SAMPLES`] per track, and a video track with samples.
pub(crate) fn validate(movie: &Movie) -> Result<(), Error> {
    for (i, t) in movie.tracks.iter().enumerate() {
        if t.id == 0 || t.id == u32::MAX {
            return Err(Error::Malformed("a track ID of 0 or u32::MAX"));
        }
        if movie.tracks[..i].iter().any(|o| o.id == t.id) {
            return Err(Error::Malformed("two tracks share an ID"));
        }
        if t.samples.len() > MAX_SAMPLES {
            return Err(Error::Malformed("a track has too many samples"));
        }
    }
    if movie.video().is_none_or(|v| v.samples.is_empty()) {
        return Err(Error::NoVideo);
    }
    Ok(())
}

/// Reads the index of a finished file through `file`, reading only box headers and the `moov`.
/// A malformed file gives an [`io::ErrorKind::InvalidData`] error carrying the [`Error`].
pub fn read_index<R: Read + Seek>(file: &mut R) -> io::Result<Movie> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut r = Reader::new(len);
    drive(file, &mut r)?;
    r.result()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Reads one sample's bytes from the file its index was read from.
pub fn read_sample<R: Read + Seek>(file: &mut R, sample: &Sample) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(sample.offset))?;
    let mut buf = vec![0; sample.size as usize];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

const M: Error = Error::Malformed("a sample table is malformed");

fn version_time(d: &[u8], at: usize, v1: bool) -> Option<u64> {
    if v1 {
        be64(d, at)
    } else {
        be32(d, at).map(u64::from)
    }
}

/// The entry count of a full box table and its entries' start, checked to fit in the box.
fn table(d: &[u8], skip: usize, entry: usize) -> Result<(usize, usize), Error> {
    let n = be32(d, 4 + skip).ok_or(M)? as usize;
    let first = 8 + skip;
    if n.checked_mul(entry)
        .and_then(|b| b.checked_add(first))
        .is_none_or(|e| e > d.len())
    {
        return Err(M);
    }
    Ok((n, first))
}

fn parse_moov(body: &[u8], mdats: &[(u64, u64)]) -> Result<Movie, Error> {
    if child(body, b"mvex").is_some() {
        return Err(Error::Malformed("a fragmented file; recover it with scan"));
    }
    let mvhd = child(body, b"mvhd").ok_or(Error::Malformed("no mvhd"))?;
    let movie_ts = be32(mvhd, if mvhd.first() == Some(&1) { 20 } else { 12 })
        .ok_or(Error::Malformed("mvhd is cut short"))?;
    let mut movie = Movie::default();
    for b in children(body) {
        if &b.kind == b"trak"
            && let Some(t) = parse_trak(&body[b.body..b.end], movie_ts, mdats)?
        {
            movie.tracks.push(t);
        }
    }
    Ok(movie)
}

fn parse_trak(trak: &[u8], movie_ts: u32, mdats: &[(u64, u64)]) -> Result<Option<Track>, Error> {
    let bad = Error::Malformed("a track header is missing or cut short");
    let mdia = child(trak, b"mdia").ok_or(bad.clone())?;
    // Foreign tracks are skipped before anything else of theirs is checked.
    let kind = match child(mdia, b"hdlr").and_then(|h| h.get(8..12)) {
        Some(b"vide") => Kind::Video,
        Some(b"soun") => Kind::Audio,
        Some(_) => return Ok(None),
        None => return Err(bad),
    };
    let tkhd = child(trak, b"tkhd").ok_or(bad.clone())?;
    let id = be32(tkhd, if tkhd.first() == Some(&1) { 20 } else { 12 }).ok_or(bad.clone())?;
    let n = tkhd.len();
    let width = be32(tkhd, n.checked_sub(8).ok_or(bad.clone())?).ok_or(bad.clone())? >> 16;
    let height = be32(tkhd, n - 4).ok_or(bad.clone())? >> 16;
    if id == 0 || id == u32::MAX {
        return Err(Error::Malformed("a track ID of 0 or u32::MAX"));
    }
    let mdhd = child(mdia, b"mdhd").ok_or(bad.clone())?;
    let timescale =
        be32(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 }).ok_or(bad.clone())?;
    if timescale == 0 {
        return Err(Error::Malformed("a track's timescale is zero"));
    }
    let stbl = child(mdia, b"minf")
        .and_then(|m| child(m, b"stbl"))
        .ok_or(bad.clone())?;
    let stsd = child(stbl, b"stsd").ok_or(bad.clone())?;
    if be32(stsd, 4) != Some(1) {
        return Err(Error::Malformed(
            "a track needs exactly one sample description",
        ));
    }
    let e = children(stsd.get(8..).ok_or(bad.clone())?)
        .into_iter()
        .next()
        .ok_or(bad)?;
    let entry = stsd[8 + e.start..8 + e.end].to_vec();
    let start = match child(trak, b"edts").and_then(|e| child(e, b"elst")) {
        Some(elst) => rescale(empty_edit(elst)?, movie_ts, timescale),
        None => 0,
    };
    let samples = expand(stbl, start, mdats)?;
    Ok(Some(Track {
        id,
        kind,
        timescale,
        width,
        height,
        entry,
        samples,
    }))
}

/// The length of the leading empty edit in movie ticks. Accepted lists: empty edits, then at
/// most one edit that starts the media at 0 at normal rate.
fn empty_edit(elst: &[u8]) -> Result<u64, Error> {
    let bad = Error::Malformed("an edit list other than a start delay");
    let v1 = elst.first() == Some(&1);
    let (n, mut at) = table(elst, 0, if v1 { 20 } else { 12 })?;
    let (mut empty, mut media) = (0u64, false);
    for _ in 0..n {
        let dur = version_time(elst, at, v1).ok_or(M)?;
        let w = if v1 { 8 } else { 4 };
        let mt = version_time(elst, at + w, v1).ok_or(M)?;
        let rate = be32(elst, at + 2 * w).ok_or(M)?;
        let is_empty = if v1 {
            mt == u64::MAX
        } else {
            mt == u32::MAX as u64
        };
        if is_empty && !media {
            empty = empty.checked_add(dur).ok_or(bad.clone())?;
        } else if mt == 0 && rate == 0x0001_0000 && !media {
            media = true;
        } else {
            return Err(bad);
        }
        at += 2 * w + 4;
    }
    Ok(empty)
}

/// Expands one track's sample tables. `start` is the first decode time in track ticks.
fn expand(stbl: &[u8], start: u64, mdats: &[(u64, u64)]) -> Result<Vec<Sample>, Error> {
    let missing = Error::Malformed("a required sample table is missing");
    // Sizes.
    let stsz = child(stbl, b"stsz").ok_or(missing.clone())?;
    let fixed = be32(stsz, 4).ok_or(M)?;
    let count = be32(stsz, 8).ok_or(M)? as usize;
    if count > MAX_SAMPLES {
        return Err(Error::Malformed("a track has too many samples"));
    }
    let sizes: Vec<u32> = if fixed == 0 {
        let (n, first) = table(stsz, 4, 4)?;
        if n > MAX_SAMPLES {
            return Err(Error::Malformed("a track has too many samples"));
        }
        (0..n)
            .map(|i| be32(stsz, first + 4 * i).ok_or(M))
            .collect::<Result<_, _>>()?
    } else {
        // Every sample must fit in the file, which bounds the count.
        let room: u64 = mdats.iter().map(|m| m.1 - m.0).sum();
        if count as u64 > room / fixed as u64 {
            return Err(Error::Malformed("samples run past the media data"));
        }
        vec![fixed; count]
    };
    let n = sizes.len();
    // Decode times and durations.
    let stts = child(stbl, b"stts").ok_or(missing.clone())?;
    let (entries, first) = table(stts, 0, 8)?;
    let mut times = Vec::with_capacity(n);
    let mut durations = Vec::with_capacity(n);
    let mut t = start;
    for i in 0..entries {
        let c = be32(stts, first + 8 * i).ok_or(M)? as usize;
        let d = be32(stts, first + 8 * i + 4).ok_or(M)?;
        if c > n - times.len() {
            return Err(Error::Malformed("stts counts more samples than stsz"));
        }
        for _ in 0..c {
            times.push(t);
            durations.push(d);
            t = t.checked_add(d as u64).ok_or(M)?;
        }
    }
    if times.len() != n {
        return Err(Error::Malformed("stts counts fewer samples than stsz"));
    }
    // Composition offsets.
    let mut ctos = vec![0i32; n];
    if let Some(ctts) = child(stbl, b"ctts") {
        let (entries, first) = table(ctts, 0, 8)?;
        let mut k = 0usize;
        for i in 0..entries {
            let c = be32(ctts, first + 8 * i).ok_or(M)? as usize;
            // Version 0 is unsigned on paper, but offsets above i32::MAX make no sense; reading
            // both versions as signed matches common practice (and the writer's v0 values).
            let v = be32(ctts, first + 8 * i + 4).ok_or(M)? as i32;
            if c > n - k {
                return Err(Error::Malformed("ctts counts more samples than stsz"));
            }
            ctos[k..k + c].fill(v);
            k += c;
        }
        if k != n {
            return Err(Error::Malformed("ctts counts fewer samples than stsz"));
        }
    }
    // Sync samples; without stss every sample is one.
    let keys = match child(stbl, b"stss") {
        None => vec![true; n],
        Some(stss) => {
            let (entries, first) = table(stss, 0, 4)?;
            let mut keys = vec![false; n];
            let mut last = 0u32;
            for i in 0..entries {
                let k = be32(stss, first + 4 * i).ok_or(M)?;
                if k <= last || k as usize > n {
                    return Err(Error::Malformed(
                        "stss lists a sample out of order or range",
                    ));
                }
                keys[k as usize - 1] = true;
                last = k;
            }
            keys
        }
    };
    // Chunk offsets.
    let (offsets, wide) = match (child(stbl, b"stco"), child(stbl, b"co64")) {
        (Some(b), None) => (b, false),
        (None, Some(b)) => (b, true),
        _ => {
            return Err(Error::Malformed(
                "a track needs exactly one of stco and co64",
            ));
        }
    };
    let w = if wide { 8 } else { 4 };
    let (chunks, cfirst) = table(offsets, 0, w)?;
    let chunk = |c: usize| -> Option<u64> {
        if wide {
            be64(offsets, cfirst + 8 * c)
        } else {
            be32(offsets, cfirst + 4 * c).map(u64::from)
        }
    };
    // Samples per chunk.
    let stsc = child(stbl, b"stsc").ok_or(missing)?;
    let (entries, sfirst) = table(stsc, 0, 12)?;
    let mut runs: Vec<(usize, usize)> = Vec::with_capacity(entries);
    for i in 0..entries {
        let fc = be32(stsc, sfirst + 12 * i).ok_or(M)? as usize;
        let per = be32(stsc, sfirst + 12 * i + 4).ok_or(M)? as usize;
        let desc = be32(stsc, sfirst + 12 * i + 8).ok_or(M)?;
        let prev = runs.last().map_or(0, |r| r.0);
        if fc <= prev || fc > chunks || per == 0 || desc != 1 || (i == 0 && fc != 1) {
            return Err(Error::Malformed("stsc is malformed"));
        }
        runs.push((fc, per));
    }
    let mut samples = Vec::with_capacity(n);
    let mut run = 0;
    for c in 0..chunks {
        while runs.get(run + 1).is_some_and(|r| r.0 <= c + 1) {
            run += 1;
        }
        let per = runs.get(run).map(|r| r.1).ok_or(M)?;
        let mut off = chunk(c).ok_or(M)?;
        for _ in 0..per {
            let i = samples.len();
            if i == n {
                return Err(Error::Malformed("the chunks hold more samples than stsz"));
            }
            let end = off.checked_add(sizes[i] as u64).ok_or(M)?;
            if !mdats.iter().any(|&(s, e)| off >= s && end <= e) {
                return Err(Error::Malformed("a sample lies outside the media data"));
            }
            samples.push(Sample {
                offset: off,
                size: sizes[i],
                time: times[i],
                duration: durations[i],
                cto: ctos[i],
                key: keys[i],
            });
            off = end;
        }
    }
    if samples.len() != n {
        return Err(Error::Malformed("the chunks hold fewer samples than stsz"));
    }
    Ok(samples)
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
