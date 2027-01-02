//! Lines around areas, in millimetres with y down as in a design. Uses only what every computer calculates alike: no sines of the system, and no powers.

use super::Shape;

pub type Point = [f64; 2];
pub type Contour = Vec<Point>;

const TURN: f64 = std::f64::consts::TAU;

pub fn add(a: Point, b: Point) -> Point {
    [a[0] + b[0], a[1] + b[1]]
}

pub fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

pub fn scale(a: Point, by: f64) -> Point {
    [a[0] * by, a[1] * by]
}

pub fn cross(a: Point, b: Point) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

pub fn length(a: Point) -> f64 {
    dot(a, a).sqrt()
}

/// Sine and cosine of degrees, exact for a quarter of a turn.
pub fn sine(degrees: f64) -> (f64, f64) {
    let degrees = degrees.rem_euclid(360.0);
    let quarters = (degrees / 90.0).floor();
    let rest = degrees - quarters * 90.0;
    let (s, c) = if rest == 0.0 { (0.0, 1.0) } else { libm::sincos(rest * TURN / 360.0) };
    match quarters as u8 {
        0 | 4 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Clockwise as one sees it, since y goes down.
pub fn turned(p: Point, (sin, cos): (f64, f64)) -> Point {
    [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos]
}

/// Adds the points of a curve from `from`, without `from` itself. Nowhere is it further than `off` from the real one.
pub fn curve(to: &mut Contour, from: Point, [a, b, end]: [Point; 3], off: f64) {
    let bend = |p: Point, q: Point, r: Point| length([p[0] - 2.0 * q[0] + r[0], p[1] - 2.0 * q[1] + r[1]]);
    let most = bend(from, a, b).max(bend(a, b, end));
    let parts = (0.75 * most / off).sqrt().ceil().clamp(1.0, 64.0);
    for i in 1..parts as usize {
        let t = i as f64 / parts;
        let u = 1.0 - t;
        let part = |k: usize| {
            u * u * u * from[k] + 3.0 * u * u * t * a[k] + 3.0 * u * t * t * b[k] + t * t * t * end[k]
        };
        to.push([part(0), part(1)]);
    }
    to.push(end);
}

/// Parts of an arc of so many radians. Its middle is never further than `off` from the real one.
fn parts(radius: f64, sweep: f64, off: f64) -> usize {
    (sweep / (8.0 * off / radius).sqrt().min(TURN / 8.0)).ceil().clamp(1.0, 256.0) as usize
}

fn ellipse([rx, ry]: [f64; 2], off: f64) -> Contour {
    let n = parts(rx.max(ry), TURN, off).next_multiple_of(4);
    let at = |i: usize| {
        let (s, c) = sine(360.0 * i as f64 / n as f64);
        [rx * (1.0 + c), ry * (1.0 + s)]
    };
    (0..n).map(at).collect()
}

/// What is left of a convex contour when all its sides move `by` inward: nothing when that is too much.
pub fn inset(contour: &Contour, by: f64) -> Contour {
    let mut left = contour.clone();
    for (i, &p) in contour.iter().enumerate() {
        let side = sub(contour[(i + 1) % contour.len()], p);
        let side = scale(side, 1.0 / length(side));
        left = half(&left, |q| cross(side, sub(q, p)) - by);
    }
    left
}

/// The part of a contour where `inside` is not below zero. That must be a straight border.
fn half(contour: &[Point], inside: impl Fn(Point) -> f64) -> Contour {
    let mut left = vec![];
    for (i, &p) in contour.iter().enumerate() {
        let q = contour[(i + 1) % contour.len()];
        let (a, b) = (inside(p), inside(q));
        if a >= 0.0 {
            left.push(p);
        }
        if (a > 0.0 && b < 0.0) || (a < 0.0 && b > 0.0) {
            left.push(add(p, scale(sub(q, p), a / (a - b))));
        }
    }
    left
}

/// Only what lies within `half_size` of the origin, so that no number is too large for what comes after.
pub fn within(contour: &[Point], [w, h]: [f64; 2]) -> Contour {
    if contour.iter().all(|p| p[0].abs() <= w && p[1].abs() <= h) {
        return contour.to_vec();
    }
    let mut left = half(contour, |p| w - p[0]);
    left = half(&left, |p| w + p[0]);
    left = half(&left, |p| h - p[1]);
    half(&left, |p| h + p[1])
}

/// How much is cut off both sides of each corner, for a radius of 1.
fn cuts(corners: &Contour) -> Vec<f64> {
    let n = corners.len();
    let cut = |i: usize| {
        let p = corners[i];
        let (a, b) = (sub(p, corners[(i + n - 1) % n]), sub(corners[(i + 1) % n], p));
        // The tangent of half the angle by which the line turns there.
        cross(a, b) / (length(a) * length(b) + dot(a, b))
    };
    (0..n).map(cut).collect()
}

/// The largest radius that fits everywhere, up to `radius`.
fn fitting(corners: &Contour, radius: f64) -> f64 {
    let cuts = cuts(corners);
    let n = corners.len();
    let most = |i: usize| length(sub(corners[(i + 1) % n], corners[i])) / (cuts[i] + cuts[(i + 1) % n]);
    (0..n).map(most).fold(radius, f64::min)
}

fn rounded(corners: &Contour, radius: f64, off: f64) -> Contour {
    let radius = fitting(corners, radius);
    if radius <= 0.0 {
        return corners.clone();
    }
    let n = corners.len();
    let cuts = cuts(corners);
    let mut all = vec![];
    for (i, &p) in corners.iter().enumerate() {
        let along = sub(p, corners[(i + n - 1) % n]);
        let along = scale(along, 1.0 / length(along));
        let start = sub(p, scale(along, cuts[i] * radius));
        let middle = add(start, scale([-along[1], along[0]], radius));
        let sweep = 2.0 * libm::atan(cuts[i]);
        let parts = parts(radius, sweep, off);
        for k in 0..=parts {
            let turn = libm::sincos(sweep * k as f64 / parts as f64);
            all.push(add(middle, turned(sub(start, middle), turn)));
        }
    }
    all
}

/// The corners, clockwise as one sees them, and the radius. None for an ellipse.
fn corners(shape: Shape, [w, h]: [f64; 2]) -> Option<(Contour, f64)> {
    Some(match shape {
        Shape::Ellipse {} => return None,
        Shape::Rect { radius } => (vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]], radius),
        Shape::Triangle { radius, down: false } => (vec![[w / 2.0, 0.0], [w, h], [0.0, h]], radius),
        Shape::Triangle { radius, down: true } => (vec![[0.0, 0.0], [w, 0.0], [w / 2.0, h]], radius),
        Shape::Diamond { radius } => (vec![[w / 2.0, 0.0], [w, h / 2.0], [w / 2.0, h], [0.0, h / 2.0]], radius),
        Shape::Octagon {} => {
            // All sides are equally long when it is as wide as it is high.
            let part = 1.0 - std::f64::consts::FRAC_1_SQRT_2;
            let (x, y) = (w * part, h * part);
            let all = vec![[x, 0.0], [w - x, 0.0], [w, y], [w, h - y], [w - x, h], [x, h], [0.0, h - y], [0.0, y]];
            (all, 0.0)
        }
        Shape::Pointer { tip, radius } if tip < w => {
            (vec![[0.0, 0.0], [w - tip, 0.0], [w, h / 2.0], [w - tip, h], [0.0, h]], radius)
        }
        Shape::Pointer { radius, .. } => (vec![[0.0, 0.0], [w, h / 2.0], [0.0, h]], radius),
    })
}

