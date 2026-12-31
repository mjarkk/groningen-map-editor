//! Versions of a mesh for far away.

use std::collections::HashMap;

use glam::{Mat3, Vec3};
use meshopt::{SimplifyOptions, VertexDataAdapter, simplify_with_attributes_and_locks};

use crate::build::Triangle;
use crate::model::Vertex;
use crate::render::{MESH_QUALITY, SCREEN_HEIGHT};

/// Screen height in pixels over what it shows at one metre, at 65 degrees.
const SCREEN: f32 = SCREEN_HEIGHT / (2.0 * 0.637_070_3) * MESH_QUALITY;
/// Loose parts thinner than this many pixels on the screen can go without a visible jump.
const THINNEST: f32 = 0.75;

/// Detail number of a level that is in use until the nearest point of a shape is `distance` metres away.
pub fn detail_at(radius: f32, distance: f32) -> i32 {
    ((SCREEN * radius / (radius + distance)) as i32).max(2)
}

/// The other way round: how many metres from the middle of a shape a level with this detail number is in use.
pub fn in_use_until(radius: f32, detail: i32) -> f32 {
    SCREEN * radius / detail as f32
}

/// From how far a loose part this thick cannot be seen any more.
pub fn seen_until(thickness: f32) -> f32 {
    thickness * SCREEN / MESH_QUALITY / THINNEST
}

fn pos(v: &Vertex) -> Vec3 {
    Vec3::from(v.pos)
}

/// Fewer triangles that nowhere lie further than `error` metres from the old ones. The outline stays exactly as it is, so
/// that neighbouring pieces still meet; borders between materials move on both sides alike.
pub fn simplify(list: &[(usize, Triangle)], error: f32) -> Vec<(usize, Triangle)> {
    let mut number: HashMap<(usize, [u8; 24]), u32> = HashMap::new();
    let (mut vertices, mut materials): (Vec<Vertex>, Vec<usize>) = (vec![], vec![]);
    let mut indices = Vec::with_capacity(list.len() * 3);
    for (material, t) in list {
        for v in t {
            indices.push(
                *number
                    .entry((*material, bytemuck::cast(*v)))
                    .or_insert_with(|| {
                        vertices.push(*v);
                        materials.push(*material);
                        vertices.len() as u32 - 1
                    }),
            );
        }
    }
    let Some(first) = vertices.first().map(|v| v.uv) else {
        return vec![];
    };
    let uv: Vec<f32> = vertices
        .iter()
        .flat_map(|v| [v.uv[0] - first[0], v.uv[1] - first[1]])
        .collect();
    // A tenth of a texture repeat out of place counts as much as the whole error.
    let weight = [error * 10.0; 2];
    let data: &[u8] = bytemuck::cast_slice(&vertices);
    let Ok(points) = VertexDataAdapter::new(data, size_of::<Vertex>(), 0) else {
        return list.to_vec();
    };
    let left = simplify_with_attributes_and_locks(
        &indices,
        &points,
        &uv,
        &weight,
        2,
        &vec![false; vertices.len()],
        0,
        error,
        SimplifyOptions::LockBorder | SimplifyOptions::ErrorAbsolute,
        None,
    );
    left.chunks_exact(3)
        .map(|t| {
            let corner = |i: usize| vertices[t[i] as usize];
            (materials[t[0] as usize], [corner(0), corner(1), corner(2)])
        })
        .collect()
}

/// Per triangle how thick the loose part is that it belongs to.
pub fn thickness(list: &[Triangle]) -> Vec<f32> {
    let mut number: HashMap<glam::IVec3, usize> = HashMap::new();
    let mut root: Vec<usize> = vec![];
    fn find(root: &mut [usize], mut i: usize) -> usize {
        while root[i] != i {
            root[i] = root[root[i]];
            i = root[i];
        }
        i
    }
    let mut first = Vec::with_capacity(list.len());
    for t in list {
        let c = [0, 1, 2].map(|k| {
            let key = (pos(&t[k]) * 1000.0).round().as_ivec3();
            *number.entry(key).or_insert_with(|| {
                root.push(root.len());
                root.len() - 1
            })
        });
        for k in [1, 2] {
            let (a, b) = (find(&mut root, c[0]), find(&mut root, c[k]));
            root[a] = b;
        }
        first.push(c[0]);
    }
    let mut parts: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, c) in first.into_iter().enumerate() {
        parts.entry(find(&mut root, c)).or_default().push(i);
    }
    let mut out = vec![0.0; list.len()];
    for part in parts.values() {
        let thick = part_thickness(part.iter().map(|i| list[*i].map(|v| pos(&v))));
        part.iter().for_each(|i| out[*i] = thick);
    }
    out
}

