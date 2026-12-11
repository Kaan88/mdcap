//! The records of a movie (tracks and their samples, each sample a byte range of the file and a
//! time) and the ordinary MP4 made from them: `ftyp`, a `moov` with full sample tables, and an
//! `mdat` whose payload is copied from the old file by the caller.
//!
//! [`progressive`] gives a [`Rewrite`]: the new header bytes and the list of byte ranges of the
//! old file to copy after them, in order. The caller streams the copy (a recording can be many
//! gigabytes); [`Rewrite::assemble`] does the same in memory for small files and tests.
//!
//! The same `moov` writer serves the header of the fragmented file, with empty tables and an
//! `mvex` box; that is [`init_segment`].
//!
//! Deliberately not here: reading files, interleaving tracks differently from the old file (the
//! data keeps its order, so a copy is a few large ranges), and edit lists beyond the one that
//! delays a track's start.

use crate::Error;
use crate::bits::Out;

/// Use the recorder’s 100 ns clock for movie durations and empty edits. Millisecond
/// rounding moves a delayed 48 kHz AAC track by up to 24 audio samples.
pub const MOVIE_TIMESCALE: u32 = 10_000_000;

/// Whether a track is the video or the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
}

/// One sample: where its bytes are in the file it was read from (or written to), and its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Byte offset of the sample data in the file.
    pub offset: u64,
    pub size: u32,
    /// Decode time in the track's timescale, from the start of the movie.
    pub time: u64,
    /// Duration in the track's timescale; the next sample's time when there is one.
    pub duration: u32,
    /// Presentation time minus decode time.
    pub cto: i32,
    /// A sync sample: a key frame (every audio sample is one).
    pub key: bool,
}

/// One track: what it is, how it is coded (its whole sample entry box) and its samples in
/// decode order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub id: u32,
    pub kind: Kind,
    pub timescale: u32,
    /// Picture size in pixels; zero for audio.
    pub width: u32,
    pub height: u32,
    /// The sample entry (`avc1`, `avc3`, `hvc1`, `av01`, `mp4a`), the whole box.
    pub entry: Vec<u8>,
    pub samples: Vec<Sample>,
}

impl Track {
    /// Where the track ends, in its timescale: the last sample's time plus its duration, or 0.
    pub fn end(&self) -> u64 {
        self.samples
            .last()
            .map_or(0, |s| s.time + s.duration as u64)
    }
    /// Where the track ends, in 100 ns units.
    pub fn end_100ns(&self) -> i64 {
        to_100ns(self.end(), self.timescale)
    }

    /// Where presentation ends on the movie timeline, in 100 ns units.
    pub fn presentation_end_100ns(&self) -> i64 {
        let span = span(self);
        to_100ns(span.start + span.media, self.timescale)
    }
}

/// A movie: its tracks, the video first by convention.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Movie {
    pub tracks: Vec<Track>,
}

impl Movie {
    /// The first video track, if there is one.
    pub fn video(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == Kind::Video)
    }
}

/// A range of the old file to copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Copy {
    pub offset: u64,
    pub len: u64,
}

/// A new file described without its sample data: write `header`, then copy each range of the
/// old file in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewrite {
    pub header: Vec<u8>,
    pub copies: Vec<Copy>,
}

impl Rewrite {
    /// The length of the new file in bytes.
    pub fn len(&self) -> u64 {
        self.header.len() as u64 + self.copies.iter().map(|c| c.len).sum::<u64>()
    }
    /// Whether the new file would be empty (it never is when made by this crate).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Builds the new file in memory from the whole old file. A range past the end of `old`
    /// gives `None`.
    pub fn assemble(&self, old: &[u8]) -> Option<Vec<u8>> {
        let mut out = self.header.clone();
        for c in &self.copies {
            let s = usize::try_from(c.offset).ok()?;
            let e = s.checked_add(usize::try_from(c.len).ok()?)?;
            out.extend_from_slice(old.get(s..e)?);
        }
        Some(out)
    }
}

