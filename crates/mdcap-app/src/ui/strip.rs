//! The timeline's strip of frames. A second preview worker decodes one small picture per
//! tile, one at a time, off the window thread. A reply asks for the next tile, so nothing is
//! polled or timed: the strip fills while pictures keep arriving and then sits still. Tiles
//! are cached until the layout (tile count or size) changes.

use super::playback::{Action, Reply, Worker};
use mdshared_text::bitmap::Bitmap;
use std::io;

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

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    count: usize,
    bounds: (u32, u32),
}

#[derive(Default)]
pub(super) struct Thumbs {
    worker: Option<Worker>,
    failed: bool,
    layout: Option<Layout>,
    tiles: Vec<Option<Bitmap>>,
    next: usize,
}

impl Thumbs {
    pub fn tiles(&self) -> &[Option<Bitmap>] {
        &self.tiles
    }

    /// Lays the strip out for `width`. A new layout starts the tiles again from the left;
    /// `start` makes the worker the first time one is needed.
    pub fn layout(
        &mut self,
        width: f32,
        aspect: f32,
        scale: f32,
        duration: i64,
        start: impl FnOnce() -> io::Result<Worker>,
    ) {
        if self.failed || duration <= 0 || width < 1. {
            return;
        }
        let (count, bounds) = tile_layout(width, aspect, scale);
        let layout = Layout { count, bounds };
        if self.layout == Some(layout) {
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
        self.layout = Some(layout);
        self.tiles = vec![None; count];
        self.next = 0;
        self.request(duration);
    }

    fn request(&self, duration: i64) {
        if let (Some(worker), Some(layout)) = (&self.worker, self.layout)
            && self.next < layout.count
        {
            worker.request(
                Action::Seek(tile_time(self.next, layout.count, duration)),
                layout.bounds,
            );
        }
    }

    /// A tile arrived. Whether the strip changed and wants drawing.
    pub fn receive(&mut self, reply: Reply, duration: i64) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        if !worker.is_current(&reply) {
            return false;
        }
        let drawn = match reply.result {
            Ok(Some(frame)) => {
                if let Some(slot) = self.tiles.get_mut(self.next) {
                    *slot = Some(frame.picture.clone());
                }
                true
            }
            Ok(None) => false,
            // A strip that cannot be made stays blank; playback reports its own problems.
            Err(_) => {
                self.failed = true;
                return false;
            }
        };
        self.next += 1;
        self.request(duration);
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
    fn tile_times_are_the_middles_of_equal_parts() {
        assert_eq!(tile_time(0, 4, 800), 100);
        assert_eq!(tile_time(3, 4, 800), 700);
        assert_eq!(tile_time(0, 1, 1000), 500);
    }
}