/// The width of its widest face, or of its body where that is thicker, and never more than its second longest side.
fn part_thickness(triangles: impl Iterator<Item = [Vec3; 3]> + Clone) -> f32 {
    let count = triangles.clone().count().max(1) as f32;
    let middle = triangles
        .clone()
        .map(|t| (t[0] + t[1] + t[2]) / 3.0)
        .sum::<Vec3>()
        / count;
    let (mut face, mut area, mut volume) = (0f32, 0.0, 0.0);
    let mut spread = [[0f32; 3]; 3];
    for t in triangles.clone() {
        let twice = (t[1] - t[0]).cross(t[2] - t[0]).length();
        let longest = [(0, 1), (1, 2), (2, 0)]
            .map(|(a, b)| (t[b] - t[a]).length())
            .into_iter()
            .fold(1e-9, f32::max);
        face = face.max(twice / longest);
        area += twice / 2.0;
        let t = t.map(|v| v - middle);
        volume += t[0].dot(t[1].cross(t[2])) / 6.0;
        for v in t {
            for (i, row) in spread.iter_mut().enumerate() {
                (0..3).for_each(|j| row[j] += v[i] * v[j]);
            }
        }
    }
    let body = 4.0 * volume.abs() / area.max(1e-9);
    let axes = main_axes(spread);
    let (min, max) =
        crate::model::bounds(triangles.flatten().map(|v| axes.transpose() * (v - middle)));
    let mut sides = (max - min).to_array();
    sides.sort_by(f32::total_cmp);
    sides[1].min(face.max(body))
}

/// Eigenvectors of a symmetric matrix as columns, by Jacobi rotations.
fn main_axes(mut m: [[f32; 3]; 3]) -> Mat3 {
    let mut axes = Mat3::IDENTITY;
    for _ in 0..12 {
        for (p, q) in [(0, 1), (0, 2), (1, 2)] {
            if m[p][q].abs() < 1e-12 {
                continue;
            }
            let angle = 0.5 * (2.0 * m[p][q]).atan2(m[q][q] - m[p][p]);
            let (s, c) = angle.sin_cos();
            let mut turn = Mat3::IDENTITY.to_cols_array_2d();
            (turn[p][p], turn[q][q], turn[p][q], turn[q][p]) = (c, c, -s, s);
            let turn = Mat3::from_cols_array_2d(&turn);
            m = (turn.transpose() * Mat3::from_cols_array_2d(&m) * turn).to_cols_array_2d();
            axes *= turn;
        }
    }
    axes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vertex(x: f32, y: f32, z: f32) -> Vertex {
        Vertex {
            pos: [x, y, z],
            normal: [0, 0],
            uv: [x / 4.0, y / 4.0],
        }
    }

    fn area(list: &[(usize, Triangle)], material: usize) -> f32 {
        let of = list.iter().filter(|t| t.0 == material);
        of.map(|(_, t)| {
            let [a, b, c] = t.map(|v| pos(&v));
            (b - a).cross(c - a).length() / 2.0
        })
        .sum()
    }

    #[test]
    fn a_flat_floor_of_two_materials_keeps_its_outline_and_border() {
        let mut list = vec![];
        for (i, j) in (0..20).flat_map(|i| (0..20).map(move |j| (i, j))) {
            let v = |a, b| vertex((i + a) as f32, (j + b) as f32, 0.0);
            let material = (i >= 7) as usize;
            list.push((material, [v(0, 0), v(1, 0), v(1, 1)]));
            list.push((material, [v(0, 0), v(1, 1), v(0, 1)]));
        }
        let less = simplify(&list, 0.02);
        assert!(less.len() < 200, "{}", less.len());
        assert!((area(&less, 0) - 140.0).abs() < 0.01);
        assert!((area(&less, 1) - 260.0).abs() < 0.01);
        let edge = |l: &[(usize, Triangle)]| {
            let all = l.iter().flat_map(|t| t.1).filter(|v| v.pos[0] == 0.0);
            all.map(|v| v.pos[1] as i32)
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(edge(&less), edge(&list));
    }

    #[test]
    fn a_turned_bar_is_as_thick_as_its_side() {
        let turn = glam::Quat::from_euler(glam::EulerRot::XYZ, 0.4, 0.7, 1.1);
        let corner = |i: usize| {
            let side = |bit: usize, size: f32| if i & bit == 0 { 0.0 } else { size };
            let p = turn * Vec3::new(side(1, 3.0), side(2, 0.1), side(4, 0.1));
            vertex(p.x, p.y, p.z)
        };
        let faces = [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ];
        let list: Vec<Triangle> = faces
            .iter()
            .flat_map(|f| [[f[0], f[1], f[2]], [f[0], f[2], f[3]]])
            .map(|t| t.map(corner))
            .collect();
        let thick = thickness(&list);
        assert!(thick.iter().all(|t| (t - 0.1).abs() < 0.01), "{thick:?}");
    }
}
