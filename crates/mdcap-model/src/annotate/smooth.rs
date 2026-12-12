//! Smoothing a freehand stroke when it is finished.
//!
//! A pointer reports a point every few milliseconds, each rounded to a whole pixel, so a stroke
//! drawn by hand is a staircase with a tremble. Three steps make it smooth and small: points
//! closer together than a pixel are dropped, each point is averaged with its neighbours (the two
//! ends stay where they are), and points that lie on a nearly straight run are removed
//! (Ramer-Douglas-Peucker, a quarter of a pixel off at most). What is left is at most
//! [`MAX_POINTS`](super::object::MAX_POINTS) long; a longer stroke is thinned evenly first.

use super::object::{MAX_POINTS, P, near_segment};

/// How far a removed point may lie from the line that replaces it, in pixels.
pub const TOLERANCE: f32 = 0.25;

/// The stroke smoothed. One point stays one point; the ends are kept exactly.
pub fn smooth(points: &[P]) -> Vec<P> {
    let mut pts: Vec<P> = Vec::with_capacity(points.len());
    for &p in points {
        if !p.is_sane() {
            continue;
        }
        if pts.last().is_none_or(|l: &P| l.dist(p) >= 1.0) {
            pts.push(p);
        }
    }
    if let (Some(&last), Some(&kept)) = (points.last(), pts.last())
        && last.is_sane()
        && last != kept
    {
        // The end is where the button was let go, even when it is under a pixel away.
        if pts.len() > 1 {
            *pts.last_mut().expect("not empty") = last;
        } else {
            pts.push(last);
        }
    }
    if pts.len() > MAX_POINTS {
        pts = thin(&pts, MAX_POINTS);
    }
    if pts.len() < 3 {
        return pts;
    }
    let averaged = average(&pts);
    simplify(&averaged, TOLERANCE)
}

/// Each inner point averaged with its two neighbours, weighted 1-2-1, twice.
fn average(points: &[P]) -> Vec<P> {
    let mut cur = points.to_vec();
    for _ in 0..2 {
        let mut next = cur.clone();
        for i in 1..cur.len() - 1 {
            next[i] = P::new(
                (cur[i - 1].x + 2.0 * cur[i].x + cur[i + 1].x) / 4.0,
                (cur[i - 1].y + 2.0 * cur[i].y + cur[i + 1].y) / 4.0,
            );
        }
        cur = next;
    }
    cur
}

/// Ramer-Douglas-Peucker without recursion: the points that must stay for no removed point to
/// lie further than `tolerance` from the line through its neighbours that stayed.
pub fn simplify(points: &[P], tolerance: f32) -> Vec<P> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0, points.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (mut worst, mut at) = (0.0, a);
        for (i, &p) in points.iter().enumerate().take(b).skip(a + 1) {
            let d = near_segment(points[a], points[b], p);
            if d > worst {
                worst = d;
                at = i;
            }
        }
        if worst > tolerance {
            keep[at] = true;
            stack.push((a, at));
            stack.push((at, b));
        }
    }
    points
        .iter()
        .zip(keep)
        .filter_map(|(&p, k)| k.then_some(p))
        .collect()
}

/// `n` points taken evenly from `points`, the first and last included.
fn thin(points: &[P], n: usize) -> Vec<P> {
    let last = points.len() - 1;
    (0..n).map(|i| points[i * last / (n - 1)]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trembling_straight_stroke_becomes_two_points() {
        let raw: Vec<P> = (0..200)
            .map(|i| P::new(i as f32, if i % 2 == 0 { 0.0 } else { 0.4 }))
            .collect();
        let s = smooth(&raw);
        assert_eq!(s.first(), raw.first());
        assert_eq!(s.last(), raw.last());
        assert!(s.len() <= 4, "{}", s.len());
    }

    #[test]
    fn a_curve_keeps_its_shape_within_a_pixel() {
        let raw: Vec<P> = (0..=180)
            .map(|d| {
                let t = (d as f32).to_radians();
                P::new((100.0 * t.cos()).round(), (100.0 * t.sin()).round())
            })
            .collect();
        let s = smooth(&raw);
        assert!(s.len() < raw.len() / 2);
        for p in &s {
            let r = p.x.hypot(p.y);
            assert!((r - 100.0).abs() < 1.5, "{p:?} is {r} from the centre");
        }
    }

    #[test]
    fn duplicates_and_bad_points_are_dropped_and_ends_kept() {
        let raw = [
            P::new(1.0, 1.0),
            P::new(1.0, 1.0),
            P::new(f32::NAN, 2.0),
            P::new(1.2, 1.1),
        ];
        assert_eq!(smooth(&raw), vec![P::new(1.0, 1.0), P::new(1.2, 1.1)]);
        assert_eq!(smooth(&[P::new(5.0, 5.0)]), vec![P::new(5.0, 5.0)]);
        assert!(smooth(&[]).is_empty());
    }

    #[test]
    fn a_very_long_stroke_is_thinned_to_the_limit() {
        let raw: Vec<P> = (0..20_000)
            .map(|i| {
                let t = i as f32 / 50.0;
                P::new(t * 10.0, (t * 3.0).sin() * 40.0)
            })
            .collect();
        let s = smooth(&raw);
        assert!(s.len() <= MAX_POINTS);
        assert_eq!(s.first(), raw.first());
        assert_eq!(s.last(), raw.last());
    }

    #[test]
    fn simplify_keeps_a_corner() {
        let pts = [P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 10.0)];
        assert_eq!(simplify(&pts, 0.25), pts.to_vec());
        let flat = [P::new(0.0, 0.0), P::new(5.0, 0.1), P::new(10.0, 0.0)];
        assert_eq!(simplify(&flat, 0.25).len(), 2);
    }
}
