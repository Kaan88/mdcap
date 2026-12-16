//! Reading a fragmented MP4 back, for the normal stop and for recovery after a crash.
//!
//! [`Scan`] walks the file's top-level boxes without reading the media data: it asks for a box
//! header, then for the whole `moov` or `moof` when it meets one, and skips each `mdat` by its
//! size. The caller owns the file and answers each [`Need`] with the bytes asked for. The walk
//! stops at the first box that is cut short or makes no sense; a fragment counts only when its
//! `moof` was read and its whole `mdat` is in the file with every sample inside it. A whole
//! fragment's explicit decode times bound the preceding samples on the same tracks.
//!
//! The result, [`Scanned`], says where the last whole fragment ends (truncate the file there),
//! how long the video plays, and holds the sample records for [`crate::movie::progressive`].
//! [`scan`] does the whole walk over a file held in memory.
//!
//! Deliberately not here: reading or truncating files, `sidx` and `mfra` (they are skipped),
//! more than one sample description per track, and files whose header comes after fragments.

use crate::boxes::{be32, be64, child, children, header};
use crate::movie::{Kind, Movie, Sample, Track};

/// The largest `moov` or `moof` the walk reads; a larger one is taken for damage.
pub const MAX_HEADER_BOX: u64 = 64 << 20;

/// The most samples one fragment may hold. A `trun` without per-sample fields can claim any
/// count in a few bytes; a recorder fragment holds about a second.
pub const MAX_FRAGMENT_SAMPLES: usize = 1 << 20;

/// The most picture and sound tracks a header may declare (the writer emits two).
pub const MAX_TRACKS: usize = 8;

/// What the walk wants next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The bytes of the file from `offset`, `len` of them. Fewer may be given at the end.
    Read { offset: u64, len: u64 },
    /// The walk is over; take the result with [`Scan::result`].
    Done,
}

/// What the walk found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scanned {
    /// The tracks and the samples of every whole fragment, or `None` when the header itself
    /// was missing or cut short.
    pub movie: Option<Movie>,
    /// Where the last whole fragment ends (or the header, when no fragment is whole; 0 when the
    /// header is not whole). Truncating the file here leaves only whole boxes.
    pub whole_end: u64,
    /// How many whole fragments there are.
    pub fragments: usize,
    /// The next fragment began at `whole_end` and its header or media was cut off at EOF.
    /// A declared box size extending past EOF by itself is insufficient evidence of a tear.
    pub truncated_at_eof: bool,
    /// How long the video of the whole fragments plays, in 100 ns units.
    pub duration_100ns: i64,
    /// Why the walk stopped before the end of the file, or `None` when the file ends cleanly
    /// after a whole box.
    pub problem: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
struct Trex {
    id: u32,
    duration: u32,
    size: u32,
    flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Header,
    Body { kind: [u8; 4], start: u64, end: u64 },
}

/// A walk over a fragmented MP4; see the module doc.
pub struct Scan {
    file_len: u64,
    pos: u64,
    step: Step,
    done: bool,
    movie: Option<Movie>,
    trex: Vec<Trex>,
    pending: Option<Fragment>,
    times: Vec<u64>,
    whole_end: u64,
    fragments: usize,
    truncated_at_eof: bool,
    recorder_layout: bool,
    problem: Option<&'static str>,
    /// [`crate::reader::MAX_SAMPLES`]; lowered by tests.
    track_cap: usize,
}

impl Scan {
    /// A walk over a file of `file_len` bytes.
    pub fn new(file_len: u64) -> Scan {
        Scan {
            file_len,
            pos: 0,
            step: Step::Header,
            done: file_len == 0,
            movie: None,
            trex: Vec::new(),
            pending: None,
            times: Vec::new(),
            whole_end: 0,
            fragments: 0,
            truncated_at_eof: false,
            recorder_layout: false,
            track_cap: crate::reader::MAX_SAMPLES,
            problem: if file_len == 0 {
                Some("the file is empty")
            } else {
                None
            },
        }
    }

