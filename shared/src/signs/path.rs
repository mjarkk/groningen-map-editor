//! Reads the `d` of an SVG path: all its commands, as SVG 2 describes them.

use super::outline::{self, Contour, Point, add, cross, length, scale, sub};

/// What a path may have. A program that draws signs must not hang on what somebody wrote, and lines that all cross each other are work and points without end.
const MOST_POINTS: usize = 8000;
const MOST_CROSSINGS: usize = 2000;
const LARGEST: f64 = 1e6;
/// A path is drawn no finer than this part of its own size.
const FINEST: f64 = 1.0 / 1500.0;

enum Step {
    Line(Point),
    Curve([Point; 3]),
}

struct Part {
    from: Point,
    steps: Vec<Step>,
}

struct Reader<'a> {
    rest: &'a str,
}

impl Reader<'_> {
    fn skip(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0c', ',']);
    }

    fn more(&mut self) -> bool {
        self.skip();
        self.rest.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
    }

    fn number(&mut self) -> Result<f64, String> {
        self.skip();
        let bytes = self.rest.as_bytes();
        let digits = |mut i: usize| {
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            i
        };
        let sign = |i: usize| i + usize::from(matches!(bytes.get(i), Some(b'+' | b'-')));
        let mut end = digits(sign(0));
        if bytes.get(end) == Some(&b'.') {
            end = digits(end + 1);
        }
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            let power = sign(end + 1);
            if digits(power) > power {
                end = digits(power);
            }
        }
        let (number, rest) = self.rest.split_at(end);
        let value: f64 = number.parse().map_err(|_| format!("the path has no number where it needs one: {:?}", self.near()))?;
        self.rest = rest;
        match value.abs() <= LARGEST {
            true => Ok(value),
            false => Err(format!("the path has a number above {LARGEST}")),
        }
    }

    /// Of an arc. It may stand right before the next number.
    fn flag(&mut self) -> Result<bool, String> {
        self.skip();
        let flag = self.rest.starts_with('1');
        self.rest = self.rest.strip_prefix(['0', '1']).ok_or("a flag of an arc in the path is not 0 or 1")?;
        Ok(flag)
    }

    fn near(&self) -> String {
        self.rest.chars().take(12).collect()
    }
}

fn read(d: &str) -> Result<Vec<Part>, String> {
    let mut reader = Reader { rest: d };
    let mut parts: Vec<Part> = vec![];
    let mut at = [0.0, 0.0];
    // The last control point, for a curve that goes on smoothly, and whether that was one of a `Q`.
    let mut last: Option<(Point, bool)> = None;
    loop {
        reader.skip();
        let Some(letter) = reader.rest.chars().next() else { break };
        if !letter.is_ascii_alphabetic() || (parts.is_empty() && !letter.eq_ignore_ascii_case(&'m')) {
            return Err(match parts.is_empty() {
                true => "a path begins with `M`".into(),
                false => format!("the path cannot be read at {:?}", reader.near()),
            });
        }
        reader.rest = &reader.rest[1..];
        let mut command = letter.to_ascii_lowercase();
        if command == 'z' {
            at = parts.last().map_or(at, |p| p.from);
            last = None;
            continue;
        }
        loop {
            let origin = if letter.is_ascii_lowercase() { at } else { [0.0, 0.0] };
            let point = |r: &mut Reader| Ok::<_, String>(add(origin, [r.number()?, r.number()?]));
            let smooth = |quadratic: bool| match last {
                Some((p, q)) if q == quadratic => sub(scale(at, 2.0), p),
                _ => at,
            };
            let mut control = None;
            let steps = match command {
                'm' => {
                    at = point(&mut reader)?;
                    parts.push(Part { from: at, steps: vec![] });
                    vec![]
                }
                'l' => vec![Step::Line(point(&mut reader)?)],
                'h' => vec![Step::Line([origin[0] + reader.number()?, at[1]])],
                'v' => vec![Step::Line([at[0], origin[1] + reader.number()?])],
                'c' | 's' => {
                    let a = if command == 'c' { point(&mut reader)? } else { smooth(false) };
                    let b = point(&mut reader)?;
                    control = Some((b, false));
                    vec![Step::Curve([a, b, point(&mut reader)?])]
                }
                'q' | 't' => {
                    let a = if command == 'q' { point(&mut reader)? } else { smooth(true) };
                    control = Some((a, true));
                    vec![Step::Curve(quadratic(at, a, point(&mut reader)?))]
                }
                'a' => {
                    let radii = [reader.number()?, reader.number()?];
                    let (turn, large, clockwise) = (reader.number()?, reader.flag()?, reader.flag()?);
                    arc(at, radii, turn, large, clockwise, point(&mut reader)?)
                }
                _ => return Err(format!("the path has an unknown command {letter:?}")),
            };
            if !steps.is_empty() {
                // After a `z` the next line goes on from where the closed one began.
                if ended_elsewhere(&parts, at) {
                    parts.push(Part { from: at, steps: vec![] });
                }
                let part = parts.last_mut().ok_or("a path begins with `M`")?;
                part.steps.extend(steps);
                at = end(part);
            }
            last = control;
            if at.iter().any(|v| v.abs() > LARGEST) || last.is_some_and(|(p, _)| p.iter().any(|v| v.abs() > LARGEST)) {
                return Err(format!("the path goes further than {LARGEST}"));
            }
            // More points after an `M` are lines.
            if command == 'm' {
                command = 'l';
            }
            if !reader.more() {
                break;
            }
        }
    }
    Ok(parts)
}