/// Converts a count of 100 ns units to a timescale, rounding to the nearest tick. Negative
/// input gives 0.
pub fn from_100ns(t: i64, timescale: u32) -> u64 {
    if t <= 0 {
        return 0;
    }
    ((t as u128 * timescale as u128 + 5_000_000) / 10_000_000) as u64
}

/// Converts ticks of a timescale to 100 ns units, rounding to the nearest. A zero timescale
/// gives 0.
pub fn to_100ns(ticks: u64, timescale: u32) -> i64 {
    if timescale == 0 {
        return 0;
    }
    let v = (ticks as u128 * 10_000_000 + timescale as u128 / 2) / timescale as u128;
    v.min(i64::MAX as u128) as i64
}

pub(crate) fn rescale(v: u64, from: u32, to: u32) -> u64 {
    if from == 0 {
        return 0;
    }
    ((v as u128 * to as u128 + from as u128 / 2) / from as u128).min(u64::MAX as u128) as u64
}

/// The brand list of a file holding these tracks: `isom` as the major brand, then the brands
/// the kind of file needs (`iso6` for fragments, `iso2` otherwise), `mp41`, and `av01` when the
/// video is AV1.
pub(crate) fn ftyp(movie: &Movie, fragmented: bool) -> Vec<u8> {
    let mut o = Out::new();
    let b = o.open(b"ftyp");
    o.bytes(b"isom");
    o.u32(0x200);
    o.bytes(b"isom");
    o.bytes(if fragmented { b"iso6" } else { b"iso2" });
    o.bytes(b"mp41");
    if movie
        .tracks
        .iter()
        .any(|t| t.entry.get(4..8) == Some(b"av01"))
    {
        o.bytes(b"av01");
    }
    o.close(b);
    o.buf
}

const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn version_for(values: &[u64]) -> u8 {
    if values.iter().any(|&v| v > u32::MAX as u64) {
        1
    } else {
        0
    }
}

fn put_time(o: &mut Out, v: u8, x: u64) {
    if v == 1 { o.u64(x) } else { o.u32(x as u32) }
}

/// Where a track's media sits in the movie: its first decode time (an empty edit before it when
/// above zero) and its media duration.
struct Span {
    start: u64,
    media: u64,
}

fn span(t: &Track) -> Span {
    match (t.samples.first(), t.samples.last()) {
        (Some(f), Some(_)) => Span {
            start: f.time,
            // The last picture presented can precede the last sample in decode order.
            media: t
                .samples
                .iter()
                .map(|s| {
                    s.time
                        .saturating_add(u64::from(s.duration))
                        .saturating_add_signed(i64::from(s.cto))
                })
                .max()
                .unwrap_or(0)
                .saturating_sub(f.time),
        },
        _ => Span { start: 0, media: 0 },
    }
}

/// The tables of one track for the ordinary file: each chunk's first sample (counted from 1)
/// and its offset in the new file.
struct Chunks {
    list: Vec<(u32, u64)>,
}

