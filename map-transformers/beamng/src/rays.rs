//! Finds what a ray hits first, in a tree of boxes around the triangles.

use glam::Vec3A;

struct Node {
    min: Vec3A,
    max: Vec3A,
    /// A leaf holds `count` triangles from `first`; else the children are `first` and the one after it.
    first: u32,
    count: u32,
}

/// A corner and the two sides from it.
struct Triangle {
    a: Vec3A,
    b: Vec3A,
    c: Vec3A,
    number: u32,
}

pub struct Tree {
    nodes: Vec<Node>,
    triangles: Vec<Triangle>,
}

pub struct Hit {
    pub far: f32,
    /// Which triangle, in the order they were given.
    pub triangle: u32,
    /// Weights of its second and third corner.
    pub at: [f32; 2],
}

/// Parallel rays, one for every pixel of a picture.
pub struct Grid {
    /// Where the first one starts.
    pub from: Vec3A,
    /// To the next pixel, and to the next row; square to each other and to `along`.
    pub right: Vec3A,
    pub down: Vec3A,
    pub along: Vec3A,
    pub far: f32,
    pub wide: usize,
    pub high: usize,
}

const LEAF: usize = 4;
const BINS: usize = 12;

struct Item {
    min: Vec3A,
    max: Vec3A,
    middle: Vec3A,
    number: u32,
}

fn area(min: Vec3A, max: Vec3A) -> f32 {
    let d = (max - min).max(Vec3A::ZERO);
    d.x * d.y + d.y * d.z + d.z * d.x
}

fn around(items: &[Item]) -> (Vec3A, Vec3A) {
    let none = (Vec3A::INFINITY, Vec3A::NEG_INFINITY);
    items.iter().fold(none, |a, i| (a.0.min(i.min), a.1.max(i.max)))
}

impl Tree {
    /// Corners, three per triangle.
    pub fn new(corners: impl ExactSizeIterator<Item = Vec3A>) -> Self {
        let corners: Vec<Vec3A> = corners.collect();
        let mut items: Vec<Item> = corners
            .chunks_exact(3)
            .enumerate()
            .map(|(i, t)| {
                let (min, max) = (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2]));
                Item { min, max, middle: (min + max) * 0.5, number: i as u32 }
            })
            .collect();
        let mut nodes = vec![];
        if !items.is_empty() {
            let (min, max) = around(&items);
            nodes.push(Node { min, max, first: 0, count: 0 });
            let mut todo = vec![(0usize, 0usize, items.len())];
            while let Some((node, from, to)) = todo.pop() {
                let own = &mut items[from..to];
                let half = if own.len() <= LEAF { 0 } else { divide(own) };
                if half == 0 {
                    nodes[node].first = from as u32;
                    nodes[node].count = own.len() as u32;
                    continue;
                }
                let child = nodes.len();
                nodes[node].first = child as u32;
                for (a, b) in [(from, from + half), (from + half, to)] {
                    let (min, max) = around(&items[a..b]);
                    nodes.push(Node { min, max, first: 0, count: 0 });
                }
                todo.push((child, from, from + half));
                todo.push((child + 1, from + half, to));
            }
        }
        let triangles = items.iter().map(|i| {
            let t = &corners[3 * i.number as usize..][..3];
            Triangle { a: t[0], b: t[1] - t[0], c: t[2] - t[0], number: i.number }
        });
        Self { nodes, triangles: triangles.collect() }
    }

    /// The nearest triangle within `far` that `counts`, seen from either side.
    pub fn cast(&self, from: Vec3A, along: Vec3A, far: f32, counts: impl Fn(&Hit) -> bool) -> Option<Hit> {
        let mut best: Option<Hit> = None;
        let mut far = far;
        if self.nodes.is_empty() {
            return None;
        }
        let inverse = along.recip();
        let enter = |n: &Node, far: f32| {
            let (a, b) = ((n.min - from) * inverse, (n.max - from) * inverse);
            let near = a.min(b).max_element().max(0.0);
            (near <= a.max(b).min_element().min(far)).then_some(near)
        };
        let mut stack = [(0u32, 0f32); 64];
        let mut top = usize::from(enter(&self.nodes[0], far).is_some());
        while top > 0 {
            top -= 1;
            let (n, near) = stack[top];
            if near > far {
                continue;
            }
            let node = &self.nodes[n as usize];
            if node.count == 0 {
                let [a, b] = [node.first, node.first + 1].map(|c| enter(&self.nodes[c as usize], far).map(|d| (c, d)));
                let (first, second) = match (a, b) {
                    (Some(a), Some(b)) if a.1 > b.1 => (Some(a), Some(b)),
                    _ => (b, a),
                };
                for c in [first, second].into_iter().flatten() {
                    stack[top] = c;
                    top += 1;
                }
                continue;
            }
            for t in &self.triangles[node.first as usize..(node.first + node.count) as usize] {
                let p = along.cross(t.c);
                let det = t.b.dot(p);
                if det.abs() < 1e-12 {
                    continue;
                }
                let s = from - t.a;
                let u = s.dot(p) / det;
                let q = s.cross(t.b);
                let v = along.dot(q) / det;
                let d = t.c.dot(q) / det;
                if u >= -1e-5 && v >= -1e-5 && u + v <= 1.00001 && d >= 0.0 && d < far {
                    let hit = Hit { far: d, triangle: t.number, at: [u, v] };
                    if counts(&hit) {
                        far = d;
                        best = Some(hit);
                    }
                }
            }
        }
        best
    }
}

