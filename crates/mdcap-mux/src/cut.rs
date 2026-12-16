//! Cuts without re-encoding: the kept time ranges of a recording snap to key frames, and the
//! kept samples become a new ordinary MP4 with the gaps closed up.
//!
//! Cuts select whole groups in presentation time, using the sync samples marked in the source.
//! [`Snap`] controls how kept ranges reach those boundaries. Video samples are copied in decode
//! order, and sound is placed relative to the same presentation boundary.
//!
//! The result is a [`Rewrite`] over the old file, as for the normal stop: the caller writes the
//! header and copies the ranges, which are the kept samples' bytes.
//!
//! Deliberately not here: frame-exact cuts (those re-encode, outside this crate), and fades.

use crate::Error;
use crate::movie::{self, Kind, Movie, Rewrite, Sample, Track};
use std::sync::Arc;

/// Which way a cut moves to the nearest key frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snap {
    /// Keep more: a kept range grows to whole groups of pictures; a group that overlaps it at
    /// all is kept.
    Outward,
    /// Keep less: a kept range shrinks to the groups of pictures wholly inside it.
    Inward,
}

/// A cut's result: the new file, and the ranges of the recording actually kept after snapping
/// (in 100 ns units of the recording's time, in order; runs that share samples are joined, runs
/// that only touch in time stay separate), for the editor to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    pub rewrite: Rewrite,
    pub kept: Vec<(i64, i64)>,
}

/// The groups of pictures of a video track: for each, its first and one-past-last sample index
/// and its presentation start and end in 100 ns units. Samples before the first key frame
/// belong to no group.
pub fn groups(video: &Track) -> Vec<(usize, usize, i64, i64)> {
    let s = &video.samples;
    let keys: Vec<usize> = (0..s.len()).filter(|&i| s[i].key).collect();
    let ts = video.timescale;
    keys.iter()
        .enumerate()
        .map(|(k, &i)| {
            let j = keys.get(k + 1).copied().unwrap_or(s.len());
            let end = if j < s.len() {
                presentation_time(&s[j])
            } else {
                s[i..j]
                    .iter()
                    .map(|sample| {
                        sample
                            .time
                            .saturating_add(u64::from(sample.duration))
                            .saturating_add_signed(i64::from(sample.cto))
                    })
                    .max()
                    .unwrap_or(0)
            };
            (
                i,
                j,
                movie::to_100ns(presentation_time(&s[i]), ts),
                movie::to_100ns(end, ts),
            )
        })
        .collect()
}

fn presentation_time(sample: &Sample) -> u64 {
    sample.time.saturating_add_signed(i64::from(sample.cto))
}

/// Cuts a movie down to the given ranges (start and end in 100 ns units of the recording's
/// time; empty, reversed and overlapping ranges are fine) and describes the new file. Ranges
/// snap as `snap` says. Nothing left gives [`Error::NothingKept`]; a movie without video gives
/// [`Error::NoVideo`]; a movie the normal stop would refuse is refused the same way.
pub fn cut(m: &Movie, keep: &[(i64, i64)], snap: Snap) -> Result<Cut, Error> {
    let video = m
        .video()
        .filter(|v| !v.samples.is_empty())
        .ok_or(Error::NoVideo)?;
    let gs = groups(video);
    let mut chosen = vec![false; gs.len()];
    for &(a, b) in keep {
        if b <= a {
            continue;
        }
        for (g, &(_, _, s, e)) in gs.iter().enumerate() {
            let take = match snap {
                Snap::Outward => s < b && e > a,
                Snap::Inward => s >= a && e <= b,
            };
            chosen[g] |= take;
        }
    }
    // Runs of neighbouring chosen groups: (first sample, end sample, start, end).
    let mut runs: Vec<(usize, usize, i64, i64)> = Vec::new();
    for (g, &(i, j, s, e)) in gs.iter().enumerate() {
        if !chosen[g] {
            continue;
        }
        match runs.last_mut() {
            Some(r) if r.1 == i => {
                r.1 = j;
                r.3 = e;
            }
            _ => runs.push((i, j, s, e)),
        }
    }
    if runs.is_empty() {
        return Err(Error::NothingKept);
    }
    build(m, video, &runs, false)
}

