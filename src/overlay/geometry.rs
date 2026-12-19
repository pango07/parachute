//! The geometry the Windows overlay draws with: marks as polylines, how much
//! of one the pen has drawn so far, where notes go, and which parts of the
//! window need repainting. Global coordinates with a top-left origin, unless
//! said otherwise. Pure, so it is tested on every platform.

use std::collections::HashMap;
use std::time::Duration;

use super::Mark;
use crate::ax::Rect;
use crate::svg::{P, Seg};

/// How far a control point sits along the tangent for a quarter circle.
const KAPPA: f64 = 0.552_284_75;
/// How far a flattened curve may stray from the true one, in pixels.
const TOLERANCE: f64 = 0.2;
/// The pulse: a quick squeeze, then back, as on a click.
const SQUEEZE: Duration = Duration::from_millis(80);
const RELEASE_AT: Duration = Duration::from_millis(120);
pub(super) const PULSE: Duration = Duration::from_millis(240);

/// A stroke made of straight pieces. A closed one ends where it began.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Line {
    pub points: Vec<P>,
    pub closed: bool,
}

/// What the pen draws for a mark, and where its note goes.
#[derive(Debug)]
pub(super) struct Outline {
    pub segs: Vec<Seg>,
    /// What a note sits beside.
    pub target: Rect,
    /// An arrow's tail and the way out of it, for its note.
    pub tail: Option<(P, P)>,
    /// Whether the agent's pointer rides along while it is drawn.
    pub traced: bool,
}

/// The pen's path for a mark: none for one that is only text. `scale`
/// turns the macOS look, in points, into pixels.
pub(super) fn outline(mark: &Mark, scale: f64) -> Outline {
    let shape = |segs, target| Outline { segs, target, tail: None, traced: true };
    match mark {
        Mark::Box(r) => {
            let r = inflate(*r, 6.0 * scale);
            shape(rounded_rect(r, (10.0 * scale).min(r.height / 2.0)), r)
        }
        Mark::Ellipse(r) => {
            let (w, h) = ((r.width * 1.25 + 24.0 * scale).max(44.0 * scale), (r.height * 1.35 + 24.0 * scale).max(44.0 * scale));
            let c = center(*r);
            shape(ellipse(c, w / 2.0, h / 2.0), Rect { x: c.0 - w / 2.0, y: c.1 - h / 2.0, width: w, height: h })
        }
        Mark::Underline(r) => {
            let y = r.y + r.height + 4.0 * scale;
            shape(vec![Seg::Move((r.x, y)), Seg::Line((r.x + r.width, y))], *r)
        }
        Mark::Highlight(r) => {
            // A broad stroke through the middle, like a marker.
            let r = inflate(*r, 2.0 * scale);
            let y = r.y + r.height / 2.0;
            shape(vec![Seg::Move((r.x, y)), Seg::Line((r.x + r.width, y))], r)
        }
        Mark::Arrow(from, to) => arrow((from.x, from.y), (to.x, to.y), scale),
        Mark::Curve(segs) => {
            let target = if segs.is_empty() {
                Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }
            } else {
                let (lo, hi) = crate::svg::bounds(segs);
                Rect { x: lo.0, y: lo.1, width: hi.0 - lo.0, height: hi.1 - lo.1 }
            };
            shape(segs.clone(), target)
        }
        Mark::Text { rect, .. } | Mark::Note(rect) => Outline { segs: Vec::new(), target: *rect, tail: None, traced: false },
    }
}

