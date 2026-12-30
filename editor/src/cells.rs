//! Where things are, in squares of the map: what looks around a place, or from a camera, passes over the squares that are too far
//! away as a whole. So it takes as long as there is to see, however large the map grows.

use std::collections::HashMap;

use glam::{Vec3, Vec4, Vec4Swizzles};

/// Side of a square in metres.
const SIDE: f32 = 128.0;
/// What is larger, such as the ground of a tile, would make its square as large as itself.
const LARGE: f32 = 64.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ball {
    pub center: Vec3,
    pub radius: f32,
    /// The distance from which nothing of it is drawn, for a camera in which a metre at one metre is one pixel.
    pub reach: f32,
    /// Number of what is there, for whoever put it in.
    pub what: u32,
}

impl Ball {
    pub fn is_along(&self, from: Vec3, dir: Vec3, far: f32) -> bool {
        let (to, r) = (self.center - from, self.radius);
        let along = to.dot(dir);
        // Not a number must count as a hit here too.
        let misses = along < -r || along - r > far || to.length_squared() - along * along > r * r * 1.001 + 1e-4;
        !misses
    }
}

/// Where a ball lies: square and place in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    cell: u32,
    at: u32,
}

#[derive(Default)]
struct Cell {
    balls: Vec<Ball>,
    min: Vec3,
    max: Vec3,
    /// The greatest of all in it.
    radius: f32,
    reach: f32,
    /// Something was taken out, so the numbers above may be too great.
    loose: bool,
}

#[derive(Default)]
pub struct Cells {
    list: Vec<Cell>,
    by_place: HashMap<(i32, i32), u32>,
}

impl Cell {
    fn grow(&mut self, b: &Ball) {
        // Others wrote these numbers. Comparisons with such a one would lose the bounds of all the rest.
        if !b.center.is_finite() || !b.radius.is_finite() {
            (self.min, self.max) = (Vec3::NEG_INFINITY, Vec3::INFINITY);
            (self.radius, self.reach) = (f32::INFINITY, f32::INFINITY);
            return;
        }
        self.min = self.min.min(b.center - b.radius);
        self.max = self.max.max(b.center + b.radius);
        self.radius = self.radius.max(b.radius);
        self.reach = self.reach.max(b.reach);
    }

    fn empty(&mut self) {
        (self.min, self.max) = (Vec3::MAX, Vec3::MIN);
        (self.radius, self.reach) = (0.0, 0.0);
    }

    /// Metres from a point to the nearest that anything in it can be.
    fn distance(&self, from: Vec3) -> f32 {
        (from.max(self.min).min(self.max) - from).length()
    }
}

impl Cells {
    pub fn insert(&mut self, ball: Ball) -> Spot {
        let place = |v: f32| (v / SIDE).floor() as i32;
        let place = match ball.radius <= LARGE && ball.center.is_finite() {
            true => (place(ball.center.x), place(ball.center.y)),
            false => (i32::MAX, i32::MAX),
        };
        let cell = *self.by_place.entry(place).or_insert_with(|| {
            let mut new = Cell::default();
            new.empty();
            self.list.push(new);
            self.list.len() as u32 - 1
        });
        let c = &mut self.list[cell as usize];
        c.grow(&ball);
        c.balls.push(ball);
        Spot { cell, at: c.balls.len() as u32 - 1 }
    }

    /// Gives which other one lies in its spot from now on.
    #[must_use]
    pub fn remove(&mut self, spot: Spot) -> Option<u32> {
        let c = &mut self.list[spot.cell as usize];
        c.balls.swap_remove(spot.at as usize);
        c.loose = true;
        c.balls.get(spot.at as usize).map(|b| b.what)
    }

    /// After changes: the squares become as small as what is left in them.
    pub fn tighten(&mut self) {
        for c in self.list.iter_mut().filter(|c| c.loose) {
            c.empty();
            let balls = std::mem::take(&mut c.balls);
            balls.iter().for_each(|b| c.grow(b));
            (c.balls, c.loose) = (balls, false);
        }
    }

    /// Calls `found` with everything that is at least partly inside these planes. `too_far` says of a distance, a radius and a reach whether
    /// a whole square can be left out: nothing in it is nearer, larger or reaches further.
    pub fn inside(
        &self,
        planes: &[Vec4; 6],
        eye: Vec3,
        too_far: impl Fn(f32, f32, f32) -> bool,
        mut found: impl FnMut(&Ball),
    ) {
        for c in &self.list {
            let out = |n: &Vec4| {
                let far = Vec3::select(n.xyz().cmpge(Vec3::ZERO), c.max, c.min);
                n.xyz().dot(far) + n.w < 0.0
            };
            if c.balls.is_empty() || too_far(c.distance(eye), c.radius, c.reach) || planes.iter().any(out) {
                continue;
            }
            for b in &c.balls {
                if !planes.iter().any(|n| n.xyz().dot(b.center) + n.w < -b.radius) {
                    found(b);
                }
            }
        }
    }