    pub(crate) fn recording(file_len: u64) -> Self {
        Self {
            recorder_layout: true,
            ..Self::new(file_len)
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
            Step::Body { start, end, .. } => Need::Read {
                offset: start,
                len: end.min(self.file_len) - start,
            },
        }
    }

    fn stop(&mut self, why: &'static str) {
        self.done = true;
        self.problem = Some(why);
    }

    /// Gives the walk the bytes it asked for in [`Scan::need`]. Fewer bytes than asked end the
    /// walk as a file cut short; a call when the walk is done does nothing.
    pub fn supply(&mut self, bytes: &[u8]) {
        if self.done {
            return;
        }
        match self.step {
            Step::Header => self.on_header(bytes),
            Step::Body { kind, start, end } => {
                if (bytes.len() as u64) < end - start {
                    if &kind == b"moof"
                        && start == self.whole_end
                        && end > self.file_len
                        && bytes.len() as u64 == self.file_len - start
                        && let Some((_, header_len, _)) = header(bytes)
                    {
                        self.truncated_at_eof = moof_prefix(
                            &bytes[header_len..],
                            end - start - header_len as u64,
                            self.recorder_layout.then_some(self.fragments as u64 + 1),
                            header_len,
                        );
                    }
                    return self.stop("the file ends inside a box");
                }
                let Some((_, hlen, _)) = header(bytes) else {
                    return self.stop("a box header is damaged");
                };
                let body = &bytes[hlen..];
                if &kind == b"moov" {
                    match parse_moov(body) {
                        Some((m, trex)) => {
                            self.times = vec![0; m.tracks.len()];
                            self.movie = Some(m);
                            self.trex = trex;
                            self.whole_end = end;
                        }
                        None => return self.stop("the header has no usable track"),
                    }
                } else {
                    if self.recorder_layout
                        && child(body, b"mfhd").and_then(|h| be32(h, 4)).map(u64::from)
                            != Some(self.fragments as u64 + 1)
                    {
                        return self.stop("a fragment is out of sequence");
                    }
                    let (m, trex) = (self.movie.as_ref(), &self.trex);
                    match m.and_then(|m| parse_moof(body, start, m, trex, &self.times)) {
                        Some(fragment) => self.pending = Some(fragment),
                        None => return self.stop("a fragment header is damaged"),
                    }
                }
                self.pos = end;
                self.step = Step::Header;
                self.done = self.pos >= self.file_len;
                if self.done
                    && let Some(fragment) = &self.pending
                {
                    self.truncated_at_eof =
                        fragment.start == self.whole_end && fragment.media_follows(self.pos);
                }
            }
        }
    }