fn arrow(a: P, b: P, scale: f64) -> Outline {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    // A slight bow reads as drawn by hand.
    let c = ((a.0 + b.0) / 2.0 + dy * 0.15, (a.1 + b.1) / 2.0 - dx * 0.15);
    let toward_c = |p: P| (p.0 + (c.0 - p.0) * 2.0 / 3.0, p.1 + (c.1 - p.1) * 2.0 / 3.0);
    let mut segs = vec![Seg::Move(a), Seg::Cubic(toward_c(a), toward_c(b), b)];
    let angle = (b.1 - c.1).atan2(b.0 - c.0);
    for side in [-1.0, 1.0] {
        let wing = angle + std::f64::consts::PI - side * 0.5;
        segs.push(Seg::Move(b));
        segs.push(Seg::Line((b.0 + 18.0 * scale * wing.cos(), b.1 + 18.0 * scale * wing.sin())));
    }
    let len = dx.hypot(dy).max(1.0);
    let target = Rect { x: a.0.min(b.0), y: a.1.min(b.1), width: dx.abs().max(1.0), height: dy.abs().max(1.0) };
    Outline { segs, target, tail: Some((a, (-dx / len, -dy / len))), traced: false }
}

pub(super) fn rounded_rect(r: Rect, radius: f64) -> Vec<Seg> {
    let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.width, r.y + r.height);
    let k = radius * (1.0 - KAPPA);
    vec![
        Seg::Move((x0 + radius, y0)),
        Seg::Line((x1 - radius, y0)),
        Seg::Cubic((x1 - k, y0), (x1, y0 + k), (x1, y0 + radius)),
        Seg::Line((x1, y1 - radius)),
        Seg::Cubic((x1, y1 - k), (x1 - k, y1), (x1 - radius, y1)),
        Seg::Line((x0 + radius, y1)),
        Seg::Cubic((x0 + k, y1), (x0, y1 - k), (x0, y1 - radius)),
        Seg::Line((x0, y0 + radius)),
        Seg::Cubic((x0, y0 + k), (x0 + k, y0), (x0 + radius, y0)),
        Seg::Close,
    ]
}

/// From the right, over the top, as Core Graphics draws one on screen.
fn ellipse((cx, cy): P, rx: f64, ry: f64) -> Vec<Seg> {
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    vec![
        Seg::Move((cx + rx, cy)),
        Seg::Cubic((cx + rx, cy - ky), (cx + kx, cy - ry), (cx, cy - ry)),
        Seg::Cubic((cx - kx, cy - ry), (cx - rx, cy - ky), (cx - rx, cy)),
        Seg::Cubic((cx - rx, cy + ky), (cx - kx, cy + ry), (cx, cy + ry)),
        Seg::Cubic((cx + kx, cy + ry), (cx + rx, cy + ky), (cx + rx, cy)),
        Seg::Close,
    ]
}

/// The path as straight pieces, one line per subpath. Like SVG, it starts at
/// the origin and a close returns to where its subpath began.
pub(super) fn flatten(segs: &[Seg]) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut points = vec![(0.0, 0.0)];
    let mut at = (0.0, 0.0);
    let finish = |points: &mut Vec<P>, closed: bool, lines: &mut Vec<Line>, from: P| {
        let done = std::mem::replace(points, vec![from]);
        if done.len() > 1 {
            lines.push(Line { points: done, closed });
        }
    };
    for seg in segs {
        match *seg {
            Seg::Move(p) => {
                finish(&mut points, false, &mut lines, p);
                at = p;
            }
            Seg::Line(p) => {
                points.push(p);
                at = p;
            }
            Seg::Cubic(a, b, c) => {
                cubic([at, a, b, c], &mut points);
                at = c;
            }
            Seg::Close => {
                let start = points[0];
                if at != start {
                    points.push(start);
                }
                finish(&mut points, true, &mut lines, start);
                at = start;
            }
        }
    }
    finish(&mut points, false, &mut lines, at);
    lines
}

/// Appends a cubic's points after its start, close enough that no piece
/// strays more than `TOLERANCE` from the curve.
fn cubic([p0, p1, p2, p3]: [P; 4], out: &mut Vec<P>) {
    let bend = |a: P, b: P, c: P| (a.0 - 2.0 * b.0 + c.0).hypot(a.1 - 2.0 * b.1 + c.1);
    let pieces = ((0.75 * bend(p0, p1, p2).max(bend(p1, p2, p3)) / TOLERANCE).sqrt().ceil() as usize).clamp(1, 500);
    for i in 1..=pieces {
        let t = i as f64 / pieces as f64;
        let u = 1.0 - t;
        let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
        out.push((a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0, a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1));
    }
}