fn write_moov(
    movie: &Movie,
    chunks: Option<&[Chunks]>,
    wide_offsets: bool,
    limit: Option<u64>,
) -> Vec<u8> {
    let mut o = Out::new();
    let moov = o.open(b"moov");
    let spans: Vec<Span> = movie.tracks.iter().map(span).collect();
    let movie_len = |i: usize| -> u64 {
        let t = &movie.tracks[i];
        rescale(
            spans[i].start + spans[i].media,
            t.timescale,
            MOVIE_TIMESCALE,
        )
        .min(limit.unwrap_or(u64::MAX))
    };
    let duration = (0..movie.tracks.len()).map(movie_len).max().unwrap_or(0);
    let v = version_for(&[duration]);
    let b = o.open_full(b"mvhd", v, 0);
    put_time(&mut o, v, 0);
    put_time(&mut o, v, 0);
    o.u32(MOVIE_TIMESCALE);
    put_time(&mut o, v, duration);
    o.u32(0x0001_0000);
    o.u16(0x0100);
    o.zeros(10);
    MATRIX.iter().for_each(|&m| o.u32(m));
    o.zeros(24);
    o.u32(
        movie
            .tracks
            .iter()
            .map(|t| t.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
    );
    o.close(b);
    for (i, t) in movie.tracks.iter().enumerate() {
        write_trak(
            &mut o,
            t,
            &spans[i],
            movie_len(i),
            chunks.map(|c| &c[i]),
            wide_offsets,
        );
    }
    if chunks.is_none() {
        let mvex = o.open(b"mvex");
        for t in &movie.tracks {
            let b = o.open_full(b"trex", 0, 0);
            o.u32(t.id);
            o.u32(1);
            o.u32(0);
            o.u32(0);
            o.u32(0);
            o.close(b);
        }
        o.close(mvex);
    }
    o.close(moov);
    o.buf
}

fn write_trak(
    o: &mut Out,
    t: &Track,
    sp: &Span,
    movie_len: u64,
    chunks: Option<&Chunks>,
    wide: bool,
) {
    let trak = o.open(b"trak");
    let v = version_for(&[movie_len]);
    let b = o.open_full(b"tkhd", v, 3);
    put_time(o, v, 0);
    put_time(o, v, 0);
    o.u32(t.id);
    o.u32(0);
    put_time(o, v, movie_len);
    o.zeros(8);
    o.u16(0);
    o.u16(0);
    o.u16(if t.kind == Kind::Audio { 0x0100 } else { 0 });
    o.u16(0);
    MATRIX.iter().for_each(|&m| o.u32(m));
    o.u32(t.width.min(65535) << 16);
    o.u32(t.height.min(65535) << 16);
    o.close(b);
    let empty = rescale(sp.start, t.timescale, MOVIE_TIMESCALE).min(movie_len);
    let full_media = rescale(sp.media, t.timescale, MOVIE_TIMESCALE);
    let shown_media = movie_len.saturating_sub(empty).min(full_media);
    if chunks.is_some() && shown_media > 0 && (empty > 0 || shown_media < full_media) {
        let edts = o.open(b"edts");
        let media = shown_media;
        let v = version_for(&[empty, media]);
        let b = o.open_full(b"elst", v, 0);
        o.u32(if empty > 0 { 2 } else { 1 });
        if empty > 0 {
            put_time(o, v, empty);
            put_time(o, v, u64::MAX); // media_time -1, in either width
            o.u32(0x0001_0000);
        }
        put_time(o, v, media);
        put_time(o, v, 0);
        o.u32(0x0001_0000);
        o.close(b);
        o.close(edts);
    }
    let mdia = o.open(b"mdia");
    let v = version_for(&[sp.media]);
    let b = o.open_full(b"mdhd", v, 0);
    put_time(o, v, 0);
    put_time(o, v, 0);
    o.u32(t.timescale);
    put_time(o, v, if chunks.is_some() { sp.media } else { 0 });
    o.u16(0x55c4);
    o.u16(0);
    o.close(b);
    let b = o.open_full(b"hdlr", 0, 0);
    o.u32(0);
    o.bytes(if t.kind == Kind::Video {
        b"vide"
    } else {
        b"soun"
    });
    o.zeros(12);
    o.bytes(if t.kind == Kind::Video {
        b"mdcap video\0"
    } else {
        b"mdcap sound\0"
    });
    o.close(b);
    let minf = o.open(b"minf");
    if t.kind == Kind::Video {
        let b = o.open_full(b"vmhd", 0, 1);
        o.zeros(8);
        o.close(b);
    } else {
        let b = o.open_full(b"smhd", 0, 0);
        o.zeros(4);
        o.close(b);
    }
    let dinf = o.open(b"dinf");
    let dref = o.open_full(b"dref", 0, 0);
    o.u32(1);
    let url = o.open_full(b"url ", 0, 1);
    o.close(url);
    o.close(dref);
    o.close(dinf);
    write_stbl(o, t, chunks, wide);
    o.close(minf);
    o.close(mdia);
    o.close(trak);
}

fn write_stbl(o: &mut Out, t: &Track, chunks: Option<&Chunks>, wide: bool) {
    let stbl = o.open(b"stbl");
    let b = o.open_full(b"stsd", 0, 0);
    o.u32(1);
    o.bytes(&t.entry);
    o.close(b);
    let s: &[Sample] = if chunks.is_some() { &t.samples } else { &[] };
    // Durations: the gap to the next sample, which closes any hole in the decode times.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for (i, x) in s.iter().enumerate() {
        let d = s.get(i + 1).map_or(x.duration, |n| {
            (n.time - x.time).min(u32::MAX as u64) as u32
        });
        match runs.last_mut() {
            Some((c, dd)) if *dd == d => *c += 1,
            _ => runs.push((1, d)),
        }
    }
    let b = o.open_full(b"stts", 0, 0);
    o.u32(runs.len() as u32);
    runs.iter().for_each(|&(c, d)| {
        o.u32(c);
        o.u32(d);
    });
    o.close(b);
    if s.iter().any(|x| x.cto != 0) {
        let mut runs: Vec<(u32, i32)> = Vec::new();
        for x in s {
            match runs.last_mut() {
                Some((c, v)) if *v == x.cto => *c += 1,
                _ => runs.push((1, x.cto)),
            }
        }
        let b = o.open_full(b"ctts", if s.iter().any(|x| x.cto < 0) { 1 } else { 0 }, 0);
        o.u32(runs.len() as u32);
        runs.iter().for_each(|&(c, v)| {
            o.u32(c);
            o.u32(v as u32);
        });
        o.close(b);
    }
    if t.kind == Kind::Video && s.iter().any(|x| !x.key) {
        let b = o.open_full(b"stss", 0, 0);
        let keys: Vec<u32> = (0..s.len())
            .filter(|&i| s[i].key)
            .map(|i| i as u32 + 1)
            .collect();
        o.u32(keys.len() as u32);
        keys.iter().for_each(|&k| o.u32(k));
        o.close(b);
    }
    let b = o.open_full(b"stsz", 0, 0);
    o.u32(0);
    o.u32(s.len() as u32);
    s.iter().for_each(|x| o.u32(x.size));
    o.close(b);
    let list: &[(u32, u64)] = chunks.map_or(&[], |c| &c.list);
    let b = o.open_full(b"stsc", 0, 0);
    let mut entries: Vec<(u32, u32)> = Vec::new();
    for (i, &(first, _)) in list.iter().enumerate() {
        let next = list.get(i + 1).map_or(s.len() as u32 + 1, |n| n.0);
        let per = next - first;
        if entries.last().map(|e| e.1) != Some(per) {
            entries.push((i as u32 + 1, per));
        }
    }
    o.u32(entries.len() as u32);
    entries.iter().for_each(|&(c, n)| {
        o.u32(c);
        o.u32(n);
        o.u32(1);
    });
    o.close(b);
    let b = o.open_full(if wide { b"co64" } else { b"stco" }, 0, 0);
    o.u32(list.len() as u32);
    for &(_, off) in list {
        if wide { o.u64(off) } else { o.u32(off as u32) }
    }
    o.close(b);
    o.close(stbl);
}