    fn on_header(&mut self, bytes: &[u8]) {
        if (bytes.len() < 8 || (bytes.len() < 16 && be32(bytes, 0) == Some(1)))
            && bytes.len() as u64 == self.file_len - self.pos
        {
            self.truncated_at_eof = if let Some(fragment) = &self.pending {
                fragment.start == self.whole_end
                    && fragment.media_follows(self.pos)
                    && (!self.recorder_layout
                        || fragment
                            .media_end(self.pos + 8)
                            .is_some_and(|end| box_prefix(bytes, (end - self.pos) as u32, b"mdat")))
            } else {
                self.pos == self.whole_end
                    && (!self.recorder_layout || {
                        let mut size = [0; 4];
                        let n = bytes.len().min(4);
                        size[..n].copy_from_slice(&bytes[..n]);
                        let first = u32::from_be_bytes(size) as u64;
                        let last = first | (u64::from(u32::MAX) >> (n * 8));
                        first <= MAX_HEADER_BOX
                            && last >= 68
                            && b"moof".starts_with(bytes.get(4..).unwrap_or_default())
                    })
            };
            return self.stop("the file ends inside a box header");
        }
        let Some((kind, hlen, size)) = header(bytes) else {
            return self.stop("the file ends inside a box header, or a box header is damaged");
        };
        if bytes.len() < hlen {
            return self.stop("the file ends inside a box header");
        }
        let size = size.unwrap_or(self.file_len - self.pos);
        let Some(end) = self.pos.checked_add(size) else {
            return self.stop("the file ends inside a box");
        };
        if self.recorder_layout
            && ((self.pending.is_some() != (&kind == b"mdat"))
                || !matches!(&kind, b"ftyp" | b"moov" | b"moof" | b"mdat" | b"free")
                || (self.movie.is_some() && matches!(&kind, b"ftyp" | b"free")))
        {
            return self.stop("unexpected box in a recording");
        }
        if end > self.file_len {
            if &kind == b"moof"
                && self.pending.is_none()
                && self.movie.is_some()
                && self.pos == self.whole_end
                && size <= MAX_HEADER_BOX
            {
                self.step = Step::Body {
                    kind,
                    start: self.pos,
                    end,
                };
                return;
            }
            // The trun ranges independently determine the recorder's packed mdat size.
            self.truncated_at_eof = &kind == b"mdat"
                && self
                    .pending
                    .as_ref()
                    .filter(|fragment| fragment.start == self.whole_end)
                    .and_then(|f| f.media_end(self.pos + hlen as u64))
                    == Some(end);
            return self.stop("the file ends inside a box");
        }
        match &kind {
            b"moov" | b"moof" => {
                if size > MAX_HEADER_BOX {
                    return self.stop("a header box is too large to be real");
                }
                if &kind == b"moof" && self.movie.is_none() {
                    return self.stop("a fragment comes before the header");
                }
                if &kind == b"moov" && self.movie.is_some() {
                    return self.stop("a second header");
                }
                self.step = Step::Body {
                    kind,
                    start: self.pos,
                    end,
                };
                return;
            }
            b"mdat" => {
                if let Some(fragment) = self.pending.take() {
                    let body = self.pos + hlen as u64;
                    if self.recorder_layout && fragment.media_end(body) != Some(end) {
                        return self.stop("a fragment's media size disagrees with its samples");
                    }
                    if fragment
                        .samples
                        .iter()
                        .any(|(_, s)| s.offset < body || s.offset + s.size as u64 > end)
                    {
                        return self.stop("a fragment's samples lie outside its media data");
                    }
                    if let Some(m) = self.movie.as_mut() {
                        if fragment.anchors.iter().any(|&(ti, start)| {
                            m.tracks[ti]
                                .samples
                                .last()
                                .is_some_and(|last| start <= last.time)
                        }) {
                            return self
                                .stop("a fragment's decode time overlaps a prior sample start");
                        }
                        let mut added = vec![0usize; m.tracks.len()];
                        for (ti, _) in &fragment.samples {
                            added[*ti] += 1;
                        }
                        if m.tracks
                            .iter()
                            .zip(&added)
                            .any(|(t, &a)| t.samples.len() + a > self.track_cap)
                        {
                            return self.stop("a track has too many samples");
                        }
                        for (ti, start) in fragment.anchors {
                            let track = &mut m.tracks[ti];
                            if let Some(last) = track.samples.last_mut() {
                                let bound = (start - last.time).min(u64::from(u32::MAX)) as u32;
                                // Video holds until the next boundary. A missing patch can
                                // leave it short, and an interrupted patch can make it too long.
                                last.duration = if track.kind == Kind::Video {
                                    bound
                                } else {
                                    last.duration.min(bound)
                                };
                            }
                        }
                        for (ti, s) in fragment.samples {
                            m.tracks[ti].samples.push(s);
                        }
                    }
                    self.times = fragment.times;
                    self.fragments += 1;
                    self.whole_end = end;
                }
            }
            _ => {}
        }
        self.pos = end;
        self.done = self.pos >= self.file_len;
    }

    /// What the walk found so far; after [`Need::Done`], what it found in all.
    pub fn result(&self) -> Scanned {
        self.found(self.movie.clone())
    }

    pub(crate) fn has_fragment_defaults(&self) -> bool {
        self.movie.as_ref().is_some_and(|movie| {
            movie
                .tracks
                .iter()
                .all(|track| self.trex.iter().any(|entry| entry.id == track.id))
        })
    }

