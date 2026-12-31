//! What cars hit: one invisible model per large square, with a material per kind of ground. The game builds its collision
//! from them when the level starts, and keeps that when they are deleted.

use std::collections::BTreeMap;

use glam::{Vec3, Vec3A};
use meshopt::SimplifyOptions;
use rayon::prelude::*;

use crate::cdae::{Level, Model, Surface, Vertex};
use crate::mesh;
use crate::rays::Tree;
use crate::split::{Soup, loose_parts, trims};
use crate::store::{COLLISION, Map, Mesh, Part, Shape};
use crate::util::FastMap;

pub const SIDE: f64 = 512.0;
/// Metres that it may be off: under a wheel, on natural ground, and for what a car bumps into. Kerbs are higher than this.
const ROAD: f32 = 0.008;
const SOFT: f32 = 0.025;
const WALL: f32 = 0.04;
pub const NATURAL: [&str; 6] = ["GRASS", "DIRT", "MUD", "SAND", "GRAVEL", "ROCK"];
/// What hangs on a wall and is no wider than this does not count: a car hits the wall.
const TRIM: f32 = 0.25;
const GAP: f32 = 0.12;
const ROUNDS: usize = 4;
/// Metres that the simpler shape may be away from the true one: a car would hit something that nobody sees.
const STRAY: f32 = 0.12;
/// What sticks out of the ground by more than this counts.
const STEP: f32 = 0.015;
/// The ground is no higher than this above the lowest thing in a block of so many metres, and a roof is.
const LOW: f32 = 1.5;
const BLOCK: f32 = 16.0;
pub const UNSEEN: &str = "grn_unseen";

pub fn material(ground: &str) -> String {
    let own: String = ground.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    format!("grn_hit_{}", own.to_lowercase())
}

