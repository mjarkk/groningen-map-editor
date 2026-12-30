use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use glam::{Affine3A, Vec3};
use parking_lot::Mutex;
use rayon::prelude::*;

use crate::model::{Object, Shape, World};

struct Node {
    min: Vec3,
    max: Vec3,
    /// Leaf: first triangle. Branch: index of the right child; the left one follows the node itself.
    at: u32,
    count: u32,
}

/// Ray lookup over the finest visible triangles of a shape. The corners stay in the shape.
pub struct Bvh {
    nodes: Vec<Node>,
    /// Part, and number inside it.
    triangles: Vec<(u32, u32)>,
}

/// Place for the ray lookup of a shape. It is made when it is needed; those not used for the longest time go when all of them
/// together become too large. The city has a hundred million triangles, and work moves from place to place.
#[derive(Default)]
pub struct Lookup {
    tree: Mutex<Option<Arc<Bvh>>>,
    used: AtomicU64,
}

/// Bytes of all lookups together.
const MOST: usize = 256 << 20;

struct Kept {
    list: Vec<(Weak<Lookup>, usize)>,
    bytes: usize,
}

static KEPT: Mutex<Kept> = Mutex::new(Kept {
    list: vec![],
    bytes: 0,
});
static CLOCK: AtomicU64 = AtomicU64::new(0);

impl Lookup {
    pub fn get(self: &Arc<Self>, shape: &Shape) -> Arc<Bvh> {
        let now = CLOCK.fetch_add(1, Ordering::Relaxed);
        self.used.store(now, Ordering::Relaxed);
        let mut tree = self.tree.lock();
        if let Some(t) = &*tree {
            return t.clone();
        }
        let made = Arc::new(Bvh::build(shape));
        *tree = Some(made.clone());
        drop(tree);
        KEPT.lock().add(self, made.bytes(), MOST);
        made
    }
}

impl Kept {
    fn add(&mut self, new: &Arc<Lookup>, bytes: usize, most: usize) {
        self.list.push((Arc::downgrade(new), bytes));
        self.bytes += bytes;
        if self.bytes <= most {
            return;
        }
        let used = |l: &Weak<Lookup>| l.upgrade().map(|l| l.used.load(Ordering::Relaxed));
        self.list
            .sort_by_cached_key(|(l, _)| std::cmp::Reverse(used(l)));
        self.bytes = 0;
        // Room for a while, so that this is not done for every new one.
        self.list.retain(|(l, bytes)| {
            let Some(l) = l.upgrade() else {
                return false;
            };
            let stays = self.bytes + bytes <= most / 4 * 3;
            match stays {
                true => self.bytes += bytes,
                false => *l.tree.lock() = None,
            }
            stays
        });
    }
}