    /// Like [`Scan::result`], without copying the sample records.
    pub fn into_result(mut self) -> Scanned {
        let movie = self.movie.take();
        self.found(movie)
    }

    fn found(&self, movie: Option<Movie>) -> Scanned {
        let duration_100ns = movie
            .as_ref()
            .and_then(|m| m.video())
            .map_or(0, |v| v.end_100ns());
        let problem = self.problem.or(if self.pending.is_some() {
            Some("the file ends after a fragment header")
        } else if movie.is_none() {
            Some("the file has no header")
        } else {
            None
        });
        Scanned {
            movie,
            whole_end: self.whole_end,
            fragments: self.fragments,
            truncated_at_eof: self.truncated_at_eof,
            duration_100ns,
            problem,
        }
    }
}

/// Checks the bytes actually present in an incomplete recorder moof. In particular, a
/// damaged moof size must not swallow the following mdat or later intact fragments.
fn moof_prefix(bytes: &[u8], declared: u64, sequence: Option<u64>, header_len: usize) -> bool {
    const MFHD: &[u8] = b"\0\0\0\x10mfhd\0\0\0\0";
    // mfhd, then one or more traf boxes. A recorder traf contains at least tfhd and tfdt.
    const MIN_TRAF: u64 = 44;
    if declared < 16 + MIN_TRAF || !MFHD.starts_with(&bytes[..bytes.len().min(MFHD.len())]) {
        return false;
    }
    if bytes.len() < 16 {
        return true;
    }
    if sequence.is_some_and(|seq| be32(bytes, 12).map(u64::from) != Some(seq)) {
        return false;
    }
    let mut remainder = &bytes[16..];
    let mut declared = declared - 16;
    let mut media_offset = declared as u32 + 24 + header_len as u32;
    while remainder.len() >= 8 {
        let Some((kind, _, Some(size))) = header(remainder) else {
            return false;
        };
        if &kind != b"traf" || !(MIN_TRAF..=declared).contains(&size) {
            return false;
        }
        let Ok(size) = usize::try_from(size) else {
            return false;
        };
        let available = &remainder[..size.min(remainder.len())];
        if sequence.is_some() {
            let Some(next) = traf_prefix(available, size as u32, media_offset) else {
                return false;
            };
            media_offset = next;
        }
        if size > remainder.len() {
            return true;
        }
        remainder = &remainder[size..];
        declared -= size as u64;
    }
    declared >= MIN_TRAF
        && b"traf".starts_with(remainder.get(4..).unwrap_or_default())
        && be32(remainder, 0).is_none_or(|size| (MIN_TRAF..=declared).contains(&u64::from(size)))
}

fn prefix(bytes: &[u8], at: usize, expected: &[u8]) -> bool {
    let available = bytes.get(at..).unwrap_or_default();
    expected.starts_with(&available[..available.len().min(expected.len())])
}

fn box_prefix(bytes: &[u8], size: u32, kind: &[u8; 4]) -> bool {
    prefix(bytes, 0, &size.to_be_bytes()) && prefix(bytes, 4, kind)
}

/// A recorder traf has fixed tfhd/tfdt boxes and, when it carries media, exactly one trun.
/// The trun length, sample count and media offset give independent checks on the outer sizes.
fn traf_prefix(bytes: &[u8], size: u32, media_offset: u32) -> Option<u32> {
    let empty = size == 44;
    let flags = if empty { 3 } else { 2 };
    if !prefix(
        bytes,
        8,
        &[0, 0, 0, 16, b't', b'f', b'h', b'd', 0, flags, 0, 0],
    ) || !(prefix(bytes, 20, &1u32.to_be_bytes())
        || !empty && prefix(bytes, 20, &2u32.to_be_bytes()))
        || !prefix(bytes, 24, b"\0\0\0\x14tfdt\x01\0\0\0")
    {
        return None;
    }
    if empty {
        return Some(media_offset);
    }
    let sample_bytes = size.checked_sub(64)?;
    let count = sample_bytes / 12;
    if !sample_bytes.is_multiple_of(12)
        || !(1..=MAX_FRAGMENT_SAMPLES as u32).contains(&count)
        || !prefix(bytes, 44, &(size - 44).to_be_bytes())
        || !prefix(bytes, 48, b"trun\0\0\x07\x01")
        || !prefix(bytes, 56, &count.to_be_bytes())
        || !prefix(bytes, 60, &media_offset.to_be_bytes())
    {
        return None;
    }
    bytes
        .get(64..)
        .unwrap_or_default()
        .as_chunks::<12>()
        .0
        .iter()
        .try_fold(media_offset, |offset, sample| {
            let size = be32(sample, 4)?;
            (size != 0).then(|| offset.checked_add(size)).flatten()
        })
}

