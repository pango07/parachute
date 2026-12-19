//! Pictures the model draws: SVG path data (`d`), in whatever coordinates it
//! likes, turned into absolute cubic curves that are then scaled into place
//! on screen; and smooth curves through freehand points.

use anyhow::{Context as _, bail};

pub type P = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Move(P),
    Line(P),
    /// Two control points, then the end.
    Cubic(P, P, P),
    Close,
}

/// Parses SVG path data: M L H V C S Q T A Z, absolute or relative.
pub fn parse(d: &str) -> anyhow::Result<Vec<Seg>> {
    let mut t = Tokens { s: d.as_bytes(), i: 0 };
    let mut out = Vec::new();
    let (mut cur, mut start): (P, P) = ((0.0, 0.0), (0.0, 0.0));
    // The last control point, for S and T, and which kind it was.
    let mut last_cubic: Option<P> = None;
    let mut last_quad: Option<P> = None;
    let mut command = None;
    loop {
        t.skip();
        if t.done() {
            break;
        }
        if let Some(c) = t.command() {
            command = Some(c);
        } else if command.is_none() {
            bail!("path data starts with a command such as M");
        }
        let c = command.unwrap();
        let rel = c.is_ascii_lowercase();
        let at = |p: P, cur: P| if rel { (cur.0 + p.0, cur.1 + p.1) } else { p };
        let (mut cubic, mut quad) = (None, None);
        match c.to_ascii_uppercase() {
            'M' => {
                cur = at(t.pair()?, cur);
                start = cur;
                out.push(Seg::Move(cur));
                // Further pairs after a move are lines.
                command = Some(if rel { 'l' } else { 'L' });
            }
            'L' => {
                cur = at(t.pair()?, cur);
                out.push(Seg::Line(cur));
            }
            'H' => {
                let x = t.number()?;
                cur = (if rel { cur.0 + x } else { x }, cur.1);
                out.push(Seg::Line(cur));
            }
            'V' => {
                let y = t.number()?;
                cur = (cur.0, if rel { cur.1 + y } else { y });
                out.push(Seg::Line(cur));
            }
            'C' => {
                let (c1, c2, end) = (at(t.pair()?, cur), at(t.pair()?, cur), at(t.pair()?, cur));
                out.push(Seg::Cubic(c1, c2, end));
                (cur, cubic) = (end, Some(c2));
            }
            'S' => {
                let c1 = last_cubic.map_or(cur, |c| reflect(c, cur));
                let (c2, end) = (at(t.pair()?, cur), at(t.pair()?, cur));
                out.push(Seg::Cubic(c1, c2, end));
                (cur, cubic) = (end, Some(c2));
            }
            'Q' => {
                let (q, end) = (at(t.pair()?, cur), at(t.pair()?, cur));
                out.push(quadratic(cur, q, end));
                (cur, quad) = (end, Some(q));
            }
            'T' => {
                let q = last_quad.map_or(cur, |q| reflect(q, cur));
                let end = at(t.pair()?, cur);
                out.push(quadratic(cur, q, end));
                (cur, quad) = (end, Some(q));
            }
            'A' => {
                let (rx, ry, rotation) = (t.number()?, t.number()?, t.number()?);
                let (large, sweep) = (t.flag()?, t.flag()?);
                let end = at(t.pair()?, cur);
                out.extend(arc(cur, rx, ry, rotation, large, sweep, end));
                cur = end;
            }
            'Z' => {
                out.push(Seg::Close);
                cur = start;
                // A Z takes no numbers; anything after it needs a command.
                command = None;
            }
            other => bail!("unknown path command `{other}`"),
        }
        last_cubic = cubic;
        last_quad = quad;
    }
    if !out.iter().any(|s| !matches!(s, Seg::Move(_) | Seg::Close)) {
        bail!("the path draws nothing");
    }
    Ok(out)
}

fn reflect(control: P, about: P) -> P {
    (2.0 * about.0 - control.0, 2.0 * about.1 - control.1)
}

fn quadratic(from: P, q: P, to: P) -> Seg {
    let third = |a: f64, b: f64| a + (b - a) * 2.0 / 3.0;
    Seg::Cubic((third(from.0, q.0), third(from.1, q.1)), (third(to.0, q.0), third(to.1, q.1)), to)
}