fn end(part: &Part) -> Point {
    match part.steps.last() {
        None => part.from,
        Some(Step::Line(p) | Step::Curve([_, _, p])) => *p,
    }
}

fn ended_elsewhere(parts: &[Part], at: Point) -> bool {
    parts.last().is_some_and(|p| !p.steps.is_empty() && end(p) != at)
}

/// The same curve with two control points.
pub fn quadratic(from: Point, by: Point, to: Point) -> [Point; 3] {
    let near = |end: Point| add(end, scale(sub(by, end), 2.0 / 3.0));
    [near(from), near(to), to]
}

/// By the appendix "Elliptical arc implementation notes" of SVG, as curves of at most a quarter.
fn arc(from: Point, radii: [f64; 2], turn: f64, large: bool, clockwise: bool, to: Point) -> Vec<Step> {
    let [mut rx, mut ry] = radii.map(f64::abs);
    if from == to {
        return vec![];
    }
    // So flat that it is a line, and its numbers would grow without end.
    if rx < 1e-9 || ry < 1e-9 {
        return vec![Step::Line(to)];
    }
    let (sin, cos) = outline::sine(turn);
    let half = scale(sub(from, to), 0.5);
    let p = outline::turned(half, (-sin, cos));
    let (x, y) = (p[0] / rx, p[1] / ry);
    let reach = x * x + y * y;
    let mut middle = [0.0, 0.0];
    if reach >= 1.0 {
        rx *= reach.sqrt();
        ry *= reach.sqrt();
    } else {
        let k = ((1.0 - reach) / reach).sqrt() * if large == clockwise { -1.0 } else { 1.0 };
        middle = [k * y, -k * x];
    }
    // From here on in a circle of radius 1.
    let unit = |p: Point| sub([p[0] / rx, p[1] / ry], middle);
    let (a, b) = (unit(p), unit(scale(p, -1.0)));
    let mut sweep = libm::atan2(cross(a, b), a[0] * b[0] + a[1] * b[1]);
    let round = std::f64::consts::TAU;
    if clockwise && sweep < 0.0 {
        sweep += round;
    } else if !clockwise && sweep > 0.0 {
        sweep -= round;
    }
    let parts = (sweep.abs() / (round / 4.0) - 1e-9).ceil().max(1.0);
    let step = libm::sincos(sweep / parts);
    let (s, c) = libm::sincos(sweep / parts / 2.0);
    let reach = 4.0 / 3.0 * s / (1.0 + c);
    let real = |u: Point| {
        let u = add(u, middle);
        add(outline::turned([u[0] * rx, u[1] * ry], (sin, cos)), scale(add(from, to), 0.5))
    };
    let mut at = a;
    let mut all = vec![];
    for i in 0..parts as usize {
        let next = outline::turned(at, step);
        let first = add(at, scale([-at[1], at[0]], reach));
        let second = sub(next, scale([-next[1], next[0]], reach));
        let end = if i + 1 == parts as usize { to } else { real(next) };
        all.push(Step::Curve([real(first), real(second), end]));
        at = next;
    }
    all
}

/// The contours of a path, at most `off` from the real ones.
pub fn contours(d: &str, off: f64) -> Result<Vec<Contour>, String> {
    let parts = read(d)?;
    let steps = parts.iter().flat_map(|p| &p.steps);
    let ends = steps.flat_map(|s| match s {
        Step::Line(p) => vec![*p],
        Step::Curve(all) => all.to_vec(),
    });
    let [mut low, mut high] = [[f64::MAX; 2], [f64::MIN; 2]];
    for p in ends.chain(parts.iter().map(|p| p.from)) {
        low = [low[0].min(p[0]), low[1].min(p[1])];
        high = [high[0].max(p[0]), high[1].max(p[1])];
    }
    let off = off.max((high[0] - low[0]).max(high[1] - low[1]) * FINEST).max(1e-9);
    let mut all = vec![];
    for part in &parts {
        let mut contour = vec![part.from];
        let mut at = part.from;
        for step in &part.steps {
            match step {
                Step::Line(p) => contour.push(*p),
                Step::Curve(points) => outline::curve(&mut contour, at, *points, off),
            }
            at = contour[contour.len() - 1];
        }
        all.push(contour);
    }
    Ok(all)
}

