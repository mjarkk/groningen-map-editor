//! Joining triangles into indexed surfaces, and making versions of them with fewer triangles.

use glam::Vec3;
use meshopt::{SimplifyOptions, VertexDataAdapter};

use crate::cdae::{Surface, Vertex};
use crate::util::FastMap;

/// Pixels that a thing of one metre covers at one metre: 1440 lines, 65 degrees, mesh quality "High". The game may count
/// up to three times as much, and then shows the finer levels for longer.
pub const SCREEN: f32 = 1440.0 / (2.0 * 0.637_07) * 1.5;

/// Number of a level that takes over from the one before it when the box of a model is this far away.
pub fn detail_beyond(radius: f32, distance: f32) -> i32 {
    (SCREEN * radius / distance).round().max(3.0) as i32
}

fn bits(v: &Vertex) -> [u32; 8] {
    let (p, n, t) = (v.pos, v.normal, v.uv);
    [p.x, p.y, p.z, n.x, n.y, n.z, t.x, t.y].map(|f| (f + 0.0).to_bits())
}

/// Equal corners become one vertex.
pub fn index(material: usize, corners: impl Iterator<Item = Vertex>) -> Surface {
    let mut known: FastMap<[u32; 8], u32> = FastMap::default();
    let mut s = Surface { material, ..Default::default() };
    for v in corners {
        let next = s.vertices.len() as u32;
        let i = *known.entry(bits(&v)).or_insert(next);
        if i == next {
            s.vertices.push(v);
        }
        s.indices.push(i);
    }
    s
}

/// In the order that a graphics card likes, without the vertices that nothing uses.
pub fn tidy(s: &Surface) -> Surface {
    let order = meshopt::optimize_vertex_cache(&s.indices, s.vertices.len());
    let mut new = vec![u32::MAX; s.vertices.len()];
    let mut vertices = Vec::with_capacity(s.vertices.len());
    let indices = order
        .iter()
        .map(|&i| {
            let n = &mut new[i as usize];
            if *n == u32::MAX {
                *n = vertices.len() as u32;
                vertices.push(s.vertices[i as usize]);
            }
            *n
        })
        .collect();
    Surface { material: s.material, vertices, indices }
}

fn points(p: &[Vec3]) -> VertexDataAdapter<'_> {
    VertexDataAdapter::new(bytemuck::cast_slice(p), size_of::<Vec3>(), 0).expect("three floats each")
}

/// Fewer triangles that lie no further than `error` metres from the old ones, with textures and light in place.
pub fn simplify(s: &Surface, error: f32) -> Surface {
    if s.indices.len() < 30 {
        return s.clone();
    }
    let place: Vec<Vec3> = s.vertices.iter().map(|v| v.pos).collect();
    let first = s.vertices[0].uv;
    let other: Vec<f32> = s
        .vertices
        .iter()
        .flat_map(|v| [v.uv.x - first.x, v.uv.y - first.y, v.normal.x, v.normal.y, v.normal.z])
        .collect();
    let weights = [error * 8.0, error * 8.0, error * 1.5, error * 1.5, error * 1.5];
    let indices = meshopt::simplify::simplify_with_attributes_and_locks(
        &s.indices,
        &points(&place),
        &other,
        &weights,
        5 * size_of::<f32>(),
        &vec![false; place.len()],
        0,
        error,
        SimplifyOptions::ErrorAbsolute | SimplifyOptions::Prune,
        None,
    );
    Surface { material: s.material, vertices: s.vertices.clone(), indices }
}

/// The same for a bare shape without materials. Points for which `stays` holds do not move.
pub fn simplify_bare(place: &[Vec3], indices: &[u32], error: f32, stays: &[bool], options: SimplifyOptions) -> Vec<u32> {
    if indices.is_empty() {
        return vec![];
    }
    meshopt::simplify::simplify_with_locks(
        indices,
        &points(place),
        stays,
        0,
        error,
        SimplifyOptions::ErrorAbsolute | options,
        None,
    )
}

/// Corners to points, equal when they fall in the same box of this size.
pub fn weld(corners: impl Iterator<Item = Vec3>, step: f32) -> (Vec<Vec3>, Vec<u32>) {
    let mut known: FastMap<[i32; 3], u32> = FastMap::default();
    let (mut place, mut indices) = (vec![], vec![]);
    for p in corners {
        let next = place.len() as u32;
        let i = *known.entry((p / step).round().as_ivec3().to_array()).or_insert(next);
        if i == next {
            place.push(p);
        }
        indices.push(i);
    }
    let whole = indices.chunks_exact(3).filter(|t| t[0] != t[1] && t[1] != t[2] && t[0] != t[2]);
    let indices = whole.flatten().copied().collect();
    (place, indices)
}