/// An elliptical arc as cubic curves, per the SVG implementation notes
/// (endpoint to center parameterization), a quarter turn at most each.
fn arc(from: P, rx: f64, ry: f64, rotation: f64, large: bool, sweep: bool, to: P) -> Vec<Seg> {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx < 1e-9 || ry < 1e-9 || (from.0 - to.0).hypot(from.1 - to.1) < 1e-9 {
        return vec![Seg::Line(to)];
    }
    let phi = rotation.to_radians();
    let (cos, sin) = (phi.cos(), phi.sin());
    let (dx, dy) = ((from.0 - to.0) / 2.0, (from.1 - to.1) / 2.0);
    let (x1, y1) = (cos * dx + sin * dy, -sin * dx + cos * dy);
    let scale = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if scale > 1.0 {
        rx *= scale.sqrt();
        ry *= scale.sqrt();
    }
    let num = (rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1).max(0.0);
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut k = (num / den).sqrt();
    if large == sweep {
        k = -k;
    }
    let (cx1, cy1) = (k * rx * y1 / ry, -k * ry * x1 / rx);
    let (cx, cy) = (cos * cx1 - sin * cy1 + (from.0 + to.0) / 2.0, sin * cx1 + cos * cy1 + (from.1 + to.1) / 2.0);
    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let theta = angle(1.0, 0.0, (x1 - cx1) / rx, (y1 - cy1) / ry);
    let mut delta = angle((x1 - cx1) / rx, (y1 - cy1) / ry, (-x1 - cx1) / rx, (-y1 - cy1) / ry);
    let tau = std::f64::consts::TAU;
    if !sweep && delta > 0.0 {
        delta -= tau;
    } else if sweep && delta < 0.0 {
        delta += tau;
    }
    let pieces = (delta.abs() / (tau / 4.0)).ceil().max(1.0) as usize;
    let step = delta / pieces as f64;
    let handle = 4.0 / 3.0 * (step / 4.0).tan();
    let point = |a: f64| {
        let (x, y) = (rx * a.cos(), ry * a.sin());
        (cos * x - sin * y + cx, sin * x + cos * y + cy)
    };
    let tangent = |a: f64| {
        let (x, y) = (-rx * a.sin(), ry * a.cos());
        (cos * x - sin * y, sin * x + cos * y)
    };
    (0..pieces)
        .map(|i| {
            let (a, b) = (theta + step * i as f64, theta + step * (i + 1) as f64);
            let (pa, pb, ta, tb) = (point(a), point(b), tangent(a), tangent(b));
            let end = if i + 1 == pieces { to } else { pb };
            Seg::Cubic((pa.0 + handle * ta.0, pa.1 + handle * ta.1), (pb.0 - handle * tb.0, pb.1 - handle * tb.1), end)
        })
        .collect()
}

struct Tokens<'a> {
    s: &'a [u8],
    i: usize,
}

impl Tokens<'_> {
    fn skip(&mut self) {
        while self.i < self.s.len() && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',') {
            self.i += 1;
        }
    }

    fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    fn command(&mut self) -> Option<char> {
        let c = *self.s.get(self.i)? as char;
        (c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E')).then(|| {
            self.i += 1;
            c
        })
    }

    fn number(&mut self) -> anyhow::Result<f64> {
        self.skip();
        let start = self.i;
        let mut seen_dot = false;
        let mut seen_digit = false;
        if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        while let Some(&b) = self.s.get(self.i) {
            match b {
                b'0'..=b'9' => seen_digit = true,
                b'.' if !seen_dot => seen_dot = true,
                b'e' | b'E' if seen_digit => {
                    self.i += 1;
                    if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
                        self.i += 1;
                    }
                    continue;
                }
                _ => break,
            }
            self.i += 1;
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).unwrap_or_default();
        text.parse().with_context(|| format!("expected a number at `{}`", self.rest()))
    }

    /// Arc flags are single digits and may run together: `a5 5 0 011 1`.
    fn flag(&mut self) -> anyhow::Result<bool> {
        self.skip();
        match self.s.get(self.i) {
            Some(b'0') => {
                self.i += 1;
                Ok(false)
            }
            Some(b'1') => {
                self.i += 1;
                Ok(true)
            }
            _ => bail!("expected an arc flag (0 or 1) at `{}`", self.rest()),
        }
    }

    fn pair(&mut self) -> anyhow::Result<P> {
        Ok((self.number()?, self.number()?))
    }

    fn rest(&self) -> String {
        String::from_utf8_lossy(&self.s[self.i..(self.i + 12).min(self.s.len())]).into_owned()
    }
}

