use mdcap_model::geom::Rect;

use super::{Element, Reference, geometry::area, worker::Attempt};
use crate::{
    Capture, Clock, LiveSample, LiveSampler,
    desktop::{WeakFrozenPixels, check_input_desktop, display_bounds},
    live::LiveCrop,
};
use std::sync::{Arc, Weak};

const MAX_SAMPLE_PIXELS: i64 = 16 * 1024 * 1024;

pub(super) struct Verification {
    clock: Clock,
    frozen: FrozenReference,
    displays: Vec<Rect>,
}

enum FrozenReference {
    Gdi(WeakFrozenPixels),
    Live(Weak<LiveSample>, LiveSampler),
}

impl Verification {
    pub fn new(clock: Clock, frozen: &Reference, mut displays: Vec<Rect>) -> Self {
        sort_layout(&mut displays);
        Self {
            clock,
            frozen: match frozen {
                Reference::Gdi(pixels) => FrozenReference::Gdi(pixels.downgrade()),
                Reference::Live(sample, sampler) => {
                    FrozenReference::Live(Arc::downgrade(sample), sampler.clone())
                }
            },
            displays,
        }
    }

    pub fn validate(
        &self,
        visible: &[Rect],
        elements: Vec<Element>,
        attempt: &Attempt,
        frame_is_current: impl Fn() -> bool,
    ) -> Option<Vec<Element>> {
        attempt.time_left()?;
        let after_walk = self.clock.hundred_ns(0, self.clock.now()) as i64;
        if elements.is_empty() || !frame_is_current() {
            return None;
        }
        let grab = visible.iter().copied().reduce(Rect::union)?;
        if area(grab) > MAX_SAMPLE_PIXELS {
            return None;
        }
        check_input_desktop().ok()?;
        let mut current_layout = display_bounds().ok()?;
        sort_layout(&mut current_layout);
        if current_layout != self.displays {
            return None;
        }
        attempt.time_left()?;
        let keep_going = || attempt.time_left().is_some();
        match &self.frozen {
            FrozenReference::Gdi(frozen) => {
                let frozen = frozen.upgrade()?;
                if !frozen.comparable() || frozen.bounds().intersect(grab) != Some(grab) {
                    return None;
                }
                let current = Capture::take_rect(self.clock, grab).ok()?;
                current.flush(self.clock).ok()?;
                if !frame_is_current() {
                    return None;
                }
                filter(
                    Image::new(frozen.bounds(), frozen.as_ref(), 1)?,
                    Image::new(grab, current.pixels(), 1)?,
                    &elements,
                    keep_going,
                )
            }
            FrozenReference::Live(frozen, sampler) => {
                let frozen = frozen.upgrade()?;
                let crops = sampler.recapture(
                    grab,
                    after_walk,
                    attempt.deadline(),
                    attempt.cancellation(),
                )?;
                if !frame_is_current() {
                    return None;
                }
                accept_groups(&elements, keep_going, |rect| {
                    live_matches(&frozen, &crops, rect, keep_going)
                })
            }
        }
    }
}

fn sort_layout(displays: &mut [Rect]) {
    displays.sort_unstable_by_key(|rect| (rect.x, rect.y, rect.w, rect.h));
}

struct Image<'a, T> {
    bounds: Rect,
    pixels: &'a [T],
    channels: usize,
}

impl<'a, T> Image<'a, T> {
    fn new(bounds: Rect, pixels: &'a [T], channels: usize) -> Option<Self> {
        (!bounds.is_empty()
            && usize::try_from(area(bounds)).ok()?.checked_mul(channels)? == pixels.len())
        .then_some(Self {
            bounds,
            pixels,
            channels,
        })
    }

    fn rows(&self, rect: Rect) -> Option<impl Iterator<Item = &[T]>> {
        if self.bounds.intersect(rect) != Some(rect) {
            return None;
        }
        let x = (rect.x - self.bounds.x) as usize * self.channels;
        let y = (rect.y - self.bounds.y) as usize;
        Some(
            self.pixels
                .chunks_exact(self.bounds.w as usize * self.channels)
                .skip(y)
                .take(rect.h as usize)
                .map(move |row| &row[x..x + rect.w as usize * self.channels]),
        )
    }
}

fn filter(
    before: Image<'_, u32>,
    after: Image<'_, u32>,
    elements: &[Element],
    keep_going: impl Fn() -> bool,
) -> Option<Vec<Element>> {
    let matches = |rect| {
        let (Some(before), Some(after)) = (before.rows(rect), after.rows(rect)) else {
            return false;
        };
        before.zip(after).all(|(a, b)| {
            keep_going() && a.iter().zip(b).all(|(a, b)| ((a ^ b) & 0x00ff_ffff) == 0)
        })
    };
    accept_groups(elements, &keep_going, matches)
}

