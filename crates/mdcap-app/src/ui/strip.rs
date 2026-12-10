//! The timeline's strip of frames. A second preview worker decodes one small picture per
//! tile, one at a time, off the window thread. A reply asks for the next tile, so nothing is
//! polled or timed: the strip fills while pictures keep arriving and then sits still. Tiles
//! are cached until the layout (tile count or size) changes.

use super::playback::{Action, Reply, Worker, pts};
use mdcap_mux::movie::Track;
use mdshared_text::bitmap::Bitmap;
use std::{io, time::Instant};

pub(super) const STRIP_H: f32 = 44.;
const MAX_TILES: usize = 64;

/// How many tiles span a strip `width` wide, and the device size of the picture for each.
/// The size depends on the strip's height and the clip's shape only, so a window being
/// resized does not redo tiles until the count changes.
pub(super) fn tile_layout(width: f32, aspect: f32, scale: f32) -> (usize, (u32, u32)) {
    let tile = (STRIP_H * aspect.clamp(0.25, 8.)).max(8.);
    let count = ((width / tile).ceil() as usize).clamp(1, MAX_TILES);
    let device = |logical: f32| (logical * scale).round().max(1.) as u32;
    (count, (device(tile), device(STRIP_H)))
}

/// The time a tile shows: its middle.
pub(super) fn tile_time(index: usize, count: usize, duration: i64) -> i64 {
    (((index as f64 + 0.5) / count.max(1) as f64) * duration as f64) as i64
}

/// The times of the clean points, sorted: a tile is a picture at one of them, so making it
/// is a single decode and not a run from the clean point before the middle of the tile.
pub(super) fn key_times(track: &Track) -> Vec<i64> {
    let mut keys: Vec<_> = track
        .samples
        .iter()
        .filter(|s| s.key)
        .map(|s| pts(s, track.timescale))
        .collect();
    keys.sort_unstable();
    keys
}

/// The clean point at or before `t` (the first one when `t` is before them all).
fn snap(keys: &[i64], t: i64) -> i64 {
    keys.partition_point(|&k| k <= t)
        .checked_sub(1)
        .map_or_else(|| keys.first().copied().unwrap_or(t), |i| keys[i])
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    count: usize,
    bounds: (u32, u32),
}

/// Makes the tiles with a second decoder that lives only while there is something to make:
/// it is dropped when the strip is full or has failed, and made again for a new layout.
/// Nothing is requested while a recording plays, so the strip never competes with the
/// picture; [`kick`](Thumbs::kick) goes on when it stops.
#[derive(Default)]
pub(super) struct Thumbs {
    worker: Option<Worker>,
    failed: bool,
    layout: Option<Layout>,
    /// A layout asked for while a tile was being made. It is taken up when that tile
    /// arrives, so a window being resized restarts the strip at most once per tile.
    wanted: Option<Layout>,
    tiles: Vec<Option<Bitmap>>,
    next: usize,
    in_flight: bool,
    duration: i64,
    keys: Option<Vec<i64>>,
}

impl Thumbs {
    pub fn close(&self) {
        if let Some(worker) = &self.worker {
            worker.close();
        }
    }

    pub fn finish(&mut self, deadline: Instant) {
        if let Some(mut worker) = self.worker.take() {
            worker.finish(deadline);
        }
    }

    pub fn tiles(&self) -> &[Option<Bitmap>] {
        &self.tiles
    }

    /// Lays the strip out for `width`. A new layout starts the tiles again from the left.
    /// `keys` lists the clean points (asked for once) and `start` makes the worker.
    #[allow(clippy::too_many_arguments)]
    pub fn layout(
        &mut self,
        width: f32,
        aspect: f32,
        scale: f32,
        duration: i64,
        playing: bool,
        keys: impl FnOnce() -> Vec<i64>,
        start: impl FnOnce() -> io::Result<Worker>,
    ) {
        if self.failed || duration <= 0 || width < 1. {
            return;
        }
        let (count, bounds) = tile_layout(width, aspect, scale);
        let layout = Layout { count, bounds };
        if self.layout == Some(layout) {
            self.wanted = None;
            return;
        }
        if self.in_flight {
            self.wanted = Some(layout);
            return;
        }
        self.duration = duration;
        if self.keys.is_none() {
            self.keys = Some(keys());
        }
        if self.worker.is_none() {
            match start() {
                Ok(worker) => self.worker = Some(worker),
                Err(_) => {
                    self.failed = true;
                    return;
                }
            }
        }
        self.begin(layout);
        self.request(playing);
    }

    fn begin(&mut self, layout: Layout) {
        self.layout = Some(layout);
        self.wanted = None;
        self.tiles = vec![None; layout.count];
        self.next = 0;
    }

    fn request(&mut self, playing: bool) {
        if playing || self.in_flight {
            return;
        }
        let (Some(worker), Some(layout), Some(keys)) = (&self.worker, self.layout, &self.keys)
        else {
            return;
        };
        if self.next < layout.count {
            let time = snap(keys, tile_time(self.next, layout.count, self.duration));
            worker.request(Action::Seek(time), layout.bounds);
            self.in_flight = true;
        }
    }

    /// Goes on with the tiles when nothing is playing.
    pub fn kick(&mut self, playing: bool) {
        self.request(playing);
    }

    /// A tile arrived. Whether the strip changed and wants drawing.
    pub fn receive(&mut self, reply: Reply, playing: bool) -> bool {
        if !self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_current(&reply))
        {
            return false;
        }
        self.in_flight = false;
        let mut drawn = false;
        match reply.result {
            Ok(Some(frame)) if self.wanted.is_none() => {
                if let Some(slot) = self.tiles.get_mut(self.next) {
                    *slot = Some(frame.picture.clone());
                }
                drawn = true;
            }
            Ok(_) => {}
            // A strip that cannot be made stays blank; playback reports its own problems.
            Err(_) => {
                self.failed = true;
                self.worker = None;
                return false;
            }
        }
        if let Some(layout) = self.wanted.take() {
            self.begin(layout);
            drawn = true;
        } else {
            self.next += 1;
        }
        if self.layout.is_some_and(|layout| self.next >= layout.count) {
            // Full: the decoder and its surfaces are let go.
            self.worker = None;
        } else {
            self.request(playing);
        }
        drawn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_strip_and_keep_their_size_while_it_is_resized() {
        let (count, bounds) = tile_layout(800., 16. / 9., 1.5);
        assert!(count as f32 * STRIP_H * 16. / 9. >= 800.);
        assert_eq!(bounds, ((STRIP_H * 16. / 9. * 1.5).round() as u32, 66));
        let (_, wider) = tile_layout(803., 16. / 9., 1.5);
        assert_eq!(wider, bounds);
        assert_eq!(tile_layout(0., 1., 1.).0, 1);
        assert_eq!(tile_layout(1e9, 1., 1.).0, MAX_TILES);
    }

    #[test]
    fn tiles_snap_to_the_clean_point_at_or_before() {
        let keys = [100, 500, 900];
        assert_eq!(snap(&keys, 50), 100);
        assert_eq!(snap(&keys, 100), 100);
        assert_eq!(snap(&keys, 499), 100);
        assert_eq!(snap(&keys, 501), 500);
        assert_eq!(snap(&keys, 5000), 900);
        assert_eq!(snap(&[], 7), 7);
    }

    #[test]
    fn tile_times_are_the_middles_of_equal_parts() {
        assert_eq!(tile_time(0, 4, 800), 100);
        assert_eq!(tile_time(3, 4, 800), 700);
        assert_eq!(tile_time(0, 1, 1000), 500);
    }
}
