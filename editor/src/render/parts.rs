//! What is in one level of detail of a shape, and what the card needs to know of it.

use glam::{Affine3A, Vec2, Vec3};

use crate::model::{Part, Shape, Vertex};

/// What decides how large the textures of a part must be.
#[derive(Clone)]
pub struct PartFacts {
    min: Vec3,
    max: Vec3,
    /// Metres that one repeat of the texture covers.
    pub metres: f32,
    /// Has triangles that take one colour from the picture.
    pub single: bool,
}

/// Do 16 bits suffice for the indices?
pub fn is_short(p: &Part) -> bool {
    p.vertex_count <= 1 << 16
}

/// The points of these parts as first point and count. Parts of one node share them.
pub fn ranges(parts: &[&Part]) -> Vec<(u32, u32)> {
    let mut list: Vec<(u32, u32)> = vec![];
    for p in parts {
        let own = (p.first_vertex, p.vertex_count);
        if !list.contains(&own) {
            list.push(own);
        }
    }
    list
}

pub fn level_bytes(shape: &Shape, detail: i32) -> u64 {
    let parts: Vec<&Part> = shape.parts.iter().filter(|p| p.detail == detail).collect();
    let points: u32 = ranges(&parts).iter().map(|r| r.1).sum();
    let indices = parts.iter().map(|p| {
        let index = if is_short(p) { 2 } else { 4 };
        p.index_count as u64 * index
    });
    points as u64 * size_of::<Vertex>() as u64 + indices.sum::<u64>()
}

pub fn points<'a>(shape: &'a Shape, p: &Part) -> &'a [Vertex] {
    let from = p.first_vertex as usize;
    &shape.vertices()[from..from + p.vertex_count as usize]
}

pub fn corners<'a>(shape: &'a Shape, p: &Part) -> &'a [u32] {
    let from = p.first_index as usize;
    &shape.indices()[from..from + p.index_count as usize]
}

impl PartFacts {
    pub fn of(shape: &Shape, part: &Part) -> Self {
        const LOOKED_AT: usize = 500;
        let points = points(shape, part);
        let used = corners(shape, part);
        let (min, max) = crate::model::bounds(used.iter().map(|i| points[*i as usize].pos.into()));
        let triangles = used.as_chunks::<3>().0;
        let (mut metres, mut single) = (vec![], false);
        for t in triangles
            .iter()
            .step_by((triangles.len() / LOOKED_AT).max(1))
        {
            let c = t.map(|i| &points[i as usize]);
            let p = c.map(|c| Vec3::from(c.pos));
            let uv = c.map(|c| Vec2::from(c.uv));
            let area = (p[1] - p[0]).cross(p[2] - p[0]).length();
            let on_picture = (uv[1] - uv[0]).perp_dot(uv[2] - uv[0]).abs();
            if on_picture > 1e-12 {
                metres.push((area / on_picture).sqrt());
            } else if area > 1e-8 {
                single = true;
            }
        }
        metres.sort_unstable_by(f32::total_cmp);
        // Nearly the largest, with some to spare; one odd triangle does not count.
        let metres = metres.get(metres.len() * 9 / 10).map_or(0.0, |m| m * 1.3);
        Self {
            min,
            max,
            metres,
            single,
        }
    }

    /// From a point in the world to the box around the part, with the part placed by `m`. `local`: that point as the part sees it.
    pub fn distance(&self, m: &Affine3A, local: Vec3, eye: Vec3) -> f32 {
        let near = local.max(self.min).min(self.max);
        (m.transform_point3(near) - eye).length()
    }
}