pub fn model(map: &Map, mut hit: Soup) -> Option<Model> {
    let parts = loose_parts(&hit);
    let tree = hit.tree();
    let mut trim = trims(&hit, &parts, &tree, TRIM, GAP);
    let corners = |i: usize| hit.triangle(i).map(|v| v.pos);
    let up = |i: usize| {
        let t = corners(i);
        (t[1] - t[0]).cross(t[2] - t[0])
    };
    let is_level = |i: usize| up(i).z > 0.7 * up(i).length();
    // A rail lies against the ground as a frame does against a wall, but a wheel feels it.
    let mut step = vec![false; trim.len()];
    for i in (0..hit.len()).filter(|i| trim[parts[*i] as usize] && is_level(*i)) {
        let t = corners(i);
        let top = Vec3A::from((t[0] + t[1] + t[2]) / 3.0);
        let under = tree.cast(top, Vec3A::NEG_Z, GAP + TRIM, |h| !trim[parts[h.triangle as usize] as usize]);
        step[parts[i] as usize] |= under.is_some_and(|h| h.far > STEP && is_level(h.triangle as usize));
    }
    trim.iter_mut().zip(step).for_each(|(t, s)| *t &= !s);
    // How much of a part a wheel can stand on, also when a house stands on the same part.
    let around = |i: usize| {
        let t = corners(i);
        [t[0], (t[0] + t[1] + t[2]) / 3.0].map(|p| ((p.truncate() / BLOCK).floor().as_ivec2().to_array(), p.z))
    };
    let mut low: FastMap<[i32; 2], f32> = FastMap::default();
    for (cell, z) in (0..hit.len()).filter(|i| is_level(*i)).flat_map(around) {
        low.entry(cell).and_modify(|l| *l = l.min(z)).or_insert(z);
    }
    let mut level = vec![(0f32, 0f32); trim.len()];
    for (i, p) in parts.iter().enumerate() {
        let (area, own) = (up(i).length() / 2.0, &mut level[*p as usize]);
        if is_level(i) {
            own.0 += if around(i).iter().any(|(cell, z)| *z < low[cell] + LOW) { 4.0 * area } else { area };
        }
        own.1 += area;
    }
    hit.keep(|i| !trim[parts[i] as usize]);
    let parts = parts.iter().filter(|p| !trim[**p as usize]);
    let ground_like: Vec<bool> = parts.map(|p| level[*p as usize].0 > 0.25 * level[*p as usize].1).collect();
    let hit = &hit;
    let mut kinds: BTreeMap<&str, u32> = BTreeMap::new();
    let ground = |i: usize| map.materials[hit.materials[i] as usize].ground.as_str();
    (0..hit.len()).for_each(|i| _ = kinds.entry(ground(i)).or_default());
    kinds.values_mut().enumerate().for_each(|(n, k)| *k = n as u32);
    let first = hit.corners.first()?;

    // Points where two kinds of ground meet are there once for each, at exactly the same place: such seams move together.
    let mut known: FastMap<[i32; 4], u32> = FastMap::default();
    let mut places: FastMap<[i32; 3], Vec3> = FastMap::default();
    let (mut place, mut kind) = (vec![], vec![]);
    let mut indices: [Vec<u32>; 3] = Default::default();
    for i in 0..hit.len() {
        let own = kinds[ground(i)];
        let t = hit.triangle(i).map(|v| {
            let [x, y, z] = (v.pos * 1000.0).round().as_ivec3().to_array();
            *known.entry([x, y, z, own as i32]).or_insert_with(|| {
                place.push(*places.entry([x, y, z]).or_insert(v.pos));
                kind.push(own);
                place.len() as u32 - 1
            })
        });
        if t[0] != t[1] && t[1] != t[2] && t[0] != t[2] {
            let soft = NATURAL.contains(&ground(i));
            indices[if !ground_like[i] { 2 } else { usize::from(soft) }].extend(t);
        }
    }
    let border = |p: &Vec3| [p.x, p.y].iter().any(|v| *v <= 0.01 || *v >= SIDE as f32 - 0.01);
    let stays: Vec<bool> = place.iter().map(border).collect();
    // The error that the simplifier keeps to is an average, so what came out too far off is held in place the next time.
    let fit = |(list, error, checked): (&Vec<u32>, f32, bool)| -> Vec<u32> {
        let mut stays = stays.clone();
        let mut less = vec![];
        let corners = |list: &[u32]| list.iter().map(|i| place[*i as usize].into()).collect::<Vec<Vec3A>>();
        let original = Tree::new(corners(list).into_iter());
        for round in 0..ROUNDS {
            less = mesh::simplify_bare(&place, list, error, &stays, SimplifyOptions::empty());
            if round + 1 == ROUNDS {
                break;
            }
            let stray: Vec<(Vec3A, Vec3A)> = corners(&less)
                .par_chunks_exact(3)
                .filter(|t| {
                    let mut points = vec![];
                    spread([t[0], t[1], t[2]], 0.4, 0.8, &mut points);
                    points.iter().any(|(p, _)| !original.closer(*p, Vec3A::ONE, STRAY))
                })
                .map(|t| (t[0].min(t[1]).min(t[2]) - STRAY, t[0].max(t[1]).max(t[2]) + STRAY))
                .collect();
            let mut bad: Vec<u32> = vec![];
            if !stray.is_empty() {
                let beside = list.par_chunks_exact(3).filter(|t| {
                    let t = [0, 1, 2].map(|i| Vec3A::from(place[t[i] as usize]));
                    let (min, max) = (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2]));
                    stray.iter().any(|(a, b)| min.cmple(*b).all() && max.cmpge(*a).all())
                });
                bad.extend(beside.flatten_iter().copied().collect::<Vec<u32>>());
            }
            if checked {
                let tree = Tree::new(corners(&less).into_iter());
                let most = 2.0 * error;
                let off = |p: Vec3| {
                    let to = |d: Vec3A| tree.cast(p.into(), d, most, |_| true).is_none();
                    to(Vec3A::Z) && to(Vec3A::NEG_Z)
                };
                let above = list.par_chunks_exact(3).filter(|t| {
                    if t.iter().all(|i| stays[*i as usize]) {
                        return false;
                    }
                    let t = [0, 1, 2].map(|i| place[t[i] as usize]);
                    let up = (t[1] - t[0]).cross(t[2] - t[0]);
                    up.z > 0.7 * up.length() && (t.into_iter().any(off) || off((t[0] + t[1] + t[2]) / 3.0))
                });
                bad.extend(above.flatten_iter().copied().collect::<Vec<u32>>());
            }
            if bad.is_empty() {
                break;
            }
            bad.into_iter().for_each(|i| stays[i as usize] = true);
        }
        less
    };
    let todo = [(&indices[0], ROAD, true), (&indices[1], SOFT, true), (&indices[2], WALL, false)];
    let less: Vec<Vec<u32>> = todo.into_par_iter().map(fit).collect();
    let less: Vec<u32> = less.concat();
    let mut lists: Vec<Vec<u32>> = vec![vec![]; kinds.len()];
    for t in less.chunks_exact(3) {
        lists[kind[t[0] as usize] as usize].extend(t);
    }
    let vertices: Vec<Vertex> =
        place.iter().map(|p| Vertex { pos: *p, normal: Vec3::Z, ..Default::default() }).collect();
    let mut materials = vec![UNSEEN.to_owned()];
    let mut surfaces = vec![];
    for ((ground, _), indices) in kinds.iter().zip(lists) {
        let own = Surface { material: materials.len(), vertices: vertices.clone(), indices };
        surfaces.push(mesh::tidy(&own));
        materials.push(material(ground));
    }
    // A triangle without size, because a model must have something to draw.
    let point = Vertex { pos: first.pos, normal: Vec3::Z, ..Default::default() };
    let unseen = Surface { material: 0, vertices: vec![point; 3], indices: vec![0, 1, 2] };
    let levels = vec![Level { size: 2, surfaces: vec![unseen] }, Level { size: -1, surfaces }];
    Some(Model { materials, levels })
}