/// The header of a fragmented file: `ftyp` and a `moov` with the tracks' sample entries, empty
/// sample tables and an `mvex` box with one `trex` per track. Samples in the movie are ignored.
pub fn init_segment(movie: &Movie) -> Vec<u8> {
    let mut out = ftyp(movie, true);
    out.extend_from_slice(&write_moov(movie, None, false, None));
    out
}

/// Describes the ordinary MP4 of a movie whose samples lie in an old file: the header
/// (`ftyp`, `moov` with `stts`, `ctts` when needed, `stss` when not every video sample is a key
/// frame, `stsz`, `stsc` and `stco`, or `co64` past 4 GiB, then the `mdat` header) and the
/// ranges of the old file that make the `mdat` payload.
///
/// The samples keep their order in the old file: runs of one track that are next to each other
/// there become one chunk, and ranges next to each other become one copy. A track whose first
/// sample starts after zero gets an edit list with an empty edit for the delay, so sound stays
/// in step with the picture. Composition offsets retain their position on the same timeline.
///
/// Samples that overlap, or a track whose times do not increase, give [`Error::Malformed`]; a
/// movie with no video samples gives [`Error::NoVideo`].
pub fn progressive(movie: &Movie) -> Result<Rewrite, Error> {
    progressive_limit(movie, None)
}