fn distance(a: P, b: P) -> f64 {
    (b.0 - a.0).hypot(b.1 - a.1)
}

pub(super) fn length(lines: &[Line]) -> f64 {
    lines.iter().flat_map(|l| l.points.windows(2)).map(|w| distance(w[0], w[1])).sum()
}

/// The first `fraction` of `lines` by length: what a pen moving at a steady
/// speed has drawn so far. Its last point is where the pen is.
pub(super) fn partial(lines: &[Line], fraction: f64) -> Vec<Line> {
    if fraction >= 1.0 {
        return lines.to_vec();
    }
    let mut left = length(lines) * fraction.max(0.0);
    let mut out = Vec::new();
    for line in lines {
        let Some(&first) = line.points.first() else { continue };
        let mut points = vec![first];
        for w in line.points.windows(2) {
            let d = distance(w[0], w[1]);
            if d >= left {
                let t = if d > 0.0 { left / d } else { 0.0 };
                points.push((w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t));
                out.push(Line { points, closed: false });
                return out;
            }
            left -= d;
            points.push(w[1]);
        }
        out.push(Line { points, closed: line.closed });
    }
    out
}

/// Where the pen is once `fraction` of `lines` is drawn.
pub(super) fn pen(lines: &[Line], fraction: f64) -> Option<P> {
    partial(lines, fraction).last()?.points.last().copied()
}

pub(super) fn bbox(lines: &[Line]) -> Option<Rect> {
    let mut points = lines.iter().flat_map(|l| l.points.iter().copied());
    let first = points.next()?;
    let (lo, hi) = points.fold((first, first), |(lo, hi), p| ((lo.0.min(p.0), lo.1.min(p.1)), (hi.0.max(p.0), hi.1.max(p.1))));
    Some(Rect { x: lo.0, y: lo.1, width: hi.0 - lo.0, height: hi.1 - lo.1 })
}

pub(super) fn inflate(r: Rect, by: f64) -> Rect {
    Rect { x: r.x - by, y: r.y - by, width: r.width + 2.0 * by, height: r.height + 2.0 * by }
}

pub(super) fn union(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = ((a.x + a.width).max(b.x + b.width), (a.y + a.height).max(b.y + b.height));
    Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
}