/// The point of a triangle at a corner and two sides that is nearest to the origin.
fn nearest(a: Vec3A, b: Vec3A, c: Vec3A) -> Vec3A {
    let n = b.cross(c);
    let long = n.length_squared();
    if long > 1e-14 {
        let p = n * (a.dot(n) / long);
        let q = p - a;
        let (u, v) = (q.cross(c).dot(n) / long, b.cross(q).dot(n) / long);
        if u >= 0.0 && v >= 0.0 && u + v <= 1.0 {
            return p;
        }
    }
    let side = |from: Vec3A, along: Vec3A| from + along * (-from.dot(along) / along.length_squared().max(1e-14)).clamp(0.0, 1.0);
    let all = [side(a, b), side(a, c), side(a + b, c - b)];
    all.into_iter().min_by(|a, b| a.length_squared().total_cmp(&b.length_squared())).unwrap_or(a)
}

impl Tree {
    /// Whether anything is within `far` of a point, when all of it is made larger by `scale`.
    pub fn closer(&self, from: Vec3A, scale: Vec3A, far: f32) -> bool {
        if self.nodes.is_empty() {
            return false;
        }
        let most = far * far;
        let is_near = |n: &Node| {
            let off = (n.min - from).max(from - n.max).max(Vec3A::ZERO) * scale;
            off.length_squared() <= most
        };
        let mut stack = [0u32; 64];
        let mut top = usize::from(is_near(&self.nodes[0]));
        while top > 0 {
            top -= 1;
            let node = &self.nodes[stack[top] as usize];
            if node.count == 0 {
                for c in [node.first, node.first + 1] {
                    if is_near(&self.nodes[c as usize]) {
                        stack[top] = c;
                        top += 1;
                    }
                }
                continue;
            }
            let own = &self.triangles[node.first as usize..(node.first + node.count) as usize];
            if own.iter().any(|t| nearest((t.a - from) * scale, t.b * scale, t.c * scale).length_squared() <= most) {
                return true;
            }
        }
        false
    }
}

