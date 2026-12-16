use mdcap_model::geom::Rect;

use super::{Element, geometry::area, worker::Attempt};
use crate::{
    Capture, Clock, FrozenPixels,
    desktop::{WeakFrozenPixels, check_input_desktop, display_bounds},
};

const MAX_SAMPLE_PIXELS: i64 = 16 * 1024 * 1024;

/// Compares the frozen GDI copy with a fresh GDI copy taken after a window was walked.
///
/// Both copies come from the same `BitBlt` path, and on an SDR display the frozen copy is
/// the picture the overlay shows. A control whose pixels are no longer the frozen ones
/// was not there, or not like that, when the picture was taken.
pub(super) struct Verification {
    clock: Clock,
    frozen: WeakFrozenPixels,
    displays: Vec<Rect>,
}

impl Verification {
    pub fn new(clock: Clock, frozen: &FrozenPixels, mut displays: Vec<Rect>) -> Self {
        sort_layout(&mut displays);
        Self {
            clock,
            frozen: frozen.downgrade(),
            displays,
        }
    }

    pub fn validate(
        &self,
        visible: &[Rect],
        elements: Vec<Element>,
        attempt: &Attempt,
        still_offered: impl Fn() -> bool,
    ) -> Option<Vec<Element>> {
        attempt.time_left()?;
        if elements.is_empty() || !still_offered() {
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
        let frozen = self.frozen.upgrade()?;
        if !frozen.comparable() || frozen.bounds().intersect(grab) != Some(grab) {
            return None;
        }
        let current = Capture::take_rect(self.clock, grab).ok()?;
        current.flush(self.clock).ok()?;
        if !still_offered() {
            return None;
        }
        filter(
            Image::new(frozen.bounds(), frozen.as_ref())?,
            Image::new(grab, current.pixels())?,
            &elements,
            keep_going,
        )
    }
}

fn sort_layout(displays: &mut [Rect]) {
    displays.sort_unstable_by_key(|rect| (rect.x, rect.y, rect.w, rect.h));
}

struct Image<'a> {
    bounds: Rect,
    pixels: &'a [u32],
}

impl<'a> Image<'a> {
    fn new(bounds: Rect, pixels: &'a [u32]) -> Option<Self> {
        (!bounds.is_empty() && usize::try_from(area(bounds)).ok()? == pixels.len())
            .then_some(Self { bounds, pixels })
    }

    fn rows(&self, rect: Rect) -> Option<impl Iterator<Item = &[u32]>> {
        if self.bounds.intersect(rect) != Some(rect) {
            return None;
        }
        let x = (rect.x - self.bounds.x) as usize;
        let y = (rect.y - self.bounds.y) as usize;
        Some(
            self.pixels
                .chunks_exact(self.bounds.w as usize)
                .skip(y)
                .take(rect.h as usize)
                .map(move |row| &row[x..x + rect.w as usize]),
        )
    }
}

/// Keeps the controls all of whose pieces are unchanged. `None` when stopped.
fn filter(
    before: Image<'_>,
    after: Image<'_>,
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
                Image::new(old, &before).unwrap(),
                Image::new(new, pixels).unwrap(),
                &[stable, first_piece, second_piece, outside],
                || true,
            )
            .unwrap()
        };
        assert_eq!(compare(&after), [stable, first_piece, second_piece]);
        after[5] ^= 1 << 16;
        assert_eq!(compare(&after), [stable]);
        assert!(Image::new(new, &after[..5]).is_none());
        assert!(
            filter(
                Image::new(old, &before).unwrap(),
                Image::new(new, &after).unwrap(),
                &[stable],
                || false,
            )
            .is_none()
        );
    }
}