/// A point on top of the highest level surface: a ray that ends there tells that the game has this collision.
pub fn probe(hit: &Soup) -> Option<[f32; 3]> {
    let level = (0..hit.len()).map(|i| hit.triangle(i).map(|v| v.pos)).filter(|t| {
        let up = (t[1] - t[0]).cross(t[2] - t[0]);
        up.z > 0.98 * up.length() && up.length() > 2.0
    });
    let middle = level.map(|t| (t[0] + t[1] + t[2]) / 3.0);
    middle.max_by(|a, b| a.z.total_cmp(&b.z)).map(|p| p.to_array())
}

/// Points spread over a triangle, with its direction; so many metres apart on walls, and on what is level.
pub fn spread(t: [Vec3A; 3], wall: f32, flat: f32, out: &mut Vec<(Vec3A, Vec3A)>) {
    let cross = (t[1] - t[0]).cross(t[2] - t[0]);
    if cross.length() < 0.004 {
        return;
    }
    let n = cross.normalize();
    let step = if n.z.abs() > 0.7 { flat } else { wall };
    // Rows along the longest side: most triangles are long and thin.
    let sides = [t[1] - t[0], t[2] - t[1], t[0] - t[2]].map(|s| s.length());
    let first = (0..3).max_by(|a, b| sides[*a].total_cmp(&sides[*b])).unwrap_or(0);
    let (a, b, c) = (t[first], t[(first + 1) % 3], t[(first + 2) % 3]);
    let rows = (cross.length() / sides[first] / step).ceil().max(1.0) as usize;
    for i in 0..rows {
        let v = (i as f32 + 0.4) / rows as f32;
        let (from, to) = (a.lerp(c, v), b.lerp(c, v));
        let count = ((to - from).length() / step).ceil().max(1.0) as usize;
        out.extend((0..count).map(|k| (from.lerp(to, (k as f32 + 0.5) / count as f32), n)));
    }
}

/// Metres that the hidden shape of a model may stick out of what is seen of it, up to the height of a car, in no more
/// than this part of its places. Only simple shapes: those of buildings are also inside, where nobody comes.
const OUT: f32 = 0.1;
const MOST_OUT: f32 = 0.0;
const HIGH: f32 = 2.5;
const SIMPLE: u32 = 200;

/// The box around the hidden shape, when cars would bump into that where nothing is to be seen. They then hit what is
/// seen within that box instead.
pub fn tight(map: &Map, shape: &Shape, mesh: &Mesh) -> Option<[Vec3A; 2]> {
    *shape.tight.get_or_init(|| {
        let corners = |p: &Part| mesh.triangles(p).flatten().map(|i| Vec3A::from(mesh.vertices[i].pos)).collect::<Vec<_>>();
        let own: Vec<&Part> = shape.parts.iter().filter(|p| p.detail == COLLISION).collect();
        if own.iter().map(|p| p.index_count / 3).sum::<u32>() > SIMPLE {
            return None;
        }
        let hidden: Vec<Vec3A> = own.into_iter().flat_map(corners).collect();
        let seen: Vec<Vec3A> = shape.finest().flat_map(corners).collect();
        let low = seen.iter().map(|p| p.z).fold(f32::MAX, f32::min);
        let tree = Tree::new(seen.into_iter());
        let mut places = vec![];
        for t in hidden.chunks_exact(3) {
            spread([t[0], t[1], t[2]], 0.2, 0.2, &mut places);
        }
        places.retain(|(p, _)| p.z > low + OUT && p.z < low + HIGH);
        let out = places.iter().filter(|(p, _)| !tree.closer(*p, Vec3A::ONE, OUT)).count();
        if out as f32 <= MOST_OUT * places.len() as f32 {
            return None;
        }
        let none = (Vec3A::INFINITY, Vec3A::NEG_INFINITY);
        let (min, max) = hidden.iter().fold(none, |a, p| (a.0.min(*p), a.1.max(*p)));
        let inside = [min - OUT, max + OUT];
        let firm = shape.finest().filter(|p| is_firm(map, shape, p));
        let any = firm.flat_map(|p| mesh.triangles(p)).any(|t| is_in(mesh, t, inside));
        any.then_some(inside)
    })
}

/// Leaves are not.
pub fn is_firm(map: &Map, shape: &Shape, part: &Part) -> bool {
    !shape.plant || !map.materials[part.material].json.contains_key("alphaTest")
}

pub fn is_in(mesh: &Mesh, t: [usize; 3], [min, max]: [Vec3A; 2]) -> bool {
    t.iter().any(|i| {
        let p = Vec3A::from(mesh.vertices[*i].pos);
        p.cmpge(min).all() && p.cmple(max).all()
    })
}
