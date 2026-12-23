//! The timeline's strip of frames. A second preview worker decodes one small picture per
//! tile, one at a time, off the window thread. A reply asks for the next tile, so nothing is
//! polled or timed: the strip fills while pictures keep arriving and then sits still. Tiles
//! are cached until the layout (tile count or size) changes.

use super::playback::{Action, Reply, Worker};
use mdshared_text::bitmap::Bitmap;
use std::io;

const MAX_TILES: usize = 64;

/// How many tiles span a strip `width` by `height`, and the device size of the picture for each.
/// The size depends on the strip's height and the clip's shape only, so a window being
/// resized does not redo tiles until the count changes.
pub(super) fn tile_layout(
    (width, height): (f32, f32),
    aspect: f32,
    scale: f32,
) -> (usize, (u32, u32)) {
    let tile = (height * aspect.clamp(0.25, 8.)).max(8.);
    let count = ((width / tile).ceil() as usize).clamp(1, MAX_TILES);
    let device = |logical: f32| (logical * scale).round().max(1.) as u32;
    (count, (device(tile), device(height)))
}

/// The time a tile shows: its middle.
pub(super) fn tile_time(index: usize, count: usize, duration: i64) -> i64 {
    (((index as f64 + 0.5) / count.max(1) as f64) * duration as f64) as i64
}

/// The clean point at or before `t` (the first one when `t` is before them all).
fn snap(keys: &[(i64, usize)], t: i64) -> i64 {
    keys.partition_point(|&(pts, _)| pts <= t)
        .checked_sub(1)
        .map_or_else(|| keys.first().map_or(t, |key| key.0), |i| keys[i].0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    count: usize,
    bounds: (u32, u32),
}

/// Makes the tiles with a second decoder that lives only while there is something to make:
/// it is dropped when the strip is full or has failed, and made again for a new layout.
/// Playback retires the decoder. Short seeks park it so subsequent tiles can reuse it.
#[derive(Default)]
pub(super) struct Thumbs {
    worker: Option<Worker>,
    retiring: bool,
    failed: bool,
    layout: Option<Layout>,
    tiles: Vec<Option<Bitmap>>,
    next: usize,
    in_flight: bool,
}

impl Thumbs {
    pub fn tiles(&self) -> &[Option<Bitmap>] {
        &self.tiles
    }

    pub fn cancel(&mut self) {
        if self.worker.take().is_some() {
            self.retiring = true;
        }
        self.in_flight = false;
    }

    pub fn suspend(&mut self) {
        if self.in_flight
            && let Some(worker) = &self.worker
        {
            worker.supersede();
            self.in_flight = false;
        }
    }

    pub fn stopped(&mut self) {
        if !self.retiring && self.worker.take().is_some() {
            self.failed = true;
            self.in_flight = false;
        }
        self.retiring = false;
    }

    /// Advance the current layout by one tile if no other tile is in flight.
    pub fn advance(
        &mut self,
        geometry: ((f32, f32), f32, f32),
        duration: i64,
        keys: &[(i64, usize)],
        start: impl FnOnce() -> io::Result<Worker>,
    ) {
        let (size, aspect, scale) = geometry;
        if self.failed || duration <= 0 || size.0 < 1. {
            return;
        }
        let (count, bounds) = tile_layout(size, aspect, scale);
        let layout = Layout { count, bounds };
        if self.layout != Some(layout) {
            self.suspend();
            self.layout = Some(layout);
            self.tiles = vec![None; layout.count];
            self.next = 0;
        }
        if self.retiring || self.in_flight || self.next >= count {
            return;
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
        let time = snap(keys, tile_time(self.next, count, duration));
        self.worker
            .as_ref()
            .expect("active strip worker")
            .request(Action::Seek(time), bounds);
        self.in_flight = true;
    }

    /// A tile arrived. Whether the strip changed and wants drawing.
    pub fn receive(&mut self, reply: Reply) -> bool {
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
            Ok(Some(frame)) => {
                if let Some(slot) = self.tiles.get_mut(self.next) {
                    *slot = Some(frame.picture.clone());
                }
                drawn = true;
            }
            Ok(None) => {}
            // A strip that cannot be made stays blank; playback reports its own problems.
            Err(_) => {
                self.failed = true;
                self.cancel();
                return false;
            }
        }
        self.next += 1;
        if self.layout.is_some_and(|layout| self.next >= layout.count) {
            // Full: the decoder and its surfaces are let go.
            self.cancel();
        }
        drawn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_strip_and_keep_their_size_while_it_is_resized() {
        let (count, bounds) = tile_layout((800., 44.), 16. / 9., 1.5);
        assert!(count as f32 * 44. * 16. / 9. >= 800.);
        assert_eq!(bounds, ((44_f32 * 16. / 9. * 1.5).round() as u32, 66));
        let (_, wider) = tile_layout((803., 44.), 16. / 9., 1.5);
        assert_eq!(wider, bounds);
        assert_eq!(tile_layout((0., 44.), 1., 1.).0, 1);
        assert_eq!(tile_layout((1e9, 44.), 1., 1.).0, MAX_TILES);
    }

    #[test]
    fn tiles_snap_to_the_clean_point_at_or_before() {
        let keys = [(100, 0), (500, 4), (900, 8)];
        assert_eq!(snap(&keys, 50), 100);
        assert_eq!(snap(&keys, 100), 100);
        assert_eq!(snap(&keys, 499), 100);
        assert_eq!(snap(&keys, 501), 500);
        assert_eq!(snap(&keys, 5000), 900);
        assert_eq!(snap(&[], 7), 7);
    }

    #[test]
    fn a_cancelled_strip_waits_for_decoder_retirement() {
        let mut thumbs = Thumbs {
            retiring: true,
            ..Thumbs::default()
        };
        let geometry = ((300., 44.), 16. / 9., 1.);
        thumbs.advance(geometry, 100, &[(0, 0)], || {
            panic!("the previous decoder is still retiring");
        });
        thumbs.stopped();
        let mut started = false;
        thumbs.advance(geometry, 100, &[(0, 0)], || {
            started = true;
            Err(io::Error::other("test decoder unavailable"))
        });
        assert!(started);
    }

    #[test]
    fn scrubbing_supersedes_a_tile_and_reuses_the_strip_worker() {
        use mdcap_mux::movie::Movie;
        use std::{
            sync::{Arc, mpsc},
            time::Duration,
        };

        let (send, replies) = mpsc::channel();
        let mut thumbs = Thumbs::default();
        let geometry = ((300., 44.), 16. / 9., 1.);
        let keys = [(0, 0)];
        thumbs.advance(geometry, 100, &keys, || {
            Worker::start(
                Default::default(),
                Arc::new(Movie { tracks: vec![] }),
                move |reply| {
                    send.send(reply).unwrap();
                },
            )
        });
        let old = replies.recv_timeout(Duration::from_secs(5)).unwrap();
        thumbs.suspend();
        assert!(!thumbs.receive(old));
        thumbs.advance(geometry, 100, &keys, || {
            panic!("strip worker should be reused")
        });
        assert!(thumbs.in_flight);
        assert!(!thumbs.retiring);
        let new = replies.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(thumbs.worker.as_ref().unwrap().is_current(&new));
    }

    #[test]
    fn tile_times_are_the_middles_of_equal_parts() {
        assert_eq!(tile_time(0, 4, 800), 100);
        assert_eq!(tile_time(3, 4, 800), 700);
        assert_eq!(tile_time(0, 1, 1000), 500);
    }
}