impl Bvh {
    pub fn build(shape: &Shape) -> Self {
        let finest = shape.finest();
        let mut triangles = Vec::with_capacity(shape.triangles() as usize);
        for (k, p) in shape
            .parts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.detail == finest)
        {
            triangles.extend((0..p.index_count / 3).map(|t| (shape.triangle(p, t), (k as u32, t))));
        }
        let mut bvh = Self {
            nodes: Vec::with_capacity(triangles.len() / 2 + 1),
            triangles: vec![],
        };
        if !triangles.is_empty() {
            bvh.split(&mut triangles, 0);
        }
        bvh.nodes.shrink_to_fit();
        bvh.triangles = triangles.into_iter().map(|t| t.1).collect();
        bvh
    }

    fn bytes(&self) -> usize {
        self.nodes.len() * size_of::<Node>() + self.triangles.len() * size_of::<(u32, u32)>()
    }

    /// `from`: number of the first of these triangles.
    fn split(&mut self, triangles: &mut [([Vec3; 3], (u32, u32))], from: usize) {
        let (mut min, mut max) = (Vec3::MAX, Vec3::MIN);
        for (t, _) in &*triangles {
            for p in t {
                min = min.min(*p);
                max = max.max(*p);
            }
        }
        let me = self.nodes.len();
        self.nodes.push(Node {
            min,
            max,
            at: from as u32,
            count: triangles.len() as u32,
        });
        if triangles.len() <= 6 {
            return;
        }
        let size = max - min;
        let axis = match () {
            _ if size.x >= size.y && size.x >= size.z => 0,
            _ if size.y >= size.z => 1,
            _ => 2,
        };
        let middle = triangles.len() / 2;
        let key = |t: &[Vec3; 3]| t[0][axis] + t[1][axis] + t[2][axis];
        triangles.select_nth_unstable_by(middle, |a, b| key(&a.0).total_cmp(&key(&b.0)));
        let (left, right) = triangles.split_at_mut(middle);
        self.split(left, from);
        self.nodes[me].at = self.nodes.len() as u32;
        self.nodes[me].count = 0;
        self.split(right, from + middle);
    }

    /// Nearest hit as (distance in units of `dir`, triangle, part). Hits both faces of a triangle.
    fn cast(
        &self,
        shape: &Shape,
        from: Vec3,
        dir: Vec3,
        mut far: f32,
    ) -> Option<(f32, [Vec3; 3], u32)> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = dir.recip();
        let mut best = None;
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let n = &self.nodes[i];
            let (a, b) = ((n.min - from) * inv, (n.max - from) * inv);
            let enter = a.min(b).max_element().max(0.0);
            // NaN (ray inside a flat box's plane) must count as a hit.
            if enter > a.max(b).min_element().min(far) * 1.000_01 + 1e-6 {
                continue;
            }
            if n.count == 0 {
                stack.push(n.at as usize);
                stack.push(i + 1);
                continue;
            }
            for (part, nth) in &self.triangles[n.at as usize..(n.at + n.count) as usize] {
                let t = shape.triangle(&shape.parts[*part as usize], *nth);
                if let Some(d) = hit_triangle(from, dir, &t).filter(|d| *d < far) {
                    far = d;
                    best = Some((d, t, *part));
                }
            }
        }
        best
    }
}

fn hit_triangle(from: Vec3, dir: Vec3, t: &[Vec3; 3]) -> Option<f32> {
    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
    let p = dir.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let s = (from - t[0]) / det;
    let u = s.dot(p);
    let q = s.cross(e1);
    let v = dir.dot(q);
    let d = e2.dot(q);
    (u >= -1e-5 && v >= -1e-5 && u + v <= 1.000_01 && d >= 0.0).then_some(d)
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub object: u64,
    pub part: usize,
    pub material: String,
    pub distance: f32,
    pub pos: Vec3,
    pub normal: Vec3,
}

struct Item {
    object: Arc<Object>,
    shape: Arc<Shape>,
    lookup: Arc<Bvh>,
    inverse: Affine3A,
    center: Vec3,
    radius: f32,
}

/// Placed shapes prepared for many rays in one area.
pub struct Caster {
    items: Vec<Item>,
}

impl Caster {
    /// Shapes that reach within `radius` metres of (x, y), at any height.
    pub fn around(
        world: &World,
        x: f32,
        y: f32,
        radius: f32,
        keep: impl Fn(&Object) -> bool,
    ) -> Self {
        let items: Vec<_> = world
            .objects
            .values()
            .filter(|o| o.shape.is_some() && keep(o))
            .filter_map(|o| {
                let shape = world.shape_of(o)?;
                let (c, r) = world.sphere(o);
                ((c.x - x).hypot(c.y - y) <= r + radius)
                    .then(|| (o.clone(), shape.clone(), o.transform().inverse(), c, r))
            })
            .collect();
        let items = items
            .into_par_iter()
            .map(|(object, shape, inverse, center, radius)| Item {
                lookup: shape.lookup.get(&shape),
                object,
                shape,
                inverse,
                center,
                radius,
            });
        Self {
            items: items.collect(),
        }
    }