/// Selects a keyframe at or before the in point and the latest safe frame boundary
/// at or before the out point. Reordered pictures are kept only when their presentation
/// prefix is also a decode-order prefix.
pub struct FrameBoundaries {
    keys: Arc<[(i64, usize)]>,
    ends: Vec<(i64, usize)>,
    tree: Vec<usize>,
    base: usize,
}

impl FrameBoundaries {
    /// Builds the lookup off the window thread.
    pub fn new(video: &Track) -> Self {
        Self::build(video, None, || true).expect("uncancellable boundary build")
    }

    /// Builds the lookup with the video's clean points sorted by (PTS in 100 ns, sample index).
    /// Returns `None` if the caller cancels indexing.
    pub fn with_clean_points(
        video: &Track,
        keys: Arc<[(i64, usize)]>,
        current: impl Fn() -> bool,
    ) -> Option<Self> {
        Self::build(video, Some(keys), current)
    }

    fn build(
        video: &Track,
        shared_keys: Option<Arc<[(i64, usize)]>>,
        current: impl Fn() -> bool,
    ) -> Option<Self> {
        if !current() {
            return None;
        }
        let samples = &video.samples;
        let mut suffix = vec![u64::MAX; samples.len() + 1];
        for i in (0..samples.len()).rev() {
            if i % 4096 == 0 && !current() {
                return None;
            }
            suffix[i] = suffix[i + 1].min(presentation_time(&samples[i]));
        }
        let mut presentation_end = 0;
        let mut keys = Vec::new();
        let mut ends = Vec::new();
        // A decreasing stack finds the last preceding picture at or beyond each
        // boundary. An end is safe exactly when that picture precedes the chosen key.
        let mut stack: Vec<(u64, usize)> = Vec::new();
        let mut bad = Vec::new();
        let mut any_bad = false;
        for i in 0..samples.len() {
            if i % 4096 == 0 && !current() {
                return None;
            }
            let pts = presentation_time(&samples[i]);
            if shared_keys.is_none() && samples[i].key {
                keys.push((movie::to_100ns(pts, video.timescale), i));
            }
            presentation_end =
                presentation_end.max(pts.saturating_add(u64::from(samples[i].duration)));
            while stack.last().is_some_and(|&(p, _)| p <= pts) {
                stack.pop();
            }
            stack.push((pts, i + 1));
            let boundary = if i + 1 == samples.len() {
                presentation_end
            } else {
                suffix[i + 1]
            };
            let n = stack.partition_point(|&(p, _)| p >= suffix[i + 1]);
            let last_bad = n.checked_sub(1).map_or(0, |j| stack[j].1);
            bad.push(last_bad);
            any_bad |= last_bad != 0;
            ends.push((movie::to_100ns(boundary, video.timescale), i + 1));
        }
        let keys = shared_keys.unwrap_or_else(|| {
            keys.sort_unstable();
            keys.into()
        });
        if !any_bad {
            return current().then_some(Self {
                keys,
                ends,
                tree: Vec::new(),
                base: 0,
            });
        }
        if !current() {
            return None;
        }
        let base = bad.len().max(1).next_power_of_two();
        let mut tree = vec![usize::MAX; base * 2];
        tree[base..base + bad.len()].copy_from_slice(&bad);
        for i in (1..base).rev() {
            if i % 4096 == 0 && !current() {
                return None;
            }
            tree[i] = tree[2 * i].min(tree[2 * i + 1]);
        }
        current().then_some(Self {
            keys,
            ends,
            tree,
            base,
        })
    }

