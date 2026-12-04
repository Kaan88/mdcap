//! Cuts without re-encoding: the kept time ranges of a recording snap to key frames, and the
//! kept samples become a new ordinary MP4 with the gaps closed up.
//!
//! The video is cut in whole groups of pictures (a key frame and the frames up to the next key
//! frame), so every kept frame can be decoded and no B-frame loses its reference. [`Snap`] says
//! which way a cut moves to reach a key frame. The sound keeps the samples that start inside a
//! kept group, each placed at the same distance from the group's start as in the recording, so
//! sound and picture stay in step across every cut.
//!
//! The result is a [`Rewrite`] over the old file, as for the normal stop: the caller writes the
//! header and copies the ranges, which are the kept samples' bytes.
//!
//! Deliberately not here: frame-exact cuts (those re-encode, outside this crate), and fades.

use crate::Error;
use crate::movie::{self, Kind, Movie, Rewrite, Sample, Track};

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
/// (in 100 ns units of the recording's time, in order, merged when they touch), for the editor
/// to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    pub rewrite: Rewrite,
    pub kept: Vec<(i64, i64)>,
}

/// The groups of pictures of a video track: for each, its first and one-past-last sample index
/// and its start and end in 100 ns units. Samples before the first key frame belong to no group.
pub fn groups(video: &Track) -> Vec<(usize, usize, i64, i64)> {
    let s = &video.samples;
    let keys: Vec<usize> = (0..s.len()).filter(|&i| s[i].key).collect();
    let ts = video.timescale;
    keys.iter()
        .enumerate()
        .map(|(k, &i)| {
            let j = keys.get(k + 1).copied().unwrap_or(s.len());
            let end = if j < s.len() { s[j].time } else { video.end() };
            (
                i,
                j,
                movie::to_100ns(s[i].time, ts),
                movie::to_100ns(end, ts),
            )
        })
        .collect()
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
    let mut out = Movie::default();
    for t in &m.tracks {
        let mut samples = Vec::new();
        let mut new_start = 0i64;
        for &(i, j, s, e) in &runs {
            if t.kind == Kind::Video && std::ptr::eq(t, video) {
                let base = t.samples[i].time;
                let at = movie::from_100ns(new_start, t.timescale);
                samples.extend(t.samples[i..j].iter().map(|x| Sample {
                    time: at + (x.time - base),
                    ..*x
                }));
            } else if t.kind == Kind::Audio {
                for x in &t.samples {
                    let src = movie::to_100ns(x.time, t.timescale);
                    if src < s || src >= e {
                        continue;
                    }
                    let time = movie::from_100ns(new_start + (src - s), t.timescale);
                    if samples.last().is_none_or(|p: &Sample| p.time < time) {
                        samples.push(Sample { time, ..*x });
                    }
                }
            }
            new_start += e - s;
        }
        if !samples.is_empty() {
            out.tracks.push(Track {
                samples,
                ..t.clone()
            });
        }
    }
    let kept = runs.iter().map(|r| (r.2, r.3)).collect();
    Ok(Cut {
        rewrite: movie::progressive(&out)?,
        kept,
    })
}

#[cfg(test)]
#[path = "cut_tests.rs"]
mod tests;