impl Tree {
    /// What `cast` finds for each of these rays, but much faster: every triangle is drawn into the picture.
    pub fn grid(&self, g: &Grid, counts: impl Fn(&Hit) -> bool) -> Vec<Option<Hit>> {
        let mut out: Vec<Option<Hit>> = (0..g.wide * g.high).map(|_| None).collect();
        let ends = [g.from, g.from + g.right * (g.wide - 1) as f32];
        let ends = ends.into_iter().flat_map(|p| [p, p + g.down * (g.high - 1) as f32]);
        let ends = ends.flat_map(|p| [p, p + g.along * g.far]);
        let none = (Vec3A::INFINITY, Vec3A::NEG_INFINITY);
        let (min, max) = ends.fold(none, |a, p| (a.0.min(p - 0.001), a.1.max(p + 0.001)));
        let (right, down) = (g.right / g.right.length_squared(), g.down / g.down.length_squared());
        let mut todo = vec![0u32; usize::from(!self.nodes.is_empty())];
        while let Some(n) = todo.pop() {
            let node = &self.nodes[n as usize];
            if node.min.cmpgt(max).any() || node.max.cmplt(min).any() {
                continue;
            }
            if node.count == 0 {
                todo.extend([node.first, node.first + 1]);
                continue;
            }
            for t in &self.triangles[node.first as usize..(node.first + node.count) as usize] {
                let p = g.along.cross(t.c);
                let det = t.b.dot(p);
                if det.abs() < 1e-12 {
                    continue;
                }
                let s = g.from - t.a;
                // Each is a value for the first pixel, and how it changes to the right and down.
                let slope = |v: Vec3A| [s.dot(v) / det, g.right.dot(v) / det, g.down.dot(v) / det];
                let (u, v, d) = (slope(p), slope(t.b.cross(g.along)), slope(t.b.cross(t.c)));
                let rows = [Vec3A::ZERO, t.b, t.c].map(|c| (c - s).dot(down));
                let first = (rows[0].min(rows[1]).min(rows[2]) - 0.01).ceil().max(0.0) as usize;
                let last = rows[0].max(rows[1]).max(rows[2]) + 0.01;
                let columns = [Vec3A::ZERO, t.b, t.c].map(|c| (c - s).dot(right));
                let left = columns[0].min(columns[1]).min(columns[2]) - 0.01;
                let end = columns[0].max(columns[1]).max(columns[2]) + 0.01;
                if last < 0.0 || end < 0.0 {
                    continue;
                }
                for y in first..g.high.min(last as usize + 1) {
                    let row = [u, v, d].map(|f| f[0] + f[2] * y as f32);
                    // Where the row enters and leaves the triangle.
                    let (mut low, mut high) = (left.max(0.0), end.min((g.wide - 1) as f32));
                    let sides = [(row[0] + 1e-5, u[1]), (row[1] + 1e-5, v[1]), (1.00001 - row[0] - row[1], -u[1] - v[1])];
                    for (at, change) in sides {
                        if change.abs() < 1e-12 {
                            if at < 0.0 {
                                high = -1.0;
                            }
                        } else if change > 0.0 {
                            low = low.max(-at / change);
                        } else {
                            high = high.min(-at / change);
                        }
                    }
                    if low > high {
                        continue;
                    }
                    for x in low.ceil() as usize..=high as usize {
                        let far = row[2] + d[1] * x as f32;
                        let best = &mut out[y * g.wide + x];
                        if far < 0.0 || far >= best.as_ref().map_or(g.far, |b| b.far) {
                            continue;
                        }
                        let at = [row[0] + u[1] * x as f32, row[1] + v[1] * x as f32];
                        let hit = Hit { far, triangle: t.number, at };
                        if counts(&hit) {
                            *best = Some(hit);
                        }
                    }
                }
            }
        }
        out
    }
}