/// Every point the path passes or pulls towards: its bounds, near enough.
fn points(segs: &[Seg]) -> impl Iterator<Item = P> + '_ {
    segs.iter().flat_map(|s| match *s {
        Seg::Move(p) | Seg::Line(p) => vec![p],
        Seg::Cubic(a, b, c) => vec![a, b, c],
        Seg::Close => vec![],
    })
}

pub fn bounds(segs: &[Seg]) -> (P, P) {
    points(segs).fold(((f64::MAX, f64::MAX), (f64::MIN, f64::MIN)), |(lo, hi), p| {
        ((lo.0.min(p.0), lo.1.min(p.1)), (hi.0.max(p.0), hi.1.max(p.1)))
    })
}

/// Scales `segs` to fit inside `(x, y, width, height)` without stretching,
/// centered in it.
pub fn fit(segs: &[Seg], x: f64, y: f64, width: f64, height: f64) -> Vec<Seg> {
    let ((x0, y0), (x1, y1)) = bounds(segs);
    let (w, h) = ((x1 - x0).max(1e-9), (y1 - y0).max(1e-9));
    let scale = (width / w).min(height / h);
    let (ox, oy) = (x + (width - w * scale) / 2.0, y + (height - h * scale) / 2.0);
    let map = |p: P| (ox + (p.0 - x0) * scale, oy + (p.1 - y0) * scale);
    segs.iter()
        .map(|s| match *s {
            Seg::Move(p) => Seg::Move(map(p)),
            Seg::Line(p) => Seg::Line(map(p)),
            Seg::Cubic(a, b, c) => Seg::Cubic(map(a), map(b), map(c)),
            Seg::Close => Seg::Close,
        })
        .collect()
}

/// A smooth curve through every point (Catmull-Rom), the way a pen moves.
pub fn through(points: &[P]) -> Vec<Seg> {
    let Some(&first) = points.first() else { return Vec::new() };
    let mut out = vec![Seg::Move(first)];
    for i in 0..points.len().saturating_sub(1) {
        let p0 = points[i.saturating_sub(1)];
        let (p1, p2) = (points[i], points[i + 1]);
        let p3 = points[(i + 2).min(points.len() - 1)];
        let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
        let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
        out.push(Seg::Cubic(c1, c2, p2));
    }
    out
}

