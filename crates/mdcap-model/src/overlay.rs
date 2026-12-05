//! Geometry and state for the screenshot overlay.

use crate::geom::{Pt, Rect};

/// An 11-by-11 patch centered at the pointer, in row order.
pub const LOUPE_SIDE: usize = 11;

/// Reads the loupe patch across display boundaries, using zero for pixels in gaps.
pub fn loupe_pixels(
    pointer: Pt,
    mut sample: impl FnMut(Pt) -> Option<u32>,
) -> [u32; LOUPE_SIDE * LOUPE_SIDE] {
    std::array::from_fn(|i| {
        let offset = |n: usize| n as i32 - LOUPE_SIDE as i32 / 2;
        sample(Pt::new(
            pointer.x.saturating_add(offset(i % LOUPE_SIDE)),
            pointer.y.saturating_add(offset(i / LOUPE_SIDE)),
        ))
        .unwrap_or(0)
    })
}

/// Physical corner geometry for a composed window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rounded {
    /// The window's unclipped frame.
    pub frame: Rect,
    /// The physical-pixel radius.
    pub radius: i32,
}

impl Rounded {
    /// Returns a DPI-scaled Win11 silhouette, treating frames fitted to work-area edges as snapped.
    pub fn window(frame: Rect, work: Option<Rect>, dpi: u32, logical_radius: i32) -> Option<Self> {
        if frame.is_empty() || logical_radius <= 0 {
            return None;
        }
        if work.is_some_and(|work| {
            let touches = |a: i32, b: i32| a.abs_diff(b) <= 1;
            let top = touches(frame.y, work.y);
            let bottom = touches(frame.bottom(), work.bottom());
            let left = touches(frame.x, work.x);
            let right = touches(frame.right(), work.right());
            [top, bottom, left, right]
                .into_iter()
                .filter(|&near| near)
                .count()
                >= 2
        }) {
            return None;
        }
        let dpi = if dpi == 0 { 96 } else { dpi.min(768) };
        let radius = (i64::from(logical_radius) * i64::from(dpi) + 48) / 96;
        let radius = radius.min(i64::from(frame.w.min(frame.h) / 2)) as i32;
        (radius != 0).then_some(Self { frame, radius })
    }

    /// Returns pixel coverage using four samples on each axis at a rounded edge.
    pub fn alpha(self, pixel: Pt) -> u8 {
        if !self.frame.contains(pixel) {
            return 0;
        }
        let radius = self.radius.clamp(0, self.frame.w.min(self.frame.h) / 2);
        let x = (pixel.x - self.frame.x).min(self.frame.right() - 1 - pixel.x);
        let y = (pixel.y - self.frame.y).min(self.frame.bottom() - 1 - pixel.y);
        if x >= radius || y >= radius {
            return 255;
        }
        let distance =
            |offset: i32, sample: i32| i64::from(radius - offset) * 8 - 2 * i64::from(sample) - 1;
        let hit = (0..4)
            .flat_map(|a| (0..4).map(move |b| (distance(x, a), distance(y, b))))
            .filter(|(dx, dy)| dx * dx + dy * dy <= (i64::from(radius) * 8).pow(2))
            .count();
        ((hit * 255 + 8) / 16) as u8
    }

    /// Applies the corner silhouette to a straight RGBA crop.
    pub fn apply(self, crop: Rect, rgba: &mut [u8]) {
        if crop.is_empty() {
            return;
        }
        for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let point = Pt::new(
                crop.x + (i % crop.w as usize) as i32,
                crop.y + (i / crop.w as usize) as i32,
            );
            let alpha = self.alpha(point);
            pixel[3] = ((u16::from(pixel[3]) * u16::from(alpha) + 127) / 255) as u8;
            if pixel[3] == 0 {
                pixel.fill(0);
            }
        }
    }
}

/// The identity, bounds and effective scale of a screen in the current layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionDisplay {
    /// A stable monitor identifier, or zero if unavailable.
    pub id: u64,
    /// Bounds in physical pixels.
    pub bounds: Rect,
    /// Effective DPI used to translate physical and logical coordinates.
    pub dpi: u32,
}