impl crate::reader::Walk for Scan {
    fn need(&self) -> Need {
        Scan::need(self)
    }
    fn supply(&mut self, bytes: &[u8]) {
        Scan::supply(self, bytes)
    }
}

/// Walks a whole fragmented file held in memory; see [`Scan`].
pub fn scan(file: &[u8]) -> Scanned {
    let mut s = Scan::new(file.len() as u64);
    while let Need::Read { offset, len } = s.need() {
        let a = offset as usize;
        let b = (a + len as usize).min(file.len());
        s.supply(&file[a.min(b)..b]);
    }
    s.result()
}

fn parse_moov(body: &[u8]) -> Option<(Movie, Vec<Trex>)> {
    let mut movie = Movie::default();
    for b in children(body) {
        if &b.kind != b"trak" {
            continue;
        }
        let trak = &body[b.body..b.end];
        let tkhd = child(trak, b"tkhd")?;
        let id = be32(tkhd, if tkhd.first() == Some(&1) { 20 } else { 12 })?;
        let n = tkhd.len();
        let width = be32(tkhd, n.checked_sub(8)?)? >> 16;
        let height = be32(tkhd, n - 4)? >> 16;
        let mdia = child(trak, b"mdia")?;
        let mdhd = child(mdia, b"mdhd")?;
        let timescale = be32(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 })?;
        let hdlr = child(mdia, b"hdlr")?;
        let kind = match hdlr.get(8..12)? {
            b"vide" => Kind::Video,
            b"soun" => Kind::Audio,
            _ => continue,
        };
        let stbl = child(child(mdia, b"minf")?, b"stbl")?;
        let stsd = child(stbl, b"stsd")?;
        let e = children(stsd.get(8..)?).into_iter().next()?;
        let entry = stsd[8 + e.start..8 + e.end].to_vec();
        if timescale == 0 || movie.tracks.len() == MAX_TRACKS {
            return None;
        }
        movie.tracks.push(Track {
            id,
            kind,
            timescale,
            width,
            height,
            entry,
            samples: Vec::new(),
        });
    }
    let mut trex = Vec::new();
    if let Some(mvex) = child(body, b"mvex") {
        for b in children(mvex) {
            if &b.kind == b"trex" {
                let t = &mvex[b.body..b.end];
                trex.push(Trex {
                    id: be32(t, 4)?,
                    duration: be32(t, 12)?,
                    size: be32(t, 16)?,
                    flags: be32(t, 20)?,
                });
            }
        }
    }
    movie.video()?;
    Some((movie, trex))
}

struct Fragment {
    start: u64,
    samples: Vec<(usize, Sample)>,
    times: Vec<u64>,
    anchors: Vec<(usize, u64)>,
}

impl Fragment {
    fn media_follows(&self, moof_end: u64) -> bool {
        !self.samples.is_empty()
            && moof_end
                .checked_add(8)
                .and_then(|body| self.media_end(body))
                .is_some()
    }

    fn media_end(&self, body: u64) -> Option<u64> {
        self.samples.iter().try_fold(body, |offset, (_, sample)| {
            if sample.offset == offset {
                offset.checked_add(u64::from(sample.size))
            } else {
                None
            }
        })
    }
}