pub(super) fn center(r: Rect) -> P {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

pub(super) fn within(r: Rect, p: P, slack: f64) -> bool {
    p.0 >= r.x - slack && p.0 <= r.x + r.width + slack && p.1 >= r.y - slack && p.1 <= r.y + r.height + slack
}

/// The point whose display decides how big a mark's strokes and notes are.
pub(super) fn focus(mark: &Mark) -> P {
    match mark {
        Mark::Box(r) | Mark::Ellipse(r) | Mark::Underline(r) | Mark::Highlight(r) | Mark::Note(r) | Mark::Text { rect: r, .. } => center(*r),
        Mark::Arrow(_, to) => (to.x, to.y),
        Mark::Curve(segs) => segs
            .iter()
            .find_map(|s| match *s {
                Seg::Move(p) | Seg::Line(p) | Seg::Cubic(_, _, p) => Some(p),
                Seg::Close => None,
            })
            .unwrap_or((0.0, 0.0)),
    }
}

/// Where a note of `size` goes: below its target if there is room, otherwise
/// above; at an arrow's tail, just beyond it, the way the arrow points away.
/// Always inside `area`, the display it is on.
pub(super) fn note_origin(size: P, target: Rect, tail: Option<(P, P)>, area: Rect, scale: f64) -> P {
    let (w, h) = size;
    let gap = 10.0 * scale;
    let (x, y) = match tail {
        Some((t, u)) => {
            // The point on the platter's edge facing the tail sits on the tail.
            let reach = |half: f64, u: f64| if u.abs() < 1e-6 { f64::MAX } else { half / u.abs() };
            let to_edge = reach(w / 2.0 + 6.0 * scale, u.0).min(reach(h / 2.0 + 6.0 * scale, u.1));
            (t.0 + u.0 * to_edge - w / 2.0, t.1 + u.1 * to_edge - h / 2.0)
        }
        None if target.y + target.height + gap + h < area.y + area.height - 20.0 * scale => (target.x, target.y + target.height + gap),
        None => (target.x, target.y - h - gap),
    };
    let margin = 8.0 * scale;
    let fit = |v: f64, lo: f64, span: f64, len: f64| v.clamp(lo + margin, (lo + span - len - margin).max(lo + margin));
    (fit(x, area.x, area.width, w), fit(y, area.y, area.height, h))
}

/// How big the pointer is `elapsed` into a pulse.
pub(super) fn pulse_scale(elapsed: Duration) -> f64 {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let t = ms(elapsed);
    if elapsed < SQUEEZE {
        1.0 - 0.4 * t / ms(SQUEEZE)
    } else if elapsed < RELEASE_AT {
        0.6
    } else if elapsed < PULSE {
        0.6 + 0.4 * (t - ms(RELEASE_AT)) / ms(PULSE - RELEASE_AT)
    } else {
        1.0
    }
}

/// A rectangle of whole pixels in the window, right and bottom exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Area {
    /// The pixels `r`, in global coordinates, touches in a window at
    /// `origin` of `size`, if any.
    pub fn of(r: Rect, origin: (i32, i32), size: (i32, i32)) -> Option<Area> {
        let (ox, oy) = (origin.0 as f64, origin.1 as f64);
        let area = Area {
            left: ((r.x - ox).floor() as i32).max(0),
            top: ((r.y - oy).floor() as i32).max(0),
            right: ((r.x + r.width - ox).ceil() as i32).min(size.0),
            bottom: ((r.y + r.height - oy).ceil() as i32).min(size.1),
        };
        (area.left < area.right && area.top < area.bottom).then_some(area)
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn meets(&self, o: &Area) -> bool {
        self.left <= o.right && o.left <= self.right && self.top <= o.bottom && o.top <= self.bottom
    }

    fn union(&self, o: &Area) -> Area {
        Area { left: self.left.min(o.left), top: self.top.min(o.top), right: self.right.max(o.right), bottom: self.bottom.max(o.bottom) }
    }
}

/// What was painted where, by a stable id, with a stamp that changes
/// whenever its look does.
pub(super) type Painted = HashMap<u64, (Area, u64)>;

/// What to repaint going from `before` to `now`: wherever something
/// appeared, went, moved or changed. Overlapping areas are joined, so each
/// pixel is painted once.
pub(super) fn repaint(before: &Painted, now: &Painted) -> Vec<Area> {
    let mut areas = Vec::new();
    for (id, &(area, stamp)) in now {
        match before.get(id) {
            Some(&(was, old)) if was == area && old == stamp => {}
            Some(&(was, _)) => areas.extend([was, area]),
            None => areas.push(area),
        }
    }
    areas.extend(before.iter().filter(|(id, _)| !now.contains_key(id)).map(|(_, &(area, _))| area));
    'again: loop {
        for i in 0..areas.len() {
            for j in i + 1..areas.len() {
                if areas[i].meets(&areas[j]) {
                    let other = areas.swap_remove(j);
                    areas[i] = areas[i].union(&other);
                    continue 'again;
                }
            }
        }
        return areas;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect { x, y, width, height }
    }

    fn near(a: P, b: P) -> bool {
        distance(a, b) < 1e-6
    }

    fn drawn(mark: &Mark, scale: f64) -> (Outline, Vec<Line>) {
        let o = outline(mark, scale);
        let lines = flatten(&o.segs);
        (o, lines)
    }

    #[test]
    fn a_box_is_a_closed_rounded_rect_just_outside_its_target() {
        let (o, lines) = drawn(&Mark::Box(rect(100.0, 50.0, 200.0, 40.0)), 2.0);
        assert_eq!(o.target, rect(88.0, 38.0, 224.0, 64.0));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].closed);
        let b = bbox(&lines).unwrap();
        assert!((b.x - 88.0).abs() < 1e-6 && (b.width - 224.0).abs() < 1e-6 && (b.height - 64.0).abs() < 1e-6, "{b:?}");
        assert!(o.traced && o.tail.is_none());
    }

    #[test]
    fn an_ellipse_rings_its_target_with_room_to_spare() {
        let (o, lines) = drawn(&Mark::Ellipse(rect(0.0, 0.0, 100.0, 40.0)), 1.0);
        assert_eq!(o.target, rect(-24.5, -19.0, 149.0, 78.0));
        let (cx, cy, rx, ry) = (50.0, 20.0, 74.5, 39.0);
        for &(x, y) in &lines[0].points {
            let r = ((x - cx) / rx).hypot((y - cy) / ry);
            assert!((r - 1.0).abs() < 0.005, "{x},{y}");
        }
        // It starts on the right and goes up first, as on macOS.
        assert!(near(lines[0].points[0], (124.5, 20.0)));
        assert!(lines[0].points[1].1 < 20.0);
        // A tiny target still gets a ring big enough to see.
        let (o, _) = drawn(&Mark::Ellipse(rect(0.0, 0.0, 2.0, 2.0)), 2.0);
        assert_eq!((o.target.width, o.target.height), (88.0, 88.0));
    }

    #[test]
    fn underlines_sit_below_and_highlights_run_through_the_middle() {
        let r = rect(10.0, 10.0, 100.0, 20.0);
        let (o, lines) = drawn(&Mark::Underline(r), 1.5);
        assert_eq!(lines[0].points, [(10.0, 36.0), (110.0, 36.0)]);
        assert_eq!(o.target, r);
        let (o, lines) = drawn(&Mark::Highlight(r), 1.0);
        assert_eq!(lines[0].points, [(8.0, 20.0), (112.0, 20.0)]);
        assert_eq!(o.target, rect(8.0, 8.0, 104.0, 24.0));
    }

    #[test]
    fn an_arrow_bows_from_its_tail_to_its_tip_and_ends_in_two_wings() {
        let (o, lines) = drawn(&Mark::Arrow(Point::new(0.0, 0.0), Point::new(100.0, 0.0)), 1.0);
        assert_eq!(lines.len(), 3);
        assert!(near(lines[0].points[0], (0.0, 0.0)));
        assert!(near(*lines[0].points.last().unwrap(), (100.0, 0.0)));
        // Left to right, it bows up the screen, as on macOS.
        assert!(lines[0].points.iter().all(|p| p.1 <= 1e-9));
        for wing in &lines[1..] {
            assert!(near(wing.points[0], (100.0, 0.0)));
            assert!((distance(wing.points[0], wing.points[1]) - 18.0).abs() < 1e-9);
            assert!(wing.points[1].0 < 100.0);
        }
        assert!(lines[1].points[1].1 * lines[2].points[1].1 < 0.0, "one wing each side");
        assert!(!o.traced);
        let (tail, away) = o.tail.unwrap();
        assert!(near(tail, (0.0, 0.0)) && near(away, (-1.0, 0.0)));
        assert_eq!(o.target, rect(0.0, 0.0, 100.0, 1.0));
    }

    #[test]
    fn curves_are_drawn_as_given_and_text_has_no_outline() {
        let segs = vec![Seg::Move((5.0, 5.0)), Seg::Cubic((5.0, 50.0), (60.0, 50.0), (60.0, 5.0))];
        let (o, lines) = drawn(&Mark::Curve(segs.clone()), 1.0);
        assert_eq!(o.segs, segs);
        assert_eq!(o.target, rect(5.0, 5.0, 55.0, 45.0));
        assert!(near(*lines[0].points.last().unwrap(), (60.0, 5.0)));
        assert_eq!(outline(&Mark::Curve(vec![]), 1.0).target, rect(0.0, 0.0, 0.0, 0.0));
        let r = rect(0.0, 0.0, 10.0, 10.0);
        for mark in [Mark::Note(r), Mark::Text { text: "hi".into(), hand: super::super::Hand::Print, rect: r, size: None }] {
            let o = outline(&mark, 1.0);
            assert!(o.segs.is_empty() && !o.traced && o.target == r, "{mark:?}");
        }
    }

    #[test]
    fn flattening_splits_subpaths_and_closes_back_to_their_start() {
        let lines = flatten(&[
            Seg::Move((0.0, 0.0)),
            Seg::Line((10.0, 0.0)),
            Seg::Line((10.0, 10.0)),
            Seg::Close,
            Seg::Line((0.0, 20.0)),
            Seg::Move((50.0, 50.0)),
            Seg::Move((60.0, 60.0)),
            Seg::Line((70.0, 60.0)),
        ]);
        assert_eq!(
            lines,
            [
                Line { points: vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 0.0)], closed: true },
                Line { points: vec![(0.0, 0.0), (0.0, 20.0)], closed: false },
                Line { points: vec![(60.0, 60.0), (70.0, 60.0)], closed: false },
            ]
        );
        assert!(flatten(&[]).is_empty());
        // Like SVG, a path without a move starts at the origin.
        assert_eq!(flatten(&[Seg::Line((3.0, 4.0))])[0].points, [(0.0, 0.0), (3.0, 4.0)]);
        assert!((length(&flatten(&[Seg::Line((3.0, 4.0))])) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn a_straight_cubic_needs_one_piece_and_a_bent_one_many() {
        assert_eq!(flatten(&[Seg::Move((0.0, 0.0)), Seg::Cubic((1.0, 0.0), (2.0, 0.0), (3.0, 0.0))])[0].points.len(), 2);
        assert!(flatten(&rounded_rect(rect(0.0, 0.0, 400.0, 400.0), 100.0))[0].points.len() > 40);
    }

    #[test]
    fn the_pen_draws_at_a_steady_speed_across_subpaths() {
        let lines = flatten(&[Seg::Move((0.0, 0.0)), Seg::Line((100.0, 0.0)), Seg::Move((0.0, 10.0)), Seg::Line((100.0, 10.0))]);
        assert_eq!(pen(&lines, 0.0), Some((0.0, 0.0)));
        assert_eq!(pen(&lines, 0.25), Some((50.0, 0.0)));
        assert_eq!(pen(&lines, 0.75), Some((50.0, 10.0)));
        assert_eq!(pen(&lines, 1.0), Some((100.0, 10.0)));
        let half = partial(&lines, 0.25);
        assert_eq!(half, [Line { points: vec![(0.0, 0.0), (50.0, 0.0)], closed: false }]);
        assert_eq!(partial(&lines, 2.0), lines);
        assert_eq!(pen(&[], 0.5), None);
        // A closed outline stays closed only once it is finished.
        let ring = flatten(&rounded_rect(rect(0.0, 0.0, 50.0, 50.0), 10.0));
        assert!(!partial(&ring, 0.99)[0].closed && partial(&ring, 1.0)[0].closed);
    }

    #[test]
    fn rects_inflate_join_and_catch_nearby_points() {
        let r = rect(10.0, 10.0, 20.0, 20.0);
        assert_eq!(inflate(r, 5.0), rect(5.0, 5.0, 30.0, 30.0));
        assert_eq!(union(r, rect(-5.0, 25.0, 10.0, 100.0)), rect(-5.0, 10.0, 35.0, 115.0));
        assert_eq!(union(r, rect(15.0, 15.0, 1.0, 1.0)), r);
        assert_eq!(center(r), (20.0, 20.0));
        assert!(within(r, (35.0, 20.0), 5.0) && !within(r, (35.1, 20.0), 5.0));
        assert_eq!(bbox(&[]), None);
    }

    #[test]
    fn a_mark_is_sized_for_the_display_it_is_on() {
        assert_eq!(focus(&Mark::Box(rect(0.0, 0.0, 10.0, 20.0))), (5.0, 10.0));
        assert_eq!(focus(&Mark::Arrow(Point::new(0.0, 0.0), Point::new(-900.0, 40.0))), (-900.0, 40.0));
        assert_eq!(focus(&Mark::Curve(vec![Seg::Close, Seg::Move((7.0, 8.0))])), (7.0, 8.0));
        assert_eq!(focus(&Mark::Curve(vec![])), (0.0, 0.0));
    }

    #[test]
    fn notes_go_below_then_above_and_beyond_an_arrows_tail() {
        let screen = rect(0.0, 0.0, 1000.0, 800.0);
        let target = rect(100.0, 100.0, 200.0, 50.0);
        assert_eq!(note_origin((150.0, 60.0), target, None, screen, 1.0), (100.0, 160.0));
        let low = rect(100.0, 700.0, 200.0, 50.0);
        assert_eq!(note_origin((150.0, 60.0), low, None, screen, 1.0), (100.0, 630.0));
        // Pointing left, out of the tail: the platter's right edge, plus a gap, sits on it.
        let at = note_origin((100.0, 40.0), target, Some(((500.0, 300.0), (1.0, 0.0))), screen, 1.0);
        assert_eq!(at, (506.0, 280.0));
        // Always on the display it belongs to, even one left of the primary.
        let left = rect(-1920.0, 0.0, 1920.0, 1080.0);
        assert_eq!(note_origin((300.0, 60.0), rect(-100.0, 100.0, 50.0, 20.0), None, left, 2.0), (-316.0, 140.0));
    }

    #[test]
    fn a_pulse_squeezes_the_pointer_then_lets_it_go() {
        let at = |ms: u64| pulse_scale(Duration::from_millis(ms));
        assert_eq!(at(0), 1.0);
        assert!((at(40) - 0.8).abs() < 1e-9);
        assert_eq!(at(100), 0.6);
        assert!((at(180) - 0.8).abs() < 1e-9);
        assert_eq!(at(240), 1.0);
        assert_eq!(pulse_scale(PULSE * 10), 1.0);
    }

    #[test]
    fn global_rects_become_window_pixels() {
        // The virtual screen starts left of and above the primary display.
        let (origin, size) = ((-1920, -200), (3840, 1280));
        let a = Area::of(rect(10.5, 20.2, 30.0, 10.0), origin, size).unwrap();
        assert_eq!(a, Area { left: 1930, top: 220, right: 1961, bottom: 231 });
        assert_eq!((a.width(), a.height()), (31, 11));
        assert_eq!(Area::of(rect(-1930.0, -210.0, 20.0, 20.0), origin, size), Some(Area { left: 0, top: 0, right: 10, bottom: 10 }));
        assert_eq!(Area::of(rect(1900.0, 0.0, 50.0, 50.0), origin, size), Some(Area { left: 3820, top: 200, right: 3840, bottom: 250 }));
        assert_eq!(Area::of(rect(5000.0, 0.0, 50.0, 50.0), origin, size), None);
        assert_eq!(Area::of(rect(0.0, 0.0, 0.0, 10.0), origin, size), None);
    }

    #[test]
    fn only_what_changed_is_repainted_and_overlaps_are_joined() {
        let area = |l, t, r, b| Area { left: l, top: t, right: r, bottom: b };
        let before: Painted = [(1, (area(0, 0, 10, 10), 7)), (2, (area(100, 100, 110, 110), 1)), (3, (area(500, 500, 510, 510), 1))].into();
        assert!(repaint(&before, &before).is_empty());
        let mut now = before.clone();
        now.insert(1, (area(5, 5, 15, 15), 7));
        now.remove(&3);
        now.insert(4, (area(300, 0, 310, 10), 1));
        let mut areas = repaint(&before, &now);
        areas.sort_by_key(|a| (a.left, a.top));
        assert_eq!(areas, [area(0, 0, 15, 15), area(300, 0, 310, 10), area(500, 500, 510, 510)]);
        // The same place with a new look is repainted too.
        let restamped: Painted = [(2, (area(100, 100, 110, 110), 2))].into();
        assert_eq!(repaint(&[(2, (area(100, 100, 110, 110), 1))].into(), &restamped), [area(100, 100, 110, 110)]);
    }
}