fn accept_groups(
    elements: &[Element],
    keep_going: impl Fn() -> bool,
    matches: impl Fn(Rect) -> bool,
) -> Option<Vec<Element>> {
    let mut accepted = Vec::new();
    for group in elements.chunk_by(|a, b| a.group == b.group) {
        if !keep_going() {
            return None;
        }
        if group.iter().all(|element| matches(element.rect)) {
            accepted.extend_from_slice(group);
        }
    }
    keep_going().then_some(accepted)
}

fn live_matches(
    frozen: &LiveSample,
    crops: &[LiveCrop],
    rect: Rect,
    keep_going: impl Fn() -> bool,
) -> bool {
    let compare = || {
        let mut covered = Vec::new();
        for crop in crops {
            let Some(piece) = crop.bounds.intersect(rect) else {
                continue;
            };
            if covered
                .iter()
                .any(|&prior| piece.intersect(prior).is_some())
            {
                return None;
            }
            let frame = frozen
                .frames
                .iter()
                .find(|frame| frame.bounds == crop.display)?;
            if frame.hdr != crop.hdr || frame.white.to_bits() != crop.white.to_bits() {
                return None;
            }
            let before = Image::new(frame.bounds, &frame.rgba, 4)?;
            let after = Image::new(crop.bounds, &crop.rgba, 4)?;
            if !before
                .rows(piece)?
                .zip(after.rows(piece)?)
                .all(|(a, b)| keep_going() && a == b)
            {
                return None;
            }
            covered.push(piece);
        }
        (covered.into_iter().map(area).sum::<i64>() == area(rect)).then_some(())
    };
    compare().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(rect: Rect, group: usize) -> Element {
        Element {
            rect,
            group,
            bounds: rect,
            depth: 1,
        }
    }

    #[test]
    fn wgc_comparison_covers_every_display_and_rejects_a_single_changed_half_float() {
        let left = Rect::new(-2, -1, 2, 2);
        let right = Rect::new(0, -1, 2, 2);
        let sample = LiveSample {
            frames: vec![
                crate::LiveFrame::from_float(left, vec![0x3c00; 16], 1.0, true),
                crate::LiveFrame::from_float(right, vec![0x4000; 16], 2.0, true),
            ],
            windows: Vec::new(),
        };
        let rect = Rect::new(-1, -1, 2, 2);
        let mut crops = [
            LiveCrop {
                display: left,
                bounds: Rect::new(-1, -1, 1, 2),
                rgba: vec![0x3c00; 8],
                white: 1.0,
                hdr: true,
            },
            LiveCrop {
                display: right,
                bounds: Rect::new(0, -1, 1, 2),
                rgba: vec![0x4000; 8],
                white: 2.0,
                hdr: true,
            },
        ];
        assert!(live_matches(&sample, &crops, rect, || true));
        assert!(!live_matches(&sample, &crops[..1], rect, || true));
        crops[1].rgba[0] ^= 1;
        assert!(!live_matches(&sample, &crops, rect, || true));
        crops[1].rgba[0] ^= 1;
        crops[1].white = 1.0;
        assert!(!live_matches(&sample, &crops, rect, || true));
    }
    #[test]
    fn xrgb_is_compared_exactly_at_desktop_offsets_and_mismatches_drop_the_control() {
        let old = Rect::new(-5, 8, 5, 3);
        let new = Rect::new(-4, 9, 3, 2);
        let before: Vec<u32> = (0..15).collect();
        let mut after = [6, 7, 8, 11, 12, 13].map(|rgb| 0xff00_0000 | rgb);
        let stable = element(Rect::new(-4, 9, 1, 2), 0);
        let first_piece = element(Rect::new(-3, 9, 1, 1), 1);
        let second_piece = element(Rect::new(-2, 10, 1, 1), 1);
        let outside = element(Rect::new(-5, 9, 2, 1), 2);
        let compare = |pixels: &[u32]| {
            filter(
                Image::new(old, &before, 1).unwrap(),
                Image::new(new, pixels, 1).unwrap(),
                &[stable, first_piece, second_piece, outside],
                || true,
            )
            .unwrap()
        };
        assert_eq!(compare(&after), [stable, first_piece, second_piece]);
        after[5] ^= 1 << 16;
        assert_eq!(compare(&after), [stable]);
        assert!(Image::new(new, &after[..5], 1).is_none());
    }
}