pub fn check(d: &str) -> Result<(), String> {
    let contours = contours(d, 0.0)?;
    if contours.iter().all(|c| c.len() < 3) {
        return Err("the path draws nothing".into());
    }
    if contours.iter().map(Vec::len).sum::<usize>() > MOST_POINTS {
        return Err("the path has too many curves: draw it with fewer".into());
    }
    match crossings(&contours) <= MOST_CROSSINGS {
        true => Ok(()),
        false => Err("the lines of the path cross each other too often".into()),
    }
}

/// How often lines cross or touch, except where they only share an end. Stops counting when it is too much.
fn crossings(contours: &[Contour]) -> usize {
    let sides = |c: &Contour| (0..c.len()).map(|i| (c[i], c[(i + 1) % c.len()])).filter(|(a, b)| a != b).collect::<Vec<_>>();
    let mut all: Vec<_> = contours.iter().flat_map(sides).map(|(a, b)| if a[0] <= b[0] { (a, b) } else { (b, a) }).collect();
    all.sort_by(|p, q| p.0[0].total_cmp(&q.0[0]));
    let mut found = 0;
    for (i, &(a, b)) in all.iter().enumerate() {
        for &(c, d) in all[i + 1..].iter().take_while(|s| s.0[0] <= b[0]) {
            if a[1].max(b[1]) < c[1].min(d[1]) || c[1].max(d[1]) < a[1].min(b[1]) {
                continue;
            }
            let side = |a: Point, b: Point, p: Point| cross(sub(b, a), sub(p, a));
            let (p, q, r, s) = (side(a, b, c), side(a, b, d), side(c, d, a), side(c, d, b));
            let between = |a: Point, b: Point, p: Point| {
                p != a && p != b && length(sub(p, a)) < length(sub(b, a)) && length(sub(p, b)) < length(sub(b, a))
            };
            let touch = (p == 0.0 && between(a, b, c)) || (q == 0.0 && between(a, b, d)) || (r == 0.0 && between(c, d, a)) || (s == 0.0 && between(c, d, b));
            if touch || ((p > 0.0) != (q > 0.0) && (r > 0.0) != (s > 0.0) && p != 0.0 && q != 0.0 && r != 0.0 && s != 0.0) {
                found += 1;
                if found > MOST_CROSSINGS {
                    return found;
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(d: &str) -> f64 {
        check(d).unwrap();
        let sum = |c: &Contour| (0..c.len()).map(|i| cross(c[i], c[(i + 1) % c.len()])).sum::<f64>() / 2.0;
        contours(d, 0.0).unwrap().iter().map(sum).sum()
    }

    #[test]
    fn all_commands_of_svg_are_read() {
        let pi = std::f64::consts::PI;
        for (d, real) in [
            ("M0 0H10V10H0Z", 100.0),
            ("m5,5h10v10h-10zm20 0 10 0 0 10-10 0", 200.0),
            ("M0 0l10 0 0 10-10.0.0zl-5 0 0-5 5 0", 125.0),
            ("M1e1 0L.5.5", 0.0),
            ("M0 10A10 10 0 0 1 20 10A10 10 0 0 1 0 10Z", 100.0 * pi),
            ("M0 10a10 10 0 1120 0 10 10 0 01-20 0", 100.0 * pi),
            ("M0 0A5 5 0 0 1 20 0Z", 50.0 * pi),
            ("M20 0A10 20 90 0 1 -20 0A10 20 90 0 1 20 0Z", 200.0 * pi),
            ("M0 0Q5 15 10 0Z", -50.0),
            ("M0 0Q5 15 10 0T20 0Z", 0.0),
            ("M0 0C0 10 10 10 10 0S20-10 20 0Z", 0.0),
        ] {
            if d.starts_with("M1e1") {
                assert!(check(d).is_err(), "a line has no area");
                continue;
            }
            assert!((area(d) - real).abs() < 0.005 * real.abs().max(20.0), "{d}: {} and not {real}", area(d));
        }
    }

    #[test]
    fn what_cannot_be_drawn_is_refused() {
        let star: String = (0..400).map(|i| format!("L{} {}", if i % 2 == 0 { 0 } else { 1000 }, i * 7919 % 1000)).collect();
        let same = format!("M0 0{}", (1..900).map(|i| format!("H{}H0", i)).collect::<String>() + "V5");
        let many = format!("M0 0{}", "a90 90 0 1 1 1 0".repeat(900));
        let wrong = ["", " ", "L1 1", "M", "M1", "M0 0L1", "M0 0 L1 1 x", "M0 0X1 1", "M0 0L1 1", "M0 0A1 1 0 2 0 5 5", "M0 0L1e9 1V5Z", "M0 0Linf 1V5Z", "M0 0 é", "M0 0Z5 5", "M0 0L. 1"];
        for d in wrong {
            assert!(check(d).is_err(), "{d}");
        }
        assert!(check(&format!("M0 0{star}Z")).unwrap_err().contains("cross"));
        assert!(check(&same).unwrap_err().contains("cross"));
        assert!(check(&many).unwrap_err().contains("curves"));
        assert!(check(&format!("M0 0{}", "l999999 0".repeat(4))).is_err());
    }
}