    pub fn bounds(&self, start: i64, end: i64) -> Result<(usize, usize, i64, i64), Error> {
        if start < 0 || end <= start {
            return Err(Error::NothingKept);
        }
        let k = self.keys.partition_point(|&(t, _)| t <= start);
        let (key_time, first) = self
            .keys
            .get(if k == 0 {
                0
            } else {
                k.checked_sub(1).ok_or(Error::NothingKept)?
            })
            .copied()
            .ok_or(Error::NothingKept)?;
        let begin = if k == 0 || start == 0 { 0 } else { key_time };
        let n = self.ends.partition_point(|&(t, _)| t <= end);
        fn rightmost(
            tree: &[usize],
            node: usize,
            lo: usize,
            hi: usize,
            limit: usize,
            first: usize,
        ) -> Option<usize> {
            if lo >= limit || tree[node] > first {
                return None;
            }
            if hi - lo == 1 {
                return Some(lo);
            }
            let mid = (lo + hi) / 2;
            rightmost(tree, node * 2 + 1, mid, hi, limit, first)
                .or_else(|| rightmost(tree, node * 2, lo, mid, limit, first))
        }
        let index = if self.tree.is_empty() {
            n.checked_sub(1).ok_or(Error::NothingKept)?
        } else {
            rightmost(&self.tree, 1, 0, self.base, n, first).ok_or(Error::NothingKept)?
        };
        let (finish, after) = self.ends[index];
        if after <= first || finish <= begin || finish <= start {
            return Err(Error::NothingKept);
        }
        Ok((first, after, begin, finish))
    }
}

pub fn frame_bounds(
    video: &Track,
    start: i64,
    end: i64,
) -> Result<(usize, usize, i64, i64), Error> {
    FrameBoundaries::new(video).bounds(start, end)
}

/// A single kept range with a frame-accurate, decode-safe end.
pub fn cut_frame_end(m: &Movie, start: i64, end: i64) -> Result<Cut, Error> {
    let video = m
        .video()
        .filter(|v| !v.samples.is_empty())
        .ok_or(Error::NoVideo)?;
    let run = frame_bounds(video, start, end)?;
    build_frame_end(m, run)
}

/// Build an export using bounds previously resolved against this movie's video track.
pub fn build_frame_end(m: &Movie, run: (usize, usize, i64, i64)) -> Result<Cut, Error> {
    build_frame_ends(m, &[run])
}

/// Bounds of one kept piece: first and one-past-last video sample, and the presentation start
/// and end it covers, in 100 ns units (as [`FrameBoundaries::bounds`] gives them).
pub type Run = (usize, usize, i64, i64);

impl FrameBoundaries {
    /// Resolves several kept ranges, in any order, each as [`bounds`](Self::bounds) does: from
    /// its preceding key frame to its latest decode-safe frame boundary. A range with no
    /// decodable picture of its own is left out. Pieces that overlap or touch once snapped (a
    /// key frame before a cut's end reaches back into the piece before it) are resolved again
    /// as one span, so its end is safe from the earlier key frame too. The result is in order
    /// with no sample twice. Nothing left gives [`Error::NothingKept`].
    pub fn resolve(&self, ranges: &[(i64, i64)]) -> Result<Vec<Run>, Error> {
        let mut ranges: Vec<(i64, i64)> = ranges.iter().copied().filter(|r| r.1 > r.0).collect();
        ranges.sort_unstable();
        // Each piece with the range it was resolved from.
        let mut joined: Vec<((i64, i64), Run)> = Vec::with_capacity(ranges.len());
        for range in ranges {
            let Ok(run) = self.bounds(range.0, range.1) else {
                continue;
            };
            match joined.last_mut() {
                Some((span, last)) if run.0 <= last.1 => {
                    let wider = (span.0, span.1.max(range.1));
                    // The wider span holds the earlier piece's own pictures, so it resolves.
                    if let Ok(both) = self.bounds(wider.0, wider.1) {
                        *span = wider;
                        *last = both;
                    }
                }
                _ => joined.push((range, run)),
            }
        }
        if joined.is_empty() {
            Err(Error::NothingKept)
        } else {
            Ok(joined.into_iter().map(|(_, run)| run).collect())
        }
    }
}