/// To be filled by the rule `evenodd`. With a `line` only its edge is, and then the second contour is the inside.
pub fn shape(shape: Shape, size: [f64; 2], line: Option<f64>, off: f64) -> Vec<Contour> {
    let line = line.filter(|l| *l < size[0].min(size[1]) / 2.0);
    let Some((corners, radius)) = corners(shape, size) else {
        let radii = size.map(|s| s / 2.0);
        let mut all = vec![ellipse(radii, off)];
        if let Some(line) = line {
            let inner = ellipse(radii.map(|r| r - line), off);
            all.push(inner.into_iter().map(|p| add(p, [line, line])).collect());
        }
        return all;
    };
    // A point of no length would be a side without a direction.
    let corners = without_doubles(corners);
    let radius = fitting(&corners, radius);
    let mut all = vec![rounded(&corners, radius, off)];
    if let Some(line) = line {
        let inner = without_doubles(inset(&corners, line));
        if inner.len() > 2 {
            all.push(rounded(&inner, radius - line, off));
        }
    }
    all
}

fn without_doubles(mut contour: Contour) -> Contour {
    let same = |a: Point, b: Point| length(sub(a, b)) < 1e-6;
    contour.dedup_by(|a, b| same(*a, *b));
    while contour.len() > 1 && same(contour[0], contour[contour.len() - 1]) {
        contour.pop();
    }
    contour
}

/// Points up, in a circle around the origin that is `across` wide, so that it stays in there however it is turned. Its head is filled and swept back a
/// little, as on the signs of the RVV.
pub fn arrow(across: f64, shaft: f64) -> Contour {
    let half = shaft / 2.0;
    let wing = (0.2 + 1.1 * shaft).min(0.5);
    let side = [[wing, 1.4 * wing], [half, 1.4 * wing - 0.2 * (wing - half)], [half, 1.0]];
    let mirrored = side.iter().rev().map(|p| [-p[0], p[1]]);
    let all: Contour = std::iter::once([0.0, 0.0]).chain(side).chain(mirrored).map(|p| [p[0], p[1] - 0.5]).collect();
    let reach = all.iter().map(|p| length(*p)).fold(0.0, f64::max);
    all.into_iter().map(|p| scale(p, across / 2.0 / reach)).collect()
}