    /// Everything that a line of sight may touch in its first `far` metres. `dir` has length 1.
    pub fn along(&self, from: Vec3, dir: Vec3, far: f32) -> impl Iterator<Item = &Ball> {
        let turned = dir.recip();
        let near = move |c: &&Cell| {
            let (a, b) = ((c.min - from) * turned, (c.max - from) * turned);
            // Not a number, for a line in the plane of a side, must count as a hit.
            let misses = a.min(b).max_element().max(0.0) > a.max(b).min_element().min(far) * 1.000_01 + 1e-3;
            !c.balls.is_empty() && !misses
        };
        let balls = self.list.iter().filter(near).flat_map(|c| &c.balls);
        balls.filter(move |b| b.is_along(from, dir, far))
    }

    /// Everything that comes within `radius` of (x, y), at any height.
    pub fn around(&self, x: f32, y: f32, radius: f32) -> impl Iterator<Item = &Ball> {
        let near = move |c: &&Cell| {
            let near = Vec3::new(x, y, 0.0).max(c.min).min(c.max);
            !c.balls.is_empty() && (near.x - x).hypot(near.y - y) <= radius
        };
        let balls = self.list.iter().filter(near).flat_map(|c| &c.balls);
        balls.filter(move |b| (b.center.x - x).hypot(b.center.y - y) <= b.radius + radius)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same numbers every time, and no two alike.
    fn numbers() -> impl FnMut(f32) -> f32 {
        let mut state = 7u64;
        move |most| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 40) as f32 / (1u64 << 24) as f32 * most
        }
    }

    #[test]
    fn finds_the_same_as_looking_at_all_of_them() {
        let mut next = numbers();
        let mut cells = Cells::default();
        let mut all: Vec<Option<(Ball, Spot)>> = vec![];
        for what in 0..3000 {
            let center = Vec3::new(next(3000.0) - 1500.0, next(3000.0) - 1500.0, next(40.0));
            let radius = if what % 50 == 0 { next(500.0) } else { next(12.0) };
            let ball = Ball { center, radius, reach: radius / 10.0, what };
            all.push(Some((ball, cells.insert(ball))));
        }
        for what in (0..3000).step_by(3) {
            let (_, spot) = all[what].take().unwrap();
            if let Some(moved) = cells.remove(spot) {
                all[moved as usize].as_mut().unwrap().1 = spot;
            }
        }
        cells.tighten();
        let left: Vec<Ball> = all.iter().flatten().map(|b| b.0).collect();
        for _ in 0..50 {
            let (x, y, r) = (next(3000.0) - 1500.0, next(3000.0) - 1500.0, next(200.0));
            let mut found: Vec<u32> = cells.around(x, y, r).map(|b| b.what).collect();
            found.sort_unstable();
            let near = |b: &&Ball| (b.center.x - x).hypot(b.center.y - y) <= b.radius + r;
            assert_eq!(found, left.iter().filter(near).map(|b| b.what).collect::<Vec<_>>());

            let eye = Vec3::new(x, y, 20.0);
            let turn = next(6.28);
            let camera = crate::render::Camera {
                eye,
                at: eye + Vec3::new(turn.cos(), turn.sin(), -0.1),
                fov: 60.0,
                flat: None,
            };
            let planes = camera.planes(1.6);
            let too_far = |d: f32, _: f32, reach: f32| d > reach * 900.0;
            let mut found = vec![];
            cells.inside(&planes, eye, too_far, |b| found.extend((!too_far(b.center.distance(eye), b.radius, b.reach)).then_some(b.what)));
            found.sort_unstable();
            let seen = |b: &&Ball| {
                planes.iter().all(|n| n.xyz().dot(b.center) + n.w >= -b.radius)
                    && b.center.distance(eye) <= b.reach * 900.0
            };
            assert_eq!(found, left.iter().filter(seen).map(|b| b.what).collect::<Vec<_>>());
            assert!(!found.is_empty());

            for dir in [camera.axes().2, Vec3::X, -Vec3::Z] {
                let mut found: Vec<u32> = cells.along(eye, dir, 700.0).map(|b| b.what).collect();
                found.sort_unstable();
                let touched = |b: &&Ball| b.is_along(eye, dir, 700.0);
                assert_eq!(found, left.iter().filter(touched).map(|b| b.what).collect::<Vec<_>>());
            }
        }
    }
}