/// Write a progressive movie with presentation edits limiting its duration in 100 ns ticks.
pub fn progressive_limit(movie: &Movie, limit: Option<u64>) -> Result<Rewrite, Error> {
    if movie.video().is_none_or(|v| v.samples.is_empty()) {
        return Err(Error::NoVideo);
    }
    for t in &movie.tracks {
        if t.entry.get(4..8) == Some(b"av01") && t.samples.iter().any(|s| s.cto != 0) {
            return Err(Error::Malformed(
                "AV1 samples cannot have composition offsets",
            ));
        }
        if t.samples.windows(2).any(|w| w[1].time <= w[0].time) || t.timescale == 0 {
            return Err(Error::Malformed("sample times do not increase"));
        }
        if t.samples
            .windows(2)
            .any(|w| w[1].offset < w[0].offset + w[0].size as u64)
        {
            return Err(Error::Malformed("a track's samples are out of file order"));
        }
    }
    let mut order: Vec<(u64, usize, usize)> = Vec::new();
    for (ti, t) in movie.tracks.iter().enumerate() {
        order.extend(
            t.samples
                .iter()
                .enumerate()
                .map(|(si, s)| (s.offset, ti, si)),
        );
    }
    order.sort_unstable();
    let mut chunks: Vec<Chunks> = movie
        .tracks
        .iter()
        .map(|_| Chunks { list: Vec::new() })
        .collect();
    let mut copies: Vec<Copy> = Vec::new();
    let mut dest = 0u64;
    let mut prev: Option<(usize, u64)> = None;
    for &(off, ti, si) in &order {
        let size = movie.tracks[ti].samples[si].size as u64;
        if prev.is_some_and(|(_, end)| off < end) {
            return Err(Error::Malformed("samples overlap"));
        }
        let same_run = prev == Some((ti, off));
        if !same_run {
            chunks[ti].list.push((si as u32 + 1, dest));
        }
        match copies.last_mut() {
            Some(c) if c.offset + c.len == off => c.len += size,
            _ => copies.push(Copy {
                offset: off,
                len: size,
            }),
        }
        dest += size;
        prev = Some((ti, off + size));
    }
    let head = ftyp(movie, false);
    let mdat_head: u64 = if dest + 8 > u32::MAX as u64 { 16 } else { 8 };
    let mut moov = write_moov(movie, Some(&chunks), false, limit);
    let base = head.len() as u64 + moov.len() as u64 + mdat_head;
    let wide = base + dest > u32::MAX as u64;
    if wide {
        moov = write_moov(movie, Some(&chunks), true, limit);
    }
    let base = head.len() as u64 + moov.len() as u64 + mdat_head;
    for c in &mut chunks {
        c.list.iter_mut().for_each(|x| x.1 += base);
    }
    let moov = write_moov(movie, Some(&chunks), wide, limit);
    let mut header = head;
    header.extend_from_slice(&moov);
    if mdat_head == 16 {
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(b"mdat");
        header.extend_from_slice(&(dest + 16).to_be_bytes());
    } else {
        header.extend_from_slice(&((dest + 8) as u32).to_be_bytes());
        header.extend_from_slice(b"mdat");
    }
    Ok(Rewrite { header, copies })
}

#[cfg(test)]
#[path = "movie_tests.rs"]
mod tests;