impl RegionDisplay {
    /// Encodes the piece of a selection on this monitor with its coordinate system.
    pub fn record_piece(self, selection: Rect) -> Option<String> {
        let part = self.bounds.intersect(selection)?;
        Some(format!(
            "selection_piece={:016x},{},{},{},{},{},{},{}",
            self.id, self.dpi, self.bounds.x, self.bounds.y, part.x, part.y, part.w, part.h
        ))
    }
}

/// Display pieces within the rectangular output canvas of a repeated selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepeatRegion {
    /// Pixel-bearing rectangles. The rest of the canvas is transparent.
    pub pieces: Vec<Rect>,
    /// The smallest canvas containing the pieces.
    pub bounds: Rect,
}

/// Repeats the most recent valid selection against the actual displays and current scale.
pub fn last_region(
    state: &crate::journal::Replayed,
    displays: &[RegionDisplay],
) -> Option<RepeatRegion> {
    use crate::journal::CaptureKind;
    let (rect, extras) = state
        .captures
        .iter()
        .filter(|c| c.used && c.kind == CaptureKind::Screenshot)
        .find_map(|c| {
            let text = c
                .extras
                .used
                .iter()
                .find_map(|s| s.strip_prefix("selection="))?;
            Some((parse_region_rect(&mut text.split(','))?, &c.extras.used))
        })?;
    let pieces = extras
        .iter()
        .filter_map(|line| line.strip_prefix("selection_piece="));
    let mut selected = Vec::new();
    if pieces.clone().next().is_some() {
        for (id, dpi, origin, part) in pieces.filter_map(|line| {
            let mut fields = line.split(',');
            let (id, dpi, origin) = parse_region_display(&mut fields)?;
            Some((id, dpi, origin, parse_region_rect(&mut fields)?))
        }) {
            if id == 0 {
                selected.extend(displays.iter().filter_map(|d| d.bounds.intersect(part)));
            } else if let Some(display) = displays.iter().find(|d| d.id == id)
                && let Some(part) = display
                    .bounds
                    .intersect(remap_piece(part, dpi, origin, *display))
            {
                selected.push(part);
            }
        }
    } else {
        // Older records have just a canvas and sometimes one display anchor.
        let mut rect = rect;
        if let Some((id, dpi, origin)) = extras.iter().find_map(|line| {
            let mut fields = line.strip_prefix("selection_display=")?.split(',');
            let anchor = parse_region_display(&mut fields)?;
            fields.next().is_none().then_some(anchor)
        }) && let Some(display) = displays.iter().find(|d| id != 0 && d.id == id)
        {
            rect = remap_piece(rect, dpi, origin, *display);
        }
        selected.extend(displays.iter().filter_map(|d| d.bounds.intersect(rect)));
    }
    let bounds = selected.iter().copied().reduce(Rect::union)?;
    Some(RepeatRegion {
        pieces: selected,
        bounds,
    })
}

fn parse_region_display<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Option<(u64, u32, Pt)> {
    Some((
        u64::from_str_radix(fields.next()?, 16).ok()?,
        fields.next()?.parse().ok()?,
        Pt::new(fields.next()?.parse().ok()?, fields.next()?.parse().ok()?),
    ))
}

fn parse_region_rect<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Option<Rect> {
    let [x, y, w, h] = [(); 4].map(|()| fields.next().and_then(|v| v.parse::<i32>().ok()));
    let (x, y, w, h) = (x?, y?, w?, h?);
    x.checked_add(w)?;
    y.checked_add(h)?;
    (w > 0 && h > 0 && fields.next().is_none()).then_some(Rect::new(x, y, w, h))
}

fn remap_piece(part: Rect, old_dpi: u32, origin: Pt, display: RegionDisplay) -> Rect {
    if old_dpi == 0 || display.dpi == 0 {
        return part;
    }
    let scale = |value: i32, old: i32, new: i32| {
        let offset =
            (f64::from(value) - f64::from(old)) * f64::from(display.dpi) / f64::from(old_dpi);
        new.saturating_add(offset.round() as i32)
    };
    Rect::from_points(
        Pt::new(
            scale(part.x, origin.x, display.bounds.x),
            scale(part.y, origin.y, display.bounds.y),
        ),
        Pt::new(
            scale(part.right(), origin.x, display.bounds.x),
            scale(part.bottom(), origin.y, display.bounds.y),
        ),
    )
}