/// Several kept ranges, each from its preceding key frame to a frame-accurate, decode-safe end,
/// closed up into one file: the middle of a recording cut out without re-encoding.
pub fn cut_frame_ends(m: &Movie, ranges: &[(i64, i64)]) -> Result<Cut, Error> {
    let video = m
        .video()
        .filter(|v| !v.samples.is_empty())
        .ok_or(Error::NoVideo)?;
    let runs = FrameBoundaries::new(video).resolve(ranges)?;
    build_frame_ends(m, &runs)
}

/// Build an export of several pieces resolved against this movie's video track (as
/// [`FrameBoundaries::resolve`] gives them: in order, no sample twice). The pieces follow each
/// other with no gap; each sound packet stays at its distance from its piece's start.
pub fn build_frame_ends(m: &Movie, runs: &[Run]) -> Result<Cut, Error> {
    let video = m
        .video()
        .filter(|v| !v.samples.is_empty())
        .ok_or(Error::NoVideo)?;
    if runs.is_empty() {
        return Err(Error::NothingKept);
    }
    let mut previous: Option<&Run> = None;
    for run in runs {
        if run.0 >= run.1 || run.1 > video.samples.len() || run.3 <= run.2 {
            return Err(Error::NothingKept);
        }
        if previous.is_some_and(|p| run.0 < p.1 || run.2 < p.3) {
            return Err(Error::Malformed("kept pieces overlap or are out of order"));
        }
        previous = Some(run);
    }
    build(m, video, runs, true)
}

fn build(
    m: &Movie,
    video: &Track,
    runs: &[(usize, usize, i64, i64)],
    limit: bool,
) -> Result<Cut, Error> {
    let mut out = Movie::default();
    for t in &m.tracks {
        let mut samples: Vec<Sample> = Vec::new();
        let legacy_cto = t.kind == Kind::Video && t.samples.iter().any(|s| s.cto != 0);
        let mut new_start = 0i64;
        for &(i, j, s, e) in runs {
            if t.kind == Kind::Video && std::ptr::eq(t, video) {
                let base = &t.samples[i];
                let key_pts = movie::to_100ns(presentation_time(base), t.timescale);
                let at = movie::from_100ns(new_start + (key_pts - s).max(0), t.timescale);
                let decode_at = if legacy_cto {
                    samples.last().map_or(0, |x| x.time + u64::from(x.duration))
                } else {
                    at
                };
                for x in &t.samples[i..j] {
                    let time = decode_at + (x.time - base.time);
                    let cto = i128::from(at) - i128::from(decode_at) + i128::from(x.cto)
                        - i128::from(base.cto);
                    let cto = i32::try_from(cto).map_err(|_| {
                        Error::Malformed("cut composition offset exceeds MP4 range")
                    })?;
                    samples.push(Sample { time, cto, ..*x });
                }
            } else if t.kind == Kind::Audio {
                for x in &t.samples {
                    let src = movie::to_100ns(presentation_time(x), t.timescale);
                    if src < s || src >= e {
                        continue;
                    }
                    let time = movie::from_100ns(new_start + (src - s), t.timescale);
                    if samples.last().is_none_or(|p: &Sample| p.time < time) {
                        samples.push(Sample { time, cto: 0, ..*x });
                    }
                }
            }
            new_start += e - s;
        }
        if !samples.is_empty() {
            out.tracks.push(Track {
                id: t.id,
                kind: t.kind,
                timescale: t.timescale,
                width: t.width,
                height: t.height,
                entry: t.entry.clone(),
                samples,
            });
        }
    }
    let kept = runs.iter().map(|r| (r.2, r.3)).collect();
    Ok(Cut {
        rewrite: movie::progressive_limit(
            &out,
            limit.then(|| runs.iter().map(|r| (r.3 - r.2) as u64).sum()),
        )?,
        kept,
    })
}

#[cfg(test)]
#[path = "cut_tests.rs"]
mod tests;
