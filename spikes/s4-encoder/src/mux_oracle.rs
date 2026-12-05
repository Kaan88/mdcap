//! Expectations come from the encoder journal and requested edit ranges, independently of the muxer's index.
use crate::fail;
use std::{fs, path::Path};
use windows::core::Result;
const DEFAULT_RANGES: [(i64, i64); 2] = [(2_500_000, 34_700_000), (64_300_000, 96_700_000)];
#[derive(Clone, Debug)]
pub struct Frame {
    pub source_index: usize,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub key: bool,
}
#[derive(Clone)]
pub struct Expected {
    pub video: Vec<Frame>,
    pub audio: Vec<i64>,
    pub audio_indices: Vec<usize>,
    pub end: i64,
}
pub fn ticks(t: i64, hz: i64) -> i64 {
    (t * hz + 5_000_000) / 10_000_000
}
pub fn require(ok: bool, msg: impl AsRef<str>) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(fail(msg.as_ref()))
    }
}

fn trace_rows(trace: &str, killed: bool) -> Result<Vec<Vec<i64>>> {
    let trace = if trace.ends_with('\n') {
        trace
    } else {
        require(killed, "MFT trace is missing its final newline")?;
        // A kill can interrupt one of the writes made while formatting the last row.
        // That sample has not reached the muxer yet.
        trace.rsplit_once('\n').map_or("", |(complete, _)| complete)
    };
    trace
        .lines()
        .map(|line| {
            let cols = line
                .split_whitespace()
                .map(str::parse::<i64>)
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|_| fail("invalid trace integer"))?;
            require(cols.len() == 5, "incomplete MFT trace row")?;
            require(cols[0] == cols[1], "raw MFT output PTS differs from DTS")?;
            Ok(cols)
        })
        .collect()
}

impl Expected {
    pub fn load(path: &Path, killed: bool, variable: bool) -> Result<Self> {
        let trace = fs::read_to_string(path.with_extension("trace"))?;
        let rows = trace_rows(&trace, killed)?;
        require(rows.len() > 1 && rows[0][3] == 1, "missing first coded key")?;
        let origin = if variable { 0 } else { rows[0][1] };
        if variable {
            require(rows[0][1] >= 1_370_000, "nonzero test origin missing")?;
            require(
                rows.windows(2).any(|p| p[1][0] - p[0][0] >= 330000),
                "variable input did not contain a doubled interval",
            )?;
            for row in &rows {
                let slot = ((row[0] - 1_370_000) * 60 + 5_000_000) / 10_000_000;
                require(slot % 3 != 2, "an intentionally omitted slot was encoded")?;
            }
        }
        let n = if killed {
            rows.iter().rposition(|r| r[3] == 1).unwrap_or(0)
        } else {
            rows.len()
        };
        require(n > 0, "no committed GOP before kill")?;
        let mut video = Vec::new();
        for (i, r) in rows.iter().enumerate().take(n) {
            let stop = 100_000_000 + if variable { 1_370_000 } else { 0 };
            let until = rows.get(i + 1).map_or(stop, |v| v[1]);
            video.push(Frame {
                source_index: i,
                pts: ticks(r[0] - origin, 90000),
                dts: ticks(r[1] - origin, 90000),
                duration: ticks(until - origin, 90000) - ticks(r[1] - origin, 90000),
                key: r[3] != 0,
            });
        }
        let end = video.last().unwrap().dts + video.last().unwrap().duration;
        let first_audio = ticks(rows[0][1] - origin, 48000) + crate::tone::START;
        let audio: Vec<_> = (0..)
            .map(|i| first_audio + i * 1024)
            .take_while(|t| t * 90000 < end * 48000)
            .collect();
        let audio_indices = (0..audio.len()).collect();
        Ok(Self {
            video,
            audio,
            audio_indices,
            end,
        })
    }
    /// Keep the default editing gesture when it yields two separated runs in both directions.
    /// A long producer stall can put both gestures in adjacent GOPs. Move the gestures inside
    /// the observed GOPs in that case, so both independently selectable sections get tested.
    pub fn requested_ranges(&self) -> Result<[(i64, i64); 2]> {
        if self.cut(&DEFAULT_RANGES, true).is_ok() && self.cut(&DEFAULT_RANGES, false).is_ok() {
            return Ok(DEFAULT_RANGES);
        }
        let mut edges: Vec<_> = self
            .video
            .iter()
            .filter(|f| f.key)
            .map(|f| (f.dts * 10_000_000 + 45_000) / 90_000)
            .collect();
        edges.push((self.end * 10_000_000 + 45_000) / 90_000);
        require(
            edges.len() >= 7,
            "fewer than six GOPs available for two independently snapped ranges",
        )?;
        let middle = |i: usize| (edges[i] + edges[i + 1]) / 2;
        Ok([(middle(0), middle(2)), (middle(4), *edges.last().unwrap())])
    }
    pub fn cut(&self, requested: &[(i64, i64)], outward: bool) -> Result<(Self, Vec<(i64, i64)>)> {
        let mut keys: Vec<_> = self
            .video
            .iter()
            .enumerate()
            .filter(|(_, f)| f.key)
            .map(|(i, _)| i)
            .collect();
        keys.push(self.video.len());
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let time = |i: usize| self.video.get(i).map_or(self.end, |f| f.dts);
        for pair in keys.windows(2) {
            let (a, b) = (time(pair[0]), time(pair[1]));
            if requested.iter().any(|&(s, e)| {
                if outward {
                    a < ticks(e, 90000) && b > ticks(s, 90000)
                } else {
                    a >= ticks(s, 90000) && b <= ticks(e, 90000)
                }
            }) {
                if let Some(last) = runs.last_mut().filter(|r| r.1 == pair[0]) {
                    last.1 = pair[1];
                } else {
                    runs.push((pair[0], pair[1]));
                }
            }
        }
        require(runs.len() == 2, "cut does not retain two disjoint ranges")?;
        let mut out = Self {
            video: vec![],
            audio: vec![],
            audio_indices: vec![],
            end: 0,
        };
        let mut kept = vec![];
        for (i, j) in runs {
            let (a, b) = (time(i), time(j));
            kept.push((a, b));
            for f in &self.video[i..j] {
                out.video.push(Frame {
                    pts: f.pts - a + out.end,
                    dts: f.dts - a + out.end,
                    ..f.clone()
                });
            }
            for (t, index) in self.audio.iter().zip(&self.audio_indices) {
                if t * 90000 >= a * 48000 && t * 90000 < b * 48000 {
                    let at = t * 90000 + (out.end - a) * 48000;
                    out.audio.push((at + 45000) / 90000);
                    out.audio_indices.push(*index);
                }
            }
            out.end += b - a;
        }
        Ok((out, kept))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn killed_trace_ignores_only_the_unterminated_final_row() {
        assert_eq!(
            trace_rows("0 0 100 1 1\n100", true).unwrap(),
            [[0, 0, 100, 1, 1]]
        );
        assert_eq!(
            trace_rows("0 0 100 1 1\n100 100 100 0 0\n", true)
                .unwrap()
                .len(),
            2
        );
        assert!(trace_rows("0 0 100 1 1\n100", false).is_err());
        assert!(trace_rows("0 0 100 1 1\n100\n200", true).is_err());
    }
}