    pub fn cast(
        &self,
        from: Vec3,
        dir: Vec3,
        far: f32,
        keep: impl Fn(&Object) -> bool,
    ) -> Option<Hit> {
        let dir = dir.normalize();
        let mut best: Option<Hit> = None;
        let mut far = far;
        for i in &self.items {
            let (o, shape, inverse) = (&i.object, &i.shape, &i.inverse);
            let (c, r) = (&i.center, &i.radius);
            let to = *c - from;
            let along = to.dot(dir);
            if along < -r
                || along - r > far
                || to.length_squared() - along * along > r * r * 1.001 + 1e-4
            {
                continue;
            }
            if !keep(o) {
                continue;
            }
            let (lf, ld) = (
                inverse.transform_point3(from),
                inverse.transform_vector3(dir),
            );
            if let Some((d, t, part)) = i.lookup.cast(shape, lf, ld, far) {
                far = d;
                let normal = (inverse.matrix3.transpose() * (t[1] - t[0]).cross(t[2] - t[0]))
                    .normalize_or(Vec3::Z);
                best = Some(Hit {
                    object: o.id,
                    part: part as usize,
                    material: shape.parts[part as usize].material.clone(),
                    distance: d,
                    pos: from + dir * d,
                    normal,
                });
            }
        }
        best
    }

    /// Highest surface at or below `z`.
    pub fn below(&self, x: f32, y: f32, z: f32, keep: impl Fn(&Object) -> bool) -> Option<Hit> {
        self.cast(Vec3::new(x, y, z), -Vec3::Z, 500.0, keep)
    }
}

pub fn inside(polygon: &[[f32; 2]], x: f32, y: f32) -> bool {
    let mut odd = false;
    let mut j = polygon.len().wrapping_sub(1);
    for i in 0..polygon.len() {
        let ([xi, yi], [xj, yj]) = (polygon[i], polygon[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            odd = !odd;
        }
        j = i;
    }
    odd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Part, Vertex};

    #[test]
    fn ray_finds_the_nearest_of_many_triangles() {
        let mut vertices = vec![];
        for k in 0..100 {
            for (x, y) in [(0., 0.), (1., 0.), (0., 1.)] {
                vertices.push(Vertex {
                    pos: [x + (k % 10) as f32, y, k as f32],
                    ..Default::default()
                });
            }
        }
        let indices: Vec<u32> = (0..300).collect();
        let part = Part {
            node: "a".into(),
            detail: 2,
            material: "m".into(),
            first_vertex: 0,
            vertex_count: 300,
            first_index: 0,
            index_count: 300,
        };
        let s = Shape::new("s".into(), vec![part], vertices, indices, false, None, None);
        let b = Bvh::build(&s);
        let (d, t, _) = b
            .cast(&s, Vec3::new(3.2, 0.2, 55.5), -Vec3::Z, 1e9)
            .unwrap();
        assert_eq!((d, t[0].z), (2.5, 53.0));
        assert!(
            b.cast(&s, Vec3::new(30., 0.2, 55.5), -Vec3::Z, 1e9)
                .is_none()
        );
    }

    #[test]
    fn lookups_unused_for_the_longest_time_go_first() {
        let mut kept = Kept {
            list: vec![],
            bytes: 0,
        };
        let new = |used: u64| {
            let tree = Bvh {
                nodes: vec![],
                triangles: vec![],
            };
            Arc::new(Lookup {
                tree: Mutex::new(Some(Arc::new(tree))),
                used: AtomicU64::new(used),
            })
        };
        let all: Vec<_> = (0..5).map(new).collect();
        for l in &all[..4] {
            kept.add(l, 30, 120);
        }
        all[0].used.store(9, Ordering::Relaxed);
        kept.add(&all[4], 30, 120);
        let left: Vec<bool> = all.iter().map(|l| l.tree.lock().is_some()).collect();
        assert_eq!(left, [true, false, false, true, true]);
        assert_eq!((kept.bytes, kept.list.len()), (90, 3));
    }

    #[test]
    fn point_in_polygon() {
        let l = [[0., 0.], [4., 0.], [4., 1.], [1., 1.], [1., 4.], [0., 4.]];
        assert!(inside(&l, 0.5, 3.0) && inside(&l, 3.0, 0.5) && !inside(&l, 3.0, 3.0));
    }
}