/// Sorts the items in two groups and returns the size of the first; 0 when they are better left together.
fn divide(items: &mut [Item]) -> usize {
    let none = (Vec3A::INFINITY, Vec3A::NEG_INFINITY);
    let (low, high) = items.iter().fold(none, |a, i| (a.0.min(i.middle), a.1.max(i.middle)));
    let wide = high - low;
    let axis = if wide.x >= wide.y && wide.x >= wide.z { 0 } else if wide.y >= wide.z { 1 } else { 2 };
    let by_half = |items: &mut [Item]| {
        let half = items.len() / 2;
        items.select_nth_unstable_by(half, |a, b| a.middle[axis].total_cmp(&b.middle[axis]));
        half
    };
    if wide[axis] < 1e-6 {
        return if items.len() > 64 { by_half(items) } else { 0 };
    }
    let scale = BINS as f32 / wide[axis];
    let bin = |i: &Item| (((i.middle[axis] - low[axis]) * scale) as usize).min(BINS - 1);
    let mut bins = [(none.0, none.1, 0usize); BINS];
    for i in items.iter() {
        let b = &mut bins[bin(i)];
        *b = (b.0.min(i.min), b.1.max(i.max), b.2 + 1);
    }
    let mut right = [0f32; BINS];
    let mut sum = (none.0, none.1, 0);
    for k in (1..BINS).rev() {
        sum = (sum.0.min(bins[k].0), sum.1.max(bins[k].1), sum.2 + bins[k].2);
        right[k] = area(sum.0, sum.1) * sum.2 as f32;
    }
    let (mut best, mut at) = (f32::MAX, 0);
    let mut sum = (none.0, none.1, 0);
    for k in 1..BINS {
        let b = bins[k - 1];
        sum = (sum.0.min(b.0), sum.1.max(b.1), sum.2 + b.2);
        let cost = area(sum.0, sum.1) * sum.2 as f32 + right[k];
        if sum.2 > 0 && sum.2 < items.len() && cost < best {
            (best, at) = (cost, k);
        }
    }
    if at == 0 {
        return by_half(items);
    }
    let mut half = 0;
    for i in 0..items.len() {
        if bin(&items[i]) < at {
            items.swap(i, half);
            half += 1;
        }
    }
    half
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_point_of_a_triangle() {
        let t = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 1.0, 0.0]].map(Vec3A::from_array);
        let tree = Tree::new(t.into_iter());
        let off = |p: [f32; 3], scale: [f32; 3], is: f32| {
            let (p, scale) = (Vec3A::from_array(p), Vec3A::from_array(scale));
            assert!(tree.closer(p, scale, is + 0.001) && !tree.closer(p, scale, is - 0.001), "{p}");
        };
        off([0.5, 0.2, 0.3], [1.0; 3], 0.3);
        off([-0.3, 0.5, 0.4], [1.0; 3], 0.5);
        off([5.0, 0.0, 0.0], [1.0; 3], 1.0);
        off([5.0, 0.0, 0.0], [0.1, 1.0, 1.0], 0.1);
        off([0.5, 0.2, 0.3], [1.0, 1.0, 2.0], 0.6);
    }

    #[test]
    fn it_finds_what_trying_every_triangle_finds() {
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 40) as f32 / (1 << 24) as f32
        };
        let mut corners = vec![];
        for _ in 0..500 {
            let p = Vec3A::new(next(), next(), next()) * 10.0;
            corners.extend([(); 3].map(|_| p + 3.0 * Vec3A::new(next(), next(), next())));
        }
        let tree = Tree::new(corners.iter().copied());
        let single: Vec<Tree> = corners.chunks(3).map(|t| Tree::new(t.iter().copied())).collect();
        let mut hits = 0;
        for _ in 0..300 {
            let from = Vec3A::new(next(), next(), next()) * 10.0;
            let along = (Vec3A::new(next(), next(), next()) - 0.5).normalize();
            let all = single.iter().enumerate();
            let slow = all.filter_map(|(i, t)| t.cast(from, along, 100.0, |_| true).map(|h| (i as u32, h.far)));
            let slow = slow.min_by(|a, b| a.1.total_cmp(&b.1));
            let fast = tree.cast(from, along, 100.0, |_| true).map(|h| (h.triangle, h.far));
            assert_eq!(fast, slow);
            hits += usize::from(fast.is_some());
        }
        assert!(hits > 50);

        let along = Vec3A::new(0.3, -0.5, 0.8).normalize();
        let right = along.cross(Vec3A::Z).normalize() * 0.21;
        let down = along.cross(right).normalize() * 0.21;
        let from = Vec3A::splat(6.0) - along * 9.0 - right * 25.0 - down * 25.0;
        let g = Grid { from, right, down, along, far: 14.0, wide: 50, high: 50 };
        let odd = |h: &Hit| h.triangle % 3 != 0 || h.at[0] > 0.3;
        let (mut hits, mut other) = (0, 0);
        for (i, own) in tree.grid(&g, odd).into_iter().enumerate() {
            let from = from + right * (i % 50) as f32 + down * (i / 50) as f32;
            let one = tree.cast(from, along, 14.0, odd);
            hits += usize::from(one.is_some());
            let far = |h: &Option<Hit>| h.as_ref().map_or(99.0, |h| h.far);
            // Exactly on an edge rounding decides.
            other += usize::from((far(&own) - far(&one)).abs() > 1e-3);
        }
        assert!(hits > 1000 && other < 4, "{hits} hits, {other} differ");
    }
}