fn parse_moof(
    body: &[u8],
    moof_start: u64,
    movie: &Movie,
    trex: &[Trex],
    times: &[u64],
) -> Option<Fragment> {
    let mut out = Vec::new();
    let mut anchors = Vec::new();
    let mut times = times.to_vec();
    let mut prev_end: Option<u64> = None;
    for b in children(body) {
        if &b.kind != b"traf" {
            continue;
        }
        let traf = &body[b.body..b.end];
        let tfhd = child(traf, b"tfhd")?;
        let flags = be32(tfhd, 0)? & 0xff_ffff;
        let id = be32(tfhd, 4)?;
        let ti = movie.tracks.iter().position(|t| t.id == id)?;
        let tx = trex.iter().find(|t| t.id == id).copied().unwrap_or(Trex {
            id,
            duration: 0,
            size: 0,
            flags: 0,
        });
        let mut at = 8;
        let mut base = if flags & 0x2_0000 != 0 {
            moof_start
        } else {
            prev_end.unwrap_or(moof_start)
        };
        if flags & 0x1 != 0 {
            base = be64(tfhd, at)?;
            at += 8;
        }
        if flags & 0x2 != 0 {
            at += 4;
        }
        let mut def_dur = tx.duration;
        let mut def_size = tx.size;
        let mut def_flags = tx.flags;
        if flags & 0x8 != 0 {
            def_dur = be32(tfhd, at)?;
            at += 4;
        }
        if flags & 0x10 != 0 {
            def_size = be32(tfhd, at)?;
            at += 4;
        }
        if flags & 0x20 != 0 {
            def_flags = be32(tfhd, at)?;
        }
        if let Some(tfdt) = child(traf, b"tfdt") {
            times[ti] = if tfdt.first() == Some(&1) {
                be64(tfdt, 4)?
            } else {
                be32(tfdt, 4)? as u64
            };
            anchors.push((ti, times[ti]));
        }
        let mut cursor = base;
        for r in children(traf) {
            if &r.kind != b"trun" {
                continue;
            }
            let trun = &traf[r.body..r.end];
            let f = be32(trun, 0)? & 0xff_ffff;
            let count = be32(trun, 4)? as usize;
            let mut p = 8;
            if f & 0x1 != 0 {
                cursor = base.checked_add_signed(be32(trun, p)? as i32 as i64)?;
                p += 4;
            }
            let mut first_flags = None;
            if f & 0x4 != 0 {
                first_flags = Some(be32(trun, p)?);
                p += 4;
            }
            let per = [0x100, 0x200, 0x400, 0x800]
                .iter()
                .filter(|&&x| f & x != 0)
                .count()
                * 4;
            if count > MAX_FRAGMENT_SAMPLES - out.len()
                || count.checked_mul(per)? > trun.len().saturating_sub(p)
            {
                return None;
            }
            for i in 0..count {
                let mut field = |on: bool, def: u32| -> Option<u32> {
                    if !on {
                        return Some(def);
                    }
                    let v = be32(trun, p)?;
                    p += 4;
                    Some(v)
                };
                let duration = field(f & 0x100 != 0, def_dur)?;
                let size = field(f & 0x200 != 0, def_size)?;
                let mut sflags = field(f & 0x400 != 0, def_flags)?;
                let cto = field(f & 0x800 != 0, 0)? as i32;
                if size == 0 {
                    return None;
                }
                if i == 0 && f & 0x400 == 0 {
                    sflags = first_flags.unwrap_or(sflags);
                }
                let key = movie.tracks[ti].kind == Kind::Audio || sflags & 0x1_0000 == 0;
                out.push((
                    ti,
                    Sample {
                        offset: cursor,
                        size,
                        time: times[ti],
                        duration,
                        cto,
                        key,
                    },
                ));
                times[ti] = times[ti].checked_add(duration as u64)?;
                cursor = cursor.checked_add(size as u64)?;
            }
        }
        prev_end = Some(cursor);
    }
    Some(Fragment {
        start: moof_start,
        samples: out,
        times,
        anchors,
    })
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