/// Roughly how far a pen travels drawing `segs`.
pub fn length(segs: &[Seg]) -> f64 {
    let mut total = 0.0;
    let mut at = (0.0, 0.0);
    let mut start = at;
    let dist = |a: P, b: P| (a.0 - b.0).hypot(a.1 - b.1);
    for s in segs {
        let next = match *s {
            Seg::Move(p) => {
                start = p;
                p
            }
            Seg::Line(p) => {
                total += dist(at, p);
                p
            }
            // Between the chord and the control polygon.
            Seg::Cubic(a, b, c) => {
                total += (dist(at, a) + dist(a, b) + dist(b, c) + dist(at, c)) / 2.0;
                c
            }
            Seg::Close => {
                total += dist(at, start);
                start
            }
        };
        at = next;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: P, b: P) -> bool {
        (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6
    }

    #[test]
    fn parses_absolute_and_relative_commands() {
        let segs = parse("M10 10 l 5,0 H30 v10 h-20 z").unwrap();
        assert_eq!(segs[0], Seg::Move((10.0, 10.0)));
        assert_eq!(segs[1], Seg::Line((15.0, 10.0)));
        assert_eq!(segs[2], Seg::Line((30.0, 10.0)));
        assert_eq!(segs[3], Seg::Line((30.0, 20.0)));
        assert_eq!(segs[4], Seg::Line((10.0, 20.0)));
        assert_eq!(segs[5], Seg::Close);
    }

    #[test]
    fn reads_numbers_written_tightly() {
        let segs = parse("M1.5.5L-2-3e1").unwrap();
        assert_eq!(segs, vec![Seg::Move((1.5, 0.5)), Seg::Line((-2.0, -30.0))]);
        // Pairs after a move are lines.
        assert_eq!(parse("m0 0 10 0 0 10").unwrap()[2], Seg::Line((10.0, 10.0)));
    }

    #[test]
    fn smooth_curves_reflect_the_last_control_point() {
        let segs = parse("M0 0 C 0 10 10 10 10 0 S 20 -10 20 0").unwrap();
        let Seg::Cubic(c1, _, end) = segs[2] else { panic!("{segs:?}") };
        assert!(close(c1, (10.0, -10.0)) && close(end, (20.0, 0.0)));
        let quad = parse("M0 0 Q 5 10 10 0 T 20 0").unwrap();
        assert!(matches!(quad[2], Seg::Cubic(_, _, e) if close(e, (20.0, 0.0))));
    }

    #[test]
    fn arcs_end_where_they_should_and_bulge_the_right_way() {
        // A half circle of radius 10 from (0,0) to (20,0), swept clockwise on
        // screen (y down) goes through the top.
        let segs = parse("M0 0 A10 10 0 0 1 20 0").unwrap();
        assert_eq!(segs.len(), 3);
        let Seg::Cubic(_, _, end) = segs[2] else { panic!() };
        assert!(close(end, (20.0, 0.0)));
        let ((_, top), _) = bounds(&segs);
        assert!(top < -9.0, "{segs:?}");
        assert_eq!(parse("M0 0 a5 5 0 011 1").unwrap().len(), 2);
    }

    #[test]
    fn fits_without_stretching() {
        let segs = parse("M0 0 L100 50").unwrap();
        let fitted = fit(&segs, 0.0, 0.0, 200.0, 200.0);
        assert_eq!(fitted, vec![Seg::Move((0.0, 50.0)), Seg::Line((200.0, 150.0))]);
    }

    #[test]
    fn freehand_passes_through_every_point() {
        let segs = through(&[(0.0, 0.0), (10.0, 10.0), (20.0, 0.0)]);
        assert_eq!(segs.len(), 3);
        assert!(matches!(segs[1], Seg::Cubic(_, _, e) if close(e, (10.0, 10.0))));
        assert!((length(&parse("M0 0 H10 V10").unwrap()) - 20.0).abs() < 1e-9);
    }

    #[test]
    fn refuses_what_is_not_a_path() {
        assert!(parse("hello").is_err());
        assert!(parse("M0 0").is_err());
        assert!(parse("M0 0 L5").is_err());
    }

    fn end(seg: Seg) -> P {
        match seg {
            Seg::Move(p) | Seg::Line(p) | Seg::Cubic(_, _, p) => p,
            Seg::Close => panic!("a close has no end"),
        }
    }

    #[test]
    fn repeated_numbers_repeat_the_command() {
        assert_eq!(
            parse("M0 0 L1 1 2 2 H5 6 V7 8").unwrap(),
            vec![
                Seg::Move((0.0, 0.0)),
                Seg::Line((1.0, 1.0)),
                Seg::Line((2.0, 2.0)),
                Seg::Line((5.0, 2.0)),
                Seg::Line((6.0, 2.0)),
                Seg::Line((6.0, 7.0)),
                Seg::Line((6.0, 8.0)),
            ]
        );
        let segs = parse("M0 0 C1 1 2 2 3 3 4 4 5 5 6 6").unwrap();
        assert_eq!(segs.len(), 3);
        assert!(close(end(segs[2]), (6.0, 6.0)));
    }

    #[test]
    fn relative_curves_are_measured_from_the_current_point() {
        assert_eq!(
            parse("M10 10 c 1 2 3 4 5 6").unwrap()[1],
            Seg::Cubic((11.0, 12.0), (13.0, 14.0), (15.0, 16.0))
        );
        assert_eq!(parse("m5 5 m1 1 l1 0").unwrap(), vec![Seg::Move((5.0, 5.0)), Seg::Move((6.0, 6.0)), Seg::Line((7.0, 6.0))]);
    }

    #[test]
    fn close_returns_to_the_last_move() {
        let segs = parse("M10 10 L20 10 Z m5 5 l1 0").unwrap();
        assert_eq!(segs[2], Seg::Close);
        assert_eq!(segs[3], Seg::Move((15.0, 15.0)));
        assert_eq!(segs[4], Seg::Line((16.0, 15.0)));
    }

    #[test]
    fn numbers_after_a_close_need_a_command() {
        assert!(parse("M0 0 L1 1 Z 5 5").is_err());
        assert!(parse("M0 0 L1 1 Z L5 5").is_ok());
    }

    #[test]
    fn quadratics_become_exact_cubics() {
        let segs = parse("M0 0 Q 30 60 90 0").unwrap();
        let Seg::Cubic(c1, c2, e) = segs[1] else { panic!("{segs:?}") };
        assert!(close(c1, (20.0, 40.0)) && close(c2, (50.0, 40.0)) && close(e, (90.0, 0.0)), "{segs:?}");
    }

    #[test]
    fn smooth_curves_without_a_previous_curve_start_at_the_current_point() {
        let Seg::Cubic(c1, _, _) = parse("M5 5 S 10 10 20 5").unwrap()[1] else { panic!() };
        assert!(close(c1, (5.0, 5.0)));
        let Seg::Cubic(c1, _, _) = parse("M0 0 C 0 10 10 10 10 0 L 20 0 S 30 10 40 0").unwrap()[3] else { panic!() };
        assert!(close(c1, (20.0, 0.0)), "a line between resets the reflection");
        let Seg::Cubic(c1, c2, _) = parse("M0 0 T 30 0").unwrap()[1] else { panic!() };
        assert!(close(c1, (0.0, 0.0)) && close(c2, (10.0, 0.0)), "a lone T is a straight line");
        let Seg::Cubic(c1, _, _) = parse("M0 0 C 0 10 10 10 10 0 T 20 0").unwrap()[2] else { panic!() };
        assert!(close(c1, (10.0, 0.0)), "T does not reflect a cubic's control point");
    }

    #[test]
    fn degenerate_arcs_are_lines() {
        assert_eq!(parse("M0 0 A0 10 0 0 1 20 0").unwrap()[1], Seg::Line((20.0, 0.0)));
        assert_eq!(parse("M0 0 A10 0 0 0 1 20 0").unwrap()[1], Seg::Line((20.0, 0.0)));
        assert_eq!(parse("M5 5 A10 10 0 0 1 5 5").unwrap()[1..], [Seg::Line((5.0, 5.0))]);
    }

    #[test]
    fn arcs_too_small_to_reach_are_scaled_up() {
        let segs = parse("M0 0 A1 1 0 0 1 20 0").unwrap();
        assert!(close(end(*segs.last().unwrap()), (20.0, 0.0)));
        let ((_, top), (_, bottom)) = bounds(&segs);
        assert!(top < -9.0 && bottom <= 1e-6, "{segs:?}");
    }

    #[test]
    fn arc_flags_pick_the_side_and_the_size() {
        let low = bounds(&parse("M0 0 A10 10 0 0 0 20 0").unwrap());
        assert!(low.1.1 > 9.0, "sweep 0 bulges down on screen: {low:?}");
        let big = parse("M0 0 A10 10 0 1 1 10 10").unwrap();
        let small = parse("M0 0 A10 10 0 0 1 10 10").unwrap();
        assert!(big.len() > small.len(), "{big:?} vs {small:?}");
        assert!(length(&big) > length(&small) * 2.0);
        for segs in [&big, &small] {
            assert!(close(end(*segs.last().unwrap()), (10.0, 10.0)));
        }
    }

    #[test]
    fn arc_flags_must_be_zero_or_one() {
        assert!(parse("M0 0 A10 10 0 2 1 20 0").is_err());
        assert!(parse("M0 0 A10 10 0 0 x 20 0").is_err());
    }

    #[test]
    fn reads_every_number_form() {
        assert_eq!(
            parse("M+1 -.5 L1e1 2E-1 L.5.5").unwrap(),
            vec![Seg::Move((1.0, -0.5)), Seg::Line((10.0, 0.2)), Seg::Line((0.5, 0.5))]
        );
        assert_eq!(parse("M0,0,L,3,4").unwrap()[1], Seg::Line((3.0, 4.0)));
        assert!(parse("M0 0 L1e 2").is_err());
        assert!(parse("M0 0 L- 2").is_err());
    }

    #[test]
    fn unknown_commands_are_refused() {
        let e = parse("M0 0 X 1 1").unwrap_err().to_string();
        assert!(e.contains("`X`"), "{e}");
        assert!(parse("").is_err());
        assert!(parse("  ,  ").is_err());
        assert!(parse("M0 0 Z").is_err());
        assert!(parse("10 10").is_err());
    }

    #[test]
    fn bounds_include_control_points() {
        let segs = parse("M0 0 C 0 -50 100 -50 100 0").unwrap();
        assert_eq!(bounds(&segs), ((0.0, -50.0), (100.0, 0.0)));
    }

    #[test]
    fn fitting_centers_the_short_side() {
        let segs = parse("M0 0 V100").unwrap();
        let fitted = fit(&segs, 10.0, 20.0, 50.0, 200.0);
        assert!(close(end(fitted[0]), (35.0, 20.0)) && close(end(fitted[1]), (35.0, 220.0)), "{fitted:?}");
        let square = fit(&parse("M-10 -10 L10 10").unwrap(), 0.0, 0.0, 100.0, 100.0);
        assert!(close(end(square[0]), (0.0, 0.0)) && close(end(square[1]), (100.0, 100.0)), "{square:?}");
    }

    #[test]
    fn fitting_keeps_closes_and_curve_shape() {
        let segs = parse("M0 0 Q 5 10 10 0 Z").unwrap();
        let fitted = fit(&segs, 0.0, 0.0, 20.0, 20.0);
        assert_eq!(fitted.len(), segs.len());
        assert_eq!(fitted[2], Seg::Close);
        let ((x0, y0), (x1, y1)) = bounds(&fitted);
        assert!(x0 >= -1e-9 && y0 >= -1e-9 && x1 <= 20.0 + 1e-9 && y1 <= 20.0 + 1e-9, "{fitted:?}");
    }

    #[test]
    fn freehand_with_too_few_points() {
        assert!(through(&[]).is_empty());
        assert_eq!(through(&[(3.0, 4.0)]), vec![Seg::Move((3.0, 4.0))]);
        let two = through(&[(0.0, 0.0), (30.0, 0.0)]);
        assert_eq!(two, vec![Seg::Move((0.0, 0.0)), Seg::Cubic((5.0, 0.0), (25.0, 0.0), (30.0, 0.0))]);
    }

    #[test]
    fn freehand_ends_each_curve_on_the_next_point() {
        let points = [(0.0, 0.0), (10.0, 20.0), (30.0, 5.0), (40.0, 40.0)];
        let segs = through(&points);
        assert_eq!(segs.len(), points.len());
        for (seg, point) in segs.iter().zip(points) {
            assert!(close(end(*seg), point), "{seg:?}");
        }
    }

    #[test]
    fn length_follows_the_pen() {
        assert!((length(&parse("M0 0 L3 4 Z").unwrap()) - 10.0).abs() < 1e-9);
        assert!((length(&parse("M0 0 L10 0 M100 100 L100 110").unwrap()) - 20.0).abs() < 1e-9);
        assert!((length(&parse("M0 0 C 0 0 10 0 10 0").unwrap()) - 10.0).abs() < 1e-9);
        let circle = parse("M0 0 A10 10 0 1 1 0 20 A10 10 0 1 1 0 0").unwrap();
        let around = 2.0 * std::f64::consts::PI * 10.0;
        assert!((length(&circle) - around).abs() / around < 0.05, "{}", length(&circle));
        assert_eq!(length(&[]), 0.0);
    }
}