/// What a pointer gesture on the quiet thumbnail requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbnailAction {
    /// Open this capture in the editor.
    Edit,
    /// Offer its exported file for dragging.
    Drag,
}

/// Separates a click from a drag with a physical-pixel movement threshold.
#[derive(Default)]
pub struct ThumbnailGesture(Option<Pt>);

impl ThumbnailGesture {
    /// Starts tracking a press inside the thumbnail.
    pub fn down(&mut self, bounds: Rect, at: Pt) {
        self.0 = bounds.contains(at).then_some(at);
    }

    /// Recognizes a drag once and only while the button is held.
    pub fn moved(&mut self, at: Pt, held: bool) -> Option<ThumbnailAction> {
        if !held {
            self.0 = None;
        }
        let start = self.0?;
        if start.x.abs_diff(at.x).max(start.y.abs_diff(at.y)) >= 5 {
            self.0 = None;
            Some(ThumbnailAction::Drag)
        } else {
            None
        }
    }

    /// Recognizes an in-bounds release after a press that did not turn into a drag.
    pub fn up(&mut self, bounds: Rect, at: Pt) -> Option<ThumbnailAction> {
        self.0
            .take()
            .filter(|_| bounds.contains(at))
            .map(|_| ThumbnailAction::Edit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_distinguishes_click_drag_and_release_outside() {
        let bounds = Rect::new(-30, -20, 160, 90);
        let p = Pt::new(-20, -10);
        let mut gesture = ThumbnailGesture::default();
        gesture.down(bounds, p);
        assert_eq!(gesture.moved(Pt::new(-18, -8), true), None);
        assert_eq!(gesture.up(bounds, p), Some(ThumbnailAction::Edit));
        gesture.down(bounds, p);
        assert_eq!(
            gesture.moved(Pt::new(-14, -10), true),
            Some(ThumbnailAction::Drag)
        );
        assert_eq!(gesture.up(bounds, p), None);
        gesture.down(bounds, p);
        assert_eq!(gesture.up(bounds, Pt::new(-40, 0)), None);
    }

    #[test]
    fn loupe_preserves_device_pixels_and_uses_black_for_missing_samples() {
        let patch = loupe_pixels(Pt::new(-1, 4), |p| (p.x < 0).then_some(p.y as u32));
        assert_eq!(patch[60], 4);
        assert_eq!(patch[61], 0);
        assert_eq!(patch[115], 9);
    }

    #[test]
    fn rounded_crop_clears_corners_and_respects_clipping_and_alpha() {
        let frame = Rect::new(-10, 0, 20, 20);
        let round = Rounded { frame, radius: 8 };
        assert_eq!(round.alpha(Pt::new(-10, 0)), 0);
        assert!((1..255).contains(&round.alpha(Pt::new(-8, 1))));
        assert_eq!(round.alpha(Pt::new(0, 0)), 255);
        let mut rgba = [128; 8];
        round.apply(Rect::new(-10, 0, 2, 1), &mut rgba);
        assert_eq!(rgba, [0; 8]);
    }

    #[test]
    fn window_corner_radius_scales_with_dpi_and_leaves_snapped_frames_square() {
        let work = Rect::new(-1000, 0, 1000, 660);
        let free = Rect::new(-970, 40, 450, 500);
        assert_eq!(
            Rounded::window(free, Some(work), 144, 8).unwrap().radius,
            12
        );
        assert_eq!(Rounded::window(free, Some(work), 0, 4).unwrap().radius, 4);
        let half = Rect::new(-1000, 0, 500, 660);
        assert_eq!(Rounded::window(half, Some(work), 144, 8), None);
        assert_eq!(Rounded::window(free, Some(work), 96, 0), None);
    }

    #[test]
    fn last_region_skips_unused_and_invalid_entries_and_clips_to_the_current_desktop() {
        use crate::{
            ids::CaptureId,
            journal::{Capture, CaptureKind, Replayed},
        };
        let entry = |id, used, region: &str| {
            let mut c = Capture::new(CaptureId::new(id, 0), id, CaptureKind::Screenshot);
            c.used = used;
            c.extras.used.push(format!("selection={region}"));
            c
        };
        let state = Replayed {
            captures: vec![
                entry(3, false, "1,1,4,4"),
                entry(2, true, "invalid"),
                entry(1, true, "-5,0,10,10"),
            ],
            ..Default::default()
        };
        assert_eq!(
            last_region(
                &state,
                &[RegionDisplay {
                    id: 1,
                    bounds: Rect::new(0, 0, 10, 10),
                    dpi: 96
                }]
            )
            .map(|region| region.bounds),
            Some(Rect::new(0, 0, 5, 10))
        );
    }

    #[test]
    fn last_region_clips_display_gaps_and_maps_the_saved_display_scale() {
        use crate::{
            ids::CaptureId,
            journal::{Capture, CaptureKind, Replayed},
        };
        let mut capture = Capture::new(CaptureId::new(1, 0), 1, CaptureKind::Screenshot);
        capture.used = true;
        capture.extras.used = vec!["selection=120,120,80,40".into()];
        let left = RegionDisplay {
            id: 1,
            bounds: Rect::new(0, 0, 100, 300),
            dpi: 96,
        };
        let right = RegionDisplay {
            id: 2,
            bounds: Rect::new(180, 180, 200, 400),
            dpi: 144,
        };
        let mut state = Replayed {
            captures: vec![capture],
            ..Default::default()
        };
        assert_eq!(last_region(&state, &[left, right]), None);
        state.captures[0]
            .extras
            .used
            .push("selection_display=0000000000000002,96,100,100".into());
        assert_eq!(
            last_region(&state, &[left, right]).map(|region| region.bounds),
            Some(Rect::new(210, 210, 120, 60))
        );
        assert_eq!(
            last_region(&state, &[right]).map(|region| region.bounds),
            Some(Rect::new(210, 210, 120, 60))
        );
    }

    #[test]
    fn last_region_scales_each_monitor_piece_without_filling_between_them() {
        use crate::{
            ids::CaptureId,
            journal::{Capture, CaptureKind, Replayed},
        };
        let before = [
            RegionDisplay {
                id: 1,
                bounds: Rect::new(-100, 0, 100, 100),
                dpi: 100,
            },
            RegionDisplay {
                id: 2,
                bounds: Rect::new(0, 50, 100, 100),
                dpi: 100,
            },
        ];
        let selection = Rect::new(-50, 25, 100, 50);
        let mut capture = Capture::new(CaptureId::new(1, 0), 1, CaptureKind::Screenshot);
        capture.used = true;
        capture.extras.used.push("selection=-50,25,100,50".into());
        capture
            .extras
            .used
            .extend(before.iter().filter_map(|d| d.record_piece(selection)));
        let state = Replayed {
            captures: vec![capture],
            ..Default::default()
        };
        let left = RegionDisplay {
            id: 1,
            bounds: Rect::new(-200, 0, 200, 200),
            dpi: 200,
        };
        // Expanded onto the space above the old position of its captured piece.
        let right = RegionDisplay {
            id: 2,
            bounds: Rect::new(0, 0, 100, 100),
            dpi: 80,
        };
        let extra = RegionDisplay {
            id: 3,
            bounds: Rect::new(0, 100, 100, 100),
            dpi: 96,
        };
        let a = Rect::new(-100, 50, 100, 100);
        let b = Rect::new(0, 0, 40, 20);
        assert_eq!(
            last_region(&state, &[left, right, extra]),
            Some(RepeatRegion {
                pieces: vec![a, b],
                bounds: a.union(b)
            })
        );
        assert_eq!(
            last_region(&state, &[left, extra]),
            Some(RepeatRegion {
                pieces: vec![a],
                bounds: a
            })
        );
        assert_eq!(last_region(&state, &[extra]), None);
    }
}
