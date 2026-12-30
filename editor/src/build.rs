//! Making shapes: from loose triangles, from a Lua script, or by cutting pieces out of existing ones.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use glam::{Affine3A, Vec2, Vec3};
use mlua::{Function, HookTriggers, Lua, LuaOptions, LuaSerdeExt, StdLib, Table, VmState};

use crate::geom::Caster;
use crate::model::{COLLISION_DETAIL, Material, Part, Shape, Vertex, pack_normal};
use crate::sandbox;

/// The game indexes the vertices of one node with 16 bits.
const TRIANGLES_PER_NODE: usize = 20_000;
/// Drawn from two pixels in size, like the plants and small props of the existing levels.
const SMALLEST: i32 = 2;

pub type Triangle = [Vertex; 3];

#[derive(Default)]
pub struct Mesh {
    /// Detail number, material -> triangles.
    pub triangles: BTreeMap<(i32, String), Vec<Triangle>>,
}

impl Mesh {
    pub fn count(&self) -> usize {
        self.triangles.values().map(Vec::len).sum()
    }

    pub fn into_shape(
        self,
        name: Arc<str>,
        billboard: Option<String>,
        script: Option<String>,
    ) -> Shape {
        let (mut vertices, mut indices, mut parts) = (vec![], vec![], vec![]);
        let collision_node = self.triangles.keys().any(|k| k.0 == COLLISION_DETAIL);
        // Finest first, as in the files of the game.
        let mut details: Vec<i32> = self.triangles.keys().map(|k| k.0).collect();
        details.sort_unstable_by_key(|d| -d);
        details.dedup();
        for detail in details {
            let mut node = 0;
            let mut in_node = 0;
            let mut first_vertex = vertices.len() as u32;
            let mut known: HashMap<[u8; 24], u32> = HashMap::new();
            let mut node_parts: Vec<Part> = vec![];
            let close = |parts: &mut Vec<Part>, vertices: &Vec<Vertex>| {
                let own = parts
                    .first()
                    .map_or(0, |p| vertices.len() as u32 - p.first_vertex);
                parts.iter_mut().for_each(|p| p.vertex_count = own);
                std::mem::take(parts)
            };
            for ((_, material), list) in self.triangles.iter().filter(|(k, _)| k.0 == detail) {
                for chunk in list.chunks(TRIANGLES_PER_NODE / 4) {
                    if in_node + chunk.len() > TRIANGLES_PER_NODE {
                        parts.extend(close(&mut node_parts, &vertices));
                        known.clear();
                        (node, in_node, first_vertex) = (node + 1, 0, vertices.len() as u32);
                    }
                    in_node += chunk.len();
                    let first_index = indices.len() as u32;
                    for v in chunk.iter().flatten() {
                        let i = *known.entry(bytemuck::cast(*v)).or_insert_with(|| {
                            vertices.push(*v);
                            vertices.len() as u32 - 1 - first_vertex
                        });
                        indices.push(i);
                    }
                    let count = (chunk.len() * 3) as u32;
                    if let Some(p) = node_parts.last_mut().filter(|p| p.material == *material) {
                        p.index_count += count;
                        continue;
                    }
                    node_parts.push(Part {
                        node: match detail {
                            COLLISION_DETAIL => format!("Colmesh-{}", node + 1),
                            _ => format!("part{node}_a{detail}"),
                        },
                        detail,
                        material: material.clone(),
                        first_vertex,
                        vertex_count: 0,
                        first_index,
                        index_count: count,
                    });
                }
            }
            parts.extend(close(&mut node_parts, &vertices));
        }
        Shape::new(
            name,
            parts,
            vertices,
            indices,
            collision_node,
            billboard,
            script,
        )
    }
}

/// The triangles of `shape` for which `keep` says yes, with the part each one is in.
fn pick(shape: &Shape, keep: impl Fn(&Part, u32) -> bool) -> Mesh {
    let mut mesh = Mesh::default();
    let (v, i) = (shape.vertices(), shape.indices());
    for p in &shape.parts {
        let list = mesh
            .triangles
            .entry((p.detail, p.material.clone()))
            .or_default();
        for t in (0..p.index_count / 3).filter(|t| keep(p, *t)) {
            let at = (p.first_index + t * 3) as usize;
            list.push([0, 1, 2].map(|k| v[(p.first_vertex + i[at + k]) as usize]));
        }
    }
    mesh.triangles.retain(|_, l| !l.is_empty());
    mesh
}

/// The same shape with its triangles divided where the outline, given in the world, crosses them. None when it crosses none.
/// `wanted` gets the corners in the world.
pub fn divide(
    shape: &Shape,
    xf: Affine3A,
    outline: &[[f32; 2]],
    wanted: impl Fn(&Part, &[Vec3; 3]) -> bool,
) -> Option<Shape> {
    let wanted = |p: &Part, nth: u32| {
        let corners = shape.triangle(p, nth).map(|v| xf.transform_point3(v));
        wanted(p, &corners)
    };
    let flat = |v: &Vertex| xf.transform_point3(v.pos.into()).truncate();
    let sides: Vec<[Vec2; 2]> = (0..outline.len())
        .map(|i| [outline[i], outline[(i + 1) % outline.len()]].map(Vec2::from))
        .filter(|s| s[0] != s[1])
        .collect();
    let mut mesh = pick(shape, |p, t| !wanted(p, t));
    let mut divided = false;
    for ((detail, material), list) in pick(shape, wanted).triangles {
        let done = mesh.triangles.entry((detail, material)).or_default();
        for t in list {
            let mut pieces = vec![t];
            for [a, b] in &sides {
                let (low, high) = (a.min(*b), a.max(*b));
                let across = (*b - *a).normalize().perp();
                let mut next = vec![];
                for t in pieces {
                    let c = t.each_ref().map(flat);
                    let (min, max) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
                    let near = min.cmple(high).all() && max.cmpge(low).all();
                    let off = c.map(|c| (c - *a).dot(across));
                    match near && crosses(&c, *a, *b) {
                        true => halve(&t, off, &mut next),
                        false => next.push(t),
                    }
                }
                pieces = next;
            }
            divided |= pieces.len() > 1;
            done.extend(pieces);
        }
    }
    let script = shape.script.clone();
    divided.then(|| mesh.into_shape(shape.name.clone(), shape.billboard.clone(), script))
}

/// Does the line from a to b run through the inside of the triangle?
fn crosses(c: &[Vec2; 3], a: Vec2, b: Vec2) -> bool {
    let turn = (c[1] - c[0]).perp_dot(c[2] - c[0]).signum();
    let (mut from, mut to) = (0.0f32, 1.0f32);
    for i in 0..3 {
        let side = (c[(i + 1) % 3] - c[i]) * turn;
        let (at_a, at_b) = (side.perp_dot(a - c[i]), side.perp_dot(b - c[i]));
        if at_a <= 0.0 && at_b <= 0.0 {
            return false;
        }
        let at = at_a / (at_a - at_b);
        if at_a < 0.0 {
            from = from.max(at);
        } else if at_b < 0.0 {
            to = to.min(at);
        }
    }
    from < to
}

/// Divides a triangle along a line, with the distance of each corner to it.
fn halve(t: &Triangle, off: [f32; 3], out: &mut Vec<Triangle>) {
    const ON_LINE: f32 = 0.001;
    let sign = off.map(|d| {
        if d.abs() < ON_LINE {
            0
        } else {
            d.signum() as i32
        }
    });
    if !(sign.contains(&1) && sign.contains(&-1)) {
        return out.push(*t);
    }
    for side in [1, -1] {
        let mut corners = vec![];
        for i in 0..3 {
            let j = (i + 1) % 3;
            if sign[i] != -side {
                corners.push(t[i]);
            }
            if sign[i] * sign[j] < 0 {
                // From the same end in both triangles that share the side, so that no crack opens.
                let (i, j) = if sign[i] > 0 { (i, j) } else { (j, i) };
                corners.push(between(&t[i], &t[j], off[i] / (off[i] - off[j])));
            }
        }
        for k in 1..corners.len() - 1 {
            out.push([corners[0], corners[k], corners[k + 1]]);
        }
    }
}

fn between(a: &Vertex, b: &Vertex, part: f32) -> Vertex {
    let mix = |x: f32, y: f32| x + (y - x) * part;
    Vertex {
        pos: [0, 1, 2].map(|i| mix(a.pos[i], b.pos[i])),
        normal: a.normal,
        uv: [0, 1].map(|i| mix(a.uv[i], b.uv[i])),
    }
}

pub struct Cut {
    pub rest: Shape,
    pub piece: Shape,
    /// Triangles of coarser levels that lie partly outside the piece.
    pub ragged: usize,
}

/// Splits a shape in two. `inside` judges a triangle in the shape's own coordinates; with `seed`, only the triangles
/// connected to the one nearest to that point are taken. None when nothing is inside.
pub fn cut(
    shape: &Shape,
    piece_name: Arc<str>,
    seed: Option<Vec3>,
    material: Option<&str>,
    inside: impl Fn(&Part, &[Vec3; 3]) -> bool,
) -> Option<Cut> {
    let finest = shape.finest();
    let mut taken: HashSet<(u32, u32)> = HashSet::new();
    for p in shape.finest_parts() {
        for t in 0..p.index_count / 3 {
            if inside(p, &shape.triangle(p, t)) {
                taken.insert((p.first_index, t));
            }
        }
    }
    if let Some(seed) = seed {
        taken = connected(shape, &taken, seed);
    }
    if taken.is_empty() {
        return None;
    }
    let corners = |p: &Part, t: u32| shape.triangle(p, t);
    let of_index: HashMap<u32, &Part> = shape.parts.iter().map(|p| (p.first_index, p)).collect();
    let (min, max) = crate::model::bounds(taken.iter().flat_map(|(p, t)| corners(of_index[p], *t)));
    let (min, max) = (min - 0.05, max + 0.05);
    let within = |v: Vec3| v.cmpge(min).all() && v.cmple(max).all();
    let mut ragged = 0;
    for p in shape.parts.iter().filter(|p| p.detail != finest) {
        for t in 0..p.index_count / 3 {
            let c = corners(p, t);
            let middle = (c[0] + c[1] + c[2]) / 3.0;
            // Without a seed the outline alone decides: coarse versions may stick out a little beyond the fine one.
            if inside(p, &c) && (seed.is_none() || within(middle)) {
                ragged += !c.iter().all(|v| within(*v)) as usize;
                taken.insert((p.first_index, t));
            }
        }
    }
    let is_taken = |p: &Part, t: u32| taken.contains(&(p.first_index, t));
    let mut piece = pick(shape, is_taken);
    if let Some(m) = material {
        let mut one = BTreeMap::new();
        for ((detail, _), l) in std::mem::take(&mut piece.triangles) {
            one.entry((detail, m.to_owned()))
                .or_insert_with(Vec::new)
                .extend(l);
        }
        piece.triangles = one;
    }
    resize_levels(&mut piece, (max - min).length() / 2.0, shape.radius());
    let mut rest = pick(shape, |p, t| !is_taken(p, t));
    if rest.triangles.keys().all(|k| k.0 != finest) {
        // Only scraps of the far-away and collision versions are left, of something that is gone from nearby.
        rest.triangles.clear();
    }
    let corners = rest.triangles.values().flatten().flatten();
    let (min, max) = crate::model::bounds(corners.map(|v| Vec3::from(v.pos)));
    resize_levels(&mut rest, (max - min).length() / 2.0, shape.radius());
    Some(Cut {
        rest: rest.into_shape(shape.name.clone(), shape.billboard.clone(), None),
        piece: piece.into_shape(piece_name, None, None),
        ragged,
    })
}

/// A level is drawn from a size in pixels on, which a smaller shape reaches much nearer. This keeps the distance.
pub(crate) fn resize_levels(mesh: &mut Mesh, radius: f32, before: f32) {
    let ratio = radius / before.max(0.01);
    let mut details: Vec<i32> = mesh
        .triangles
        .keys()
        .map(|k| k.0)
        .filter(|d| *d != COLLISION_DETAIL)
        .collect();
    details.sort_unstable();
    details.dedup();
    let mut last = 0;
    let renumber: HashMap<i32, i32> = details
        .into_iter()
        .map(|d| {
            last = ((d as f32 * ratio).round() as i32)
                .max(last + 1)
                .max(SMALLEST.min(d));
            (d, last)
        })
        .collect();
    mesh.triangles = std::mem::take(&mut mesh.triangles)
        .into_iter()
        .map(|((d, m), l)| ((renumber.get(&d).copied().unwrap_or(d), m), l))
        .collect();
}

fn connected(shape: &Shape, among: &HashSet<(u32, u32)>, seed: Vec3) -> HashSet<(u32, u32)> {
    let of_index: HashMap<u32, &Part> = shape.parts.iter().map(|p| (p.first_index, p)).collect();
    let key = |v: Vec3| (v * 500.0).round().as_ivec3();
    let mut at_corner: HashMap<glam::IVec3, Vec<(u32, u32)>> = HashMap::new();
    let mut start = None;
    let mut nearest = f32::MAX;
    for id in among {
        let c = shape.triangle(of_index[&id.0], id.1);
        for v in c {
            at_corner.entry(key(v)).or_default().push(*id);
        }
        let d = distance_to_triangle(seed, &c);
        if d < nearest {
            (nearest, start) = (d, Some(*id));
        }
    }
    let mut found = HashSet::new();
    let mut open: Vec<_> = start.into_iter().collect();
    while let Some(id) = open.pop() {
        if !found.insert(id) {
            continue;
        }
        for v in shape.triangle(of_index[&id.0], id.1) {
            open.extend(at_corner.remove(&key(v)).into_iter().flatten());
        }
    }
    found
}

fn distance_to_triangle(p: Vec3, t: &[Vec3; 3]) -> f32 {
    let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
    let flat = p - n * (p - t[0]).dot(n);
    let is_in = (0..3).all(|i| (t[(i + 1) % 3] - t[i]).cross(flat - t[i]).dot(n) >= 0.0);
    if is_in && n != Vec3::ZERO {
        return (p - flat).length();
    }
    (0..3)
        .map(|i| {
            let (a, d) = (t[i], t[(i + 1) % 3] - t[i]);
            let s = ((p - a).dot(d) / d.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (a + d * s - p).length()
        })
        .fold(f32::MAX, f32::min)
}

/// What a script can use. Shown to agents, so it doubles as the manual.
pub const SCRIPT_HELP: &str = "\
Lua 5.4. Metres, z up, x east, y north. The origin is where the object is placed. Points are {x,y,z}.
mat(name)                material for what follows; it must exist (tool `materials`)
color(r,g,b [,kind])     instead of mat: a plain colour, 0 to 255 each; kind is \"matt\" (default), \"gloss\" or \"metal\". All
                         colours of a kind share one material, so this is the cheapest choice
uv(metres)               size of one texture repeat for what follows (default 2)
tri(a,b,c)  quad(a,b,c,d [,{u0,v0,u1,v1}])  counter-clockwise seen from outside; a gets u0,v0 and c gets u1,v1
poly(points)             flat polygon in any plane, may be concave, counter-clockwise seen from outside
box{at={x,y,z}, size={x,y,z}, yaw=0}   at = middle of the bottom
prism(points2d, z0, z1 [, topmat])     walls and top of an outline {{x,y},...}, e.g. a building or a slab
sweep(path, profile [, closed])        profile {{offset,height},...} drawn along a centre line of points: roads,
                         kerbs, walls, rails. Offset is to the right; list the profile from left to right for a top side
tube(path, radius [, sides])           round posts, pipes, wires
lathe(at, profile [, sides])           {{radius,height},...} from bottom to top turned around a vertical axis
ground(x, y [, z])       height, relative to the origin, of the map surface below z (default 50 above the origin) or nil. Sees only
                         pieces more than 40 m across, not small objects or your own pavings, and does not know the yaw of
                         the copy: use it in shapes placed with yaw 0
rand([a, b])             repeatable random number
lod(pixels, fn)          what fn draws replaces everything else when the object is smaller than this on screen
collision(fn)            hidden simple shape for cars to hit instead of the visible one
p                        the table given as `params`; math, table and string are available";

/// Holds 4096 colours, 16 steps of red, green and blue, so it never has to change.
pub const COLOR_PICTURE: &str = "art/agents/tex/colors.color.png";
const COLOR_KINDS: [(&str, f32, f32); 3] = [
    ("matt", 0.85, 0.0),
    ("gloss", 0.3, 0.0),
    ("metal", 0.35, 1.0),
];
const COLOR_CELLS: u32 = 64;

pub fn is_color(material: &str) -> bool {
    let kind = material.strip_prefix("agents_color_");
    kind.is_some_and(|k| COLOR_KINDS.iter().any(|c| c.0 == k))
}

fn color_cell(rgb: [u8; 3]) -> (u32, u32) {
    let index = rgb.iter().fold(0, |i, c| i << 4 | (*c as u32 + 8) / 17);
    (index % COLOR_CELLS, index / COLOR_CELLS)
}

/// Where a colour is in [`palette`], as texture coordinates of a model.
pub(crate) fn palette_uv(rgb: [u8; 3]) -> Vec2 {
    let (x, y) = color_cell(rgb);
    let cell = COLOR_CELLS as f32;
    Vec2::new((x as f32 + 0.5) / cell, 1.0 - (y as f32 + 0.5) / cell)
}

/// The picture with all the colours.
pub(crate) fn palette() -> image::RgbImage {
    let pixels = COLOR_CELLS * 4;
    image::RgbImage::from_fn(pixels, pixels, |x, y| {
        let i = x / 4 + y / 4 * COLOR_CELLS;
        image::Rgb([i >> 8, i >> 4 & 15, i & 15].map(|c| c as u8 * 17))
    })
}

pub fn color_material(level: &str, name: &str) -> Result<(Material, image::RgbImage)> {
    let kind = COLOR_KINDS
        .iter()
        .find(|k| name.ends_with(k.0))
        .context("no such kind of colour")?;
    let definition = serde_json::json!({
        "name": name, "mapTo": name, "class": "Material", "version": 1.5, "translucentBlendOp": "None",
        "Stages": [{
            "baseColorMap": format!("/levels/{level}/{COLOR_PICTURE}"), "roughnessFactor": kind.1, "metallicFactor": kind.2
        }, {}, {}, {}]
    });
    Ok((Material::parse(name, &definition)?, palette()))
}

struct Pen {
    mesh: Mesh,
    material: String,
    /// Set for plain colours: the same place in the picture everywhere.
    color: Option<Vec2>,
    repeat: f32,
    detail: i32,
    random: u64,
    /// Triangles so far.
    drawn: usize,
}

fn vertex(p: Vec3, n: Vec3, uv: Vec2) -> Vertex {
    Vertex {
        pos: p.into(),
        normal: pack_normal(n),
        uv: uv.into(),
    }
}

impl Pen {
    fn push(&mut self, mut t: Triangle) {
        if self.drawn >= MOST_DRAWN {
            return;
        }
        self.drawn += 1;
        if let Some(uv) = self.color {
            t.iter_mut().for_each(|v| v.uv = uv.into());
        }
        self.mesh
            .triangles
            .entry((self.detail, self.material.clone()))
            .or_default()
            .push(t);
    }

    fn flat_uv(&self, p: Vec3, n: Vec3) -> Vec2 {
        let a = n.abs();
        let along = match () {
            _ if a.z >= a.x && a.z >= a.y => Vec2::new(p.x, p.y),
            _ => {
                let side = Vec3::Z.cross(n).normalize_or(Vec3::X);
                Vec2::new(p.dot(side), p.z)
            }
        };
        along / self.repeat
    }

    fn face(&mut self, corners: [Vec3; 3]) {
        let n = (corners[1] - corners[0])
            .cross(corners[2] - corners[0])
            .normalize_or_zero();
        if n != Vec3::ZERO {
            self.push(corners.map(|c| vertex(c, n, self.flat_uv(c, n))));
        }
    }

    fn quad(&mut self, q: [Vec3; 4], uv: Option<[f32; 4]>) {
        match uv {
            None => {
                self.face([q[0], q[1], q[2]]);
                self.face([q[0], q[2], q[3]]);
            }
            Some([u0, v0, u1, v1]) => {
                let n = (q[2] - q[0]).cross(q[3] - q[1]).normalize_or(Vec3::Z);
                let t = [
                    Vec2::new(u0, v0),
                    Vec2::new(u1, v0),
                    Vec2::new(u1, v1),
                    Vec2::new(u0, v1),
                ];
                for i in [[0, 1, 2], [0, 2, 3]] {
                    self.push(i.map(|k| vertex(q[k], n, t[k])));
                }
            }
        }
    }

    fn polygon(&mut self, points: &[Vec3]) -> Result<()> {
        if points.len() < 3 {
            bail!("a polygon needs three points");
        }
        // Newell's method also works for concave outlines.
        let n: Vec3 = (0..points.len())
            .map(|i| {
                let (a, b) = (points[i], points[(i + 1) % points.len()]);
                Vec3::new(
                    (a.y - b.y) * (a.z + b.z),
                    (a.z - b.z) * (a.x + b.x),
                    (a.x - b.x) * (a.y + b.y),
                )
            })
            .sum::<Vec3>()
            .normalize_or_zero();
        if n == Vec3::ZERO {
            bail!("the points of a polygon lie on one line");
        }
        let u = n.any_orthonormal_vector();
        let w = n.cross(u);
        let flat: Vec<f64> = points
            .iter()
            .flat_map(|p| [p.dot(u) as f64, p.dot(w) as f64])
            .collect();
        let order = earcutr::earcut(&flat, &[], 2)
            .map_err(|e| anyhow!("cannot fill this polygon: {e:?}"))?;
        for t in order.chunks_exact(3) {
            let c = [points[t[0]], points[t[1]], points[t[2]]];
            let same = (c[1] - c[0]).cross(c[2] - c[0]).dot(n) >= 0.0;
            self.face(if same { c } else { [c[0], c[2], c[1]] });
        }
        Ok(())
    }

    fn sweep(&mut self, path: &[Vec3], profile: &[[f32; 2]], closed: bool) -> Result<()> {
        let n = path.len();
        if n < 2 || profile.len() < 2 {
            bail!("sweep needs two points in the path and in the profile");
        }
        let flat = |v: Vec3| Vec3::new(v.x, v.y, 0.0).normalize_or_zero();
        let ring = |i: usize| -> Vec<Vec3> {
            let before = match (i, closed) {
                (0, false) => path[1] - path[0],
                _ => path[i] - path[(i + n - 1) % n],
            };
            let after = match (i + 1 == n, closed) {
                (true, false) => before,
                _ => path[(i + 1) % n] - path[i],
            };
            let (a, b) = (flat(before), flat(after));
            let right = |d: Vec3| Vec3::new(d.y, -d.x, 0.0);
            let middle = right((a + b).normalize_or(a));
            // Mitre: keeps the width in bends, cut off at sharp corners.
            let stretch = 1.0 / middle.dot(right(b)).max(0.35);
            profile
                .iter()
                .map(|[o, h]| path[i] + middle * *o * stretch + Vec3::Z * *h)
                .collect()
        };
        let rings: Vec<Vec<Vec3>> = (0..n).map(ring).collect();
        let across: Vec<f32> = profile
            .iter()
            .scan((0.0, profile[0]), |(sum, last), p| {
                *sum += (p[0] - last[0]).hypot(p[1] - last[1]);
                *last = *p;
                Some(*sum / self.repeat)
            })
            .collect();
        let mut along = 0.0;
        for i in 0..if closed { n } else { n - 1 } {
            let j = (i + 1) % n;
            let next = along + (path[j] - path[i]).length() / self.repeat;
            for k in 0..profile.len() - 1 {
                let q = [rings[i][k + 1], rings[j][k + 1], rings[j][k], rings[i][k]];
                self.quad(q, Some([along, across[k + 1], next, across[k]]));
            }
            along = next;
        }
        Ok(())
    }

    /// Smooth surface between rings of points.
    fn skin(&mut self, rings: &[Vec<Vec3>], normals: &[Vec<Vec3>], lengths: &[f32], round: f32) {
        for i in 0..rings.len() - 1 {
            let sides = rings[i].len();
            for k in 0..sides {
                let l = (k + 1) % sides;
                let (u0, u1) = (k as f32, (k + 1) as f32);
                let corner = |r: usize, s: usize, u: f32| {
                    vertex(
                        rings[r][s],
                        normals[r][s],
                        Vec2::new(u / sides as f32 * round, lengths[r]) / self.repeat,
                    )
                };
                let (a, b) = (corner(i, k, u0), corner(i, l, u1));
                let (c, d) = (corner(i + 1, l, u1), corner(i + 1, k, u0));
                for t in [[a, b, c], [a, c, d]] {
                    let [x, y, z] = t.map(|v| Vec3::from(v.pos));
                    if (y - x).cross(z - x).length_squared() > 1e-14 {
                        self.push(t);
                    }
                }
            }
        }
    }

    fn tube(&mut self, path: &[Vec3], radius: f32, sides: usize) -> Result<()> {
        if path.len() < 2 {
            bail!("tube needs two points");
        }
        let (mut rings, mut normals, mut lengths) = (vec![], vec![], vec![0.0f32]);
        let mut u = (path[1] - path[0])
            .normalize_or(Vec3::Z)
            .any_orthonormal_vector();
        for i in 0..path.len() {
            let before = path[i] - path[i.saturating_sub(1)];
            let after = path[(i + 1).min(path.len() - 1)] - path[i];
            let d = (before.normalize_or_zero() + after.normalize_or_zero()).normalize_or(Vec3::Z);
            u = (u - d * u.dot(d)).normalize_or(d.any_orthonormal_vector());
            let w = d.cross(u);
            let around: Vec<Vec3> = (0..sides)
                .map(|k| (k as f32 / sides as f32 * std::f32::consts::TAU).sin_cos())
                .map(|(s, c)| u * c + w * s)
                .collect();
            rings.push(around.iter().map(|n| path[i] + *n * radius).collect());
            normals.push(around);
            if i > 0 {
                lengths.push(lengths[i - 1] + before.length());
            }
        }
        self.skin(&rings, &normals, &lengths, radius * std::f32::consts::TAU);
        let start: Vec<Vec3> = rings[0].iter().rev().copied().collect();
        self.polygon(&start)?;
        self.polygon(&rings[rings.len() - 1])
    }

    fn lathe(&mut self, at: Vec3, profile: &[[f32; 2]], sides: usize) {
        let ring = |r: f32, z: f32| -> Vec<Vec3> {
            (0..sides)
                .map(|k| (k as f32 / sides as f32 * std::f32::consts::TAU).sin_cos())
                .map(|(s, c)| Vec3::new(c * r, s * r, z))
                .collect()
        };
        let mut length = 0.0;
        for w in profile.windows(2) {
            let ([r0, z0], [r1, z1]) = (w[0], w[1]);
            let step = (r1 - r0).hypot(z1 - z0);
            let slope = Vec2::new(z1 - z0, r0 - r1).normalize_or(Vec2::X);
            let normals = ring(slope.x, slope.y);
            let rings =
                [ring(r0, z0), ring(r1, z1)].map(|r| r.into_iter().map(|v| v + at).collect());
            self.skin(
                &rings,
                &[normals.clone(), normals],
                &[length, length + step],
                r0.max(r1) * std::f32::consts::TAU,
            );
            length += step;
        }
    }
}

/// Metres from the origin of a shape to its farthest point. Far larger ones make later work explode.
const FARTHEST: f32 = 10_000.0;

fn point(t: &Table) -> mlua::Result<Vec3> {
    let v = Vec3::new(
        t.get(1)?,
        t.get(2)?,
        t.get::<Option<f32>>(3)?.unwrap_or(0.0),
    );
    // Also false for numbers that are not finite.
    match v.abs().max_element() <= FARTHEST && !v.is_nan() {
        true => Ok(v),
        false => Err(mlua::Error::runtime(
            "a point lies more than 10 km from the origin of the shape",
        )),
    }
}

fn points(t: &Table) -> mlua::Result<Vec<Vec3>> {
    t.sequence_values::<Table>().map(|p| point(&p?)).collect()
}

fn pairs(t: &Table) -> mlua::Result<Vec<[f32; 2]>> {
    Ok(points(t)?.into_iter().map(|p| [p.x, p.y]).collect())
}

fn sides(n: Option<usize>) -> usize {
    n.unwrap_or(12).clamp(3, 96)
}

pub(crate) const LONGEST_SCRIPT: Duration = Duration::from_secs(10);
pub(crate) const TOO_LONG: &str = "the script ran longer than 10 seconds";
/// More than a shape may have; drawing stops here before it fills the memory.
pub(crate) const MOST_DRAWN: usize = 2_000_000;

/// Scripts come from agents, also from those of external users. Lua's base library would let them read files (`dofile`,
/// `loadfile`), run bytecode that it does not check (`load`, `string.dump`) and outlive the time limit (`__gc` runs
/// without the hook, `pcall` swallows its error, the handler of `xpcall` runs while it is off).
fn lock_in(lua: &Lua, start: Instant) -> mlua::Result<()> {
    let late = lua.create_function(move |_, ()| Ok(start.elapsed() > LONGEST_SCRIPT))?;
    lua.load(
        r#"
        local late, message = ...
        local protected, metatable = pcall, setmetatable
        local pack, unpack, raw, fail, kind = table.pack, table.unpack, rawget, error, type
        dofile, loadfile, load, xpcall, string.dump = nil, nil, nil, nil, nil
        print = function() end
        local function after(r)
            if late() then fail(message, 0) end
            return unpack(r, 1, r.n)
        end
        pcall = function(...) return after(pack(protected(...))) end
        setmetatable = function(t, m)
            if kind(m) == "table" and raw(m, "__gc") ~= nil then fail("__gc is not available") end
            return metatable(t, m)
        end
    "#,
    )
    .call((late, TOO_LONG))
}

/// The height of the ground below a point of the world.
pub(crate) type Ground = Rc<dyn Fn(Vec3) -> Result<Option<f32>>>;

/// Runs a script. `ground` answers in the world; `origin` is where the shape will stand.
pub fn run_script(
    name: Arc<str>,
    script: &str,
    params: &serde_json::Value,
    origin: Vec3,
    ground: Option<Arc<Caster>>,
    known_material: &dyn Fn(&str) -> bool,
) -> Result<Shape> {
    let below = move |from: Vec3| {
        let hit = ground
            .as_ref()
            .and_then(|c| c.below(from.x, from.y, from.z, |_| true));
        hit.map(|h| h.pos.z)
    };
    // The test program cannot be started as the one that runs a script; tests/sandbox.rs covers that.
    let mesh = match cfg!(test) {
        true => draw(script, params, origin, Rc::new(move |p| Ok(below(p))))?,
        false => sandbox::draw(&sandbox::myself()?, script, params, origin, &below)?,
    };
    if !mesh.triangles.keys().any(|k| k.0 != COLLISION_DETAIL) {
        bail!("the script drew nothing");
    }
    for (_, m) in mesh.triangles.keys().filter(|k| k.0 != COLLISION_DETAIL) {
        if m.is_empty() {
            bail!("call mat(name) or color(r,g,b) before drawing");
        }
        if !known_material(m) {
            bail!("there is no material {m}; search with the tool `materials`");
        }
    }
    // Also what only collides: the name is written into the model file as it is.
    let collision = mesh.triangles.keys().filter(|k| k.0 == COLLISION_DETAIL);
    if let Some((_, m)) = collision
        .into_iter()
        .find(|(_, m)| !m.is_empty() && !known_material(m))
    {
        bail!("there is no material {m}; search with the tool `materials`");
    }
    if mesh.count() > 1_000_000 {
        bail!("{} triangles is too many for one object", mesh.count());
    }
    Ok(mesh.into_shape(name, None, Some(script.to_owned())))
}

/// The Lua part of `run_script`. `sandbox` runs it in a process of its own.
pub(crate) fn draw(
    script: &str,
    params: &serde_json::Value,
    origin: Vec3,
    ground: Ground,
) -> Result<Mesh> {
    let lua = Lua::new_with(
        StdLib::MATH | StdLib::TABLE | StdLib::STRING,
        LuaOptions::default(),
    )
    .map_err(|e| anyhow!("{e}"))?;
    lua.set_memory_limit(512 << 20)
        .map_err(|e| anyhow!("{e}"))?;
    let start = Instant::now();
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(50_000),
        move |_, _| match start.elapsed() > LONGEST_SCRIPT {
            true => Err(mlua::Error::runtime(TOO_LONG)),
            false => Ok(VmState::Continue),
        },
    )
    .map_err(|e| anyhow!("{e}"))?;
    let pen = Rc::new(RefCell::new(Pen {
        mesh: Mesh::default(),
        material: String::new(),
        repeat: 2.0,
        detail: SMALLEST,
        color: None,
        random: 0x2545_F491_4F6C_DD1D,
        drawn: 0,
    }));
    install(&lua, &pen, params, origin, ground).map_err(|e| anyhow!("{e}"))?;
    lock_in(&lua, start).map_err(|e| anyhow!("{e}"))?;
    lua.load(script)
        .set_name("script")
        .set_mode(mlua::chunk::ChunkMode::Text)
        .exec()
        .map_err(|e| anyhow!("{e}"))?;
    drop(lua);
    let mesh = std::mem::take(&mut pen.borrow_mut().mesh);
    Ok(mesh)
}

fn install(
    lua: &Lua,
    pen: &Rc<RefCell<Pen>>,
    params: &serde_json::Value,
    origin: Vec3,
    ground: Ground,
) -> mlua::Result<()> {
    let g = lua.globals();
    let failed = |e: anyhow::Error| mlua::Error::runtime(e.to_string());
    macro_rules! tool {
        ($name:literal, |$pen:ident, $args:tt : $of:ty| $body:expr) => {{
            let pen = pen.clone();
            g.set(
                $name,
                lua.create_function(move |_, $args: $of| {
                    #[allow(unused_mut)]
                    let mut $pen = pen.borrow_mut();
                    $body
                })?,
            )?;
        }};
    }
    g.set("p", lua.to_value(params)?)?;
    tool!("mat", |pen, name: String| {
        pen.material = name;
        pen.color = None;
        Ok(())
    });
    tool!("color", |pen,
                    (r, g, b, kind): (
        f32,
        f32,
        f32,
        Option<String>
    )| {
        let kind = kind.unwrap_or("matt".into());
        let name = format!("agents_color_{kind}");
        if !is_color(&name) {
            return Err(mlua::Error::runtime(
                "the kind of a colour is matt, gloss or metal",
            ));
        }
        pen.color = Some(palette_uv([r, g, b].map(|c| c.clamp(0.0, 255.0) as u8)));
        pen.material = name;
        Ok(())
    });
    tool!("uv", |pen, metres: f32| {
        pen.repeat = metres.max(0.001);
        Ok(())
    });
    tool!("tri", |pen, (a, b, c): (Table, Table, Table)| {
        pen.face([point(&a)?, point(&b)?, point(&c)?]);
        Ok(())
    });
    tool!("quad", |pen,
                   (a, b, c, d, uv): (
        Table,
        Table,
        Table,
        Table,
        Option<Table>
    )| {
        let uv = uv
            .map(|t| Ok::<_, mlua::Error>([t.get(1)?, t.get(2)?, t.get(3)?, t.get(4)?]))
            .transpose()?;
        pen.quad([point(&a)?, point(&b)?, point(&c)?, point(&d)?], uv);
        Ok(())
    });
    tool!("poly", |pen, list: Table| pen
        .polygon(&points(&list)?)
        .map_err(failed));
    tool!("box", |pen, t: Table| {
        let at = point(&t.get("at")?)?;
        let s = point(&t.get("size")?)?;
        let (sin, cos) = t
            .get::<Option<f32>>("yaw")?
            .unwrap_or(0.0)
            .to_radians()
            .sin_cos();
        let c = |x: f32, y: f32, z: f32| {
            let (x, y) = (x * s.x / 2.0, y * s.y / 2.0);
            at + Vec3::new(x * cos - y * sin, x * sin + y * cos, z * s.z)
        };
        let ring = [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)];
        for i in 0..4 {
            let ((ax, ay), (bx, by)) = (ring[i], ring[(i + 1) % 4]);
            pen.quad(
                [c(ax, ay, 0.), c(bx, by, 0.), c(bx, by, 1.), c(ax, ay, 1.)],
                None,
            );
        }
        pen.quad(ring.map(|(x, y)| c(x, y, 1.)), None);
        pen.quad(
            [3, 2, 1, 0].map(|i: usize| c(ring[i].0, ring[i].1, 0.)),
            None,
        );
        Ok(())
    });
    tool!("prism", |pen,
                    (outline, z0, z1, top): (
        Table,
        f32,
        f32,
        Option<String>
    )| {
        let mut o = points(&outline)?;
        let area: f32 = (0..o.len())
            .map(|i| o[i].perp_dot_xy(o[(i + 1) % o.len()]))
            .sum();
        if area < 0.0 {
            o.reverse();
        }
        for i in 0..o.len() {
            let (a, b) = (o[i], o[(i + 1) % o.len()]);
            let at = |p: Vec3, z| Vec3::new(p.x, p.y, z);
            pen.quad([at(a, z0), at(b, z0), at(b, z1), at(a, z1)], None);
        }
        let cap: Vec<Vec3> = o.iter().map(|p| Vec3::new(p.x, p.y, z1)).collect();
        let walls = pen.material.clone();
        pen.material = top.unwrap_or_else(|| walls.clone());
        let done = pen.polygon(&cap).map_err(failed);
        pen.material = walls;
        done
    });
    tool!("sweep", |pen,
                    (path, profile, closed): (
        Table,
        Table,
        Option<bool>
    )| {
        pen.sweep(&points(&path)?, &pairs(&profile)?, closed.unwrap_or(false))
            .map_err(failed)
    });
    tool!(
        "tube",
        |pen, (path, radius, n): (Table, f32, Option<usize>)| {
            pen.tube(&points(&path)?, radius, sides(n)).map_err(failed)
        }
    );
    tool!("lathe", |pen,
                    (at, profile, n): (
        Table,
        Table,
        Option<usize>
    )| {
        pen.lathe(point(&at)?, &pairs(&profile)?, sides(n));
        Ok(())
    });
    tool!("rand", |pen, (a, b): (Option<f64>, Option<f64>)| {
        pen.random ^= pen.random << 13;
        pen.random ^= pen.random >> 7;
        pen.random ^= pen.random << 17;
        let r = (pen.random >> 11) as f64 / (1u64 << 53) as f64;
        let (a, b) = (a.unwrap_or(0.0), b.unwrap_or(1.0));
        Ok(a + (b - a) * r)
    });
    g.set(
        "ground",
        lua.create_function(move |_, (x, y, z): (f32, f32, Option<f32>)| {
            let from = origin + Vec3::new(x, y, z.unwrap_or(50.0));
            let hit = ground(from).map_err(|e| mlua::Error::runtime(e.to_string()))?;
            Ok(hit.map(|z| z - origin.z))
        })?,
    )?;
    let within = |pen: Rc<RefCell<Pen>>, detail: Option<i32>| {
        move |f: Function, d: i32| -> mlua::Result<()> {
            let before = std::mem::replace(&mut pen.borrow_mut().detail, detail.unwrap_or(d));
            let done = f.call::<()>(());
            pen.borrow_mut().detail = before;
            done
        }
    };
    let collision = within(pen.clone(), Some(COLLISION_DETAIL));
    g.set(
        "collision",
        lua.create_function(move |_, f: Function| collision(f, 0))?,
    )?;
    let lod_pen = pen.clone();
    let level = within(pen.clone(), None);
    g.set(
        "lod",
        lua.create_function(move |_, (pixels, f): (i32, Function)| {
            // The coarse version takes the smallest number; the full one starts where it ends.
            let mut moved = BTreeMap::new();
            {
                let mut pen = lod_pen.borrow_mut();
                let pixels = pixels.clamp(SMALLEST + 1, 5000);
                for ((d, m), l) in std::mem::take(&mut pen.mesh.triangles) {
                    moved.insert((if d == SMALLEST { pixels } else { d }, m), l);
                }
            }
            level(f, SMALLEST)?;
            let mut pen = lod_pen.borrow_mut();
            pen.mesh.triangles.extend(moved);
            pen.detail = pixels.clamp(SMALLEST + 1, 5000);
            Ok(())
        })?,
    )?;
    Ok(())
}

trait PerpDot {
    fn perp_dot_xy(self, o: Self) -> f32;
}
impl PerpDot for Vec3 {
    fn perp_dot_xy(self, o: Self) -> f32 {
        self.x * o.y - self.y * o.x
    }
}

/// A shape must have at least one triangle to be worth keeping.
pub fn not_empty(shape: Shape) -> Result<Shape> {
    (!shape.parts.is_empty())
        .then_some(shape)
        .context("nothing would be left")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(script: &str) -> Result<Shape> {
        run_script(
            "t".into(),
            script,
            &json!({"w": 4.0}),
            Vec3::ZERO,
            None,
            &|m| m != "nope",
        )
    }

    #[test]
    fn a_script_reaches_no_files_and_cannot_outlive_its_time() {
        for gone in [
            "dofile",
            "loadfile",
            "load",
            "xpcall",
            "string.dump",
            "io",
            "os",
            "require",
        ] {
            run(&format!(
                "assert({gone} == nil) mat('m') box{{at={{0,0,0}},size={{1,1,1}}}}"
            ))
            .unwrap();
        }
        run("assert(pcall(error, 'x') == false) mat('m') box{at={0,0,0},size={1,1,1}}").unwrap();
        run("setmetatable({}, {__index = math}) mat('m') box{at={0,0,0},size={1,1,1}}").unwrap();
        assert!(run("setmetatable({}, {__gc = function() end})").is_err());
        let spin = "while true do pcall(function() while true do end end) end";
        let e = run(spin).err().unwrap().to_string();
        assert!(e.contains(TOO_LONG), "{e}");
    }

    /// Volume by the divergence theorem: positive only when all faces point outward.
    fn volume(s: &Shape) -> f32 {
        s.finest_parts()
            .flat_map(|p| (0..p.index_count / 3).map(|t| s.triangle(p, t)))
            .map(|[a, b, c]| a.dot(b.cross(c)) / 6.0)
            .sum()
    }

    #[test]
    fn closed_solids_have_the_right_volume_and_face_outward() {
        let v = volume(&run("mat('m') box{at={5,5,1}, size={p.w,2,3}, yaw=30}").unwrap());
        assert!((v - 24.0).abs() < 1e-3, "{v}");
        let v = volume(&run("mat('m') tube({{0,0,0},{0,0,2}}, 1, 64)").unwrap());
        assert!((v - std::f32::consts::TAU).abs() < 0.02, "{v}");
        let v = volume(&run("mat('m') lathe({0,0,0}, {{0,0},{1,0},{1,2},{0,2}}, 64)").unwrap());
        assert!((v - std::f32::consts::TAU).abs() < 0.02, "{v}");
    }

    #[test]
    fn a_swept_road_faces_up_and_keeps_its_width() {
        let s = run("mat('m') sweep({{0,0,0},{10,0,0},{10,10,0}}, {{-2,0},{2,0}})").unwrap();
        for p in &s.parts {
            for t in 0..p.index_count / 3 {
                let [a, b, c] = s.triangle(p, t);
                assert!((b - a).cross(c - a).z > 0.0);
            }
        }
        assert_eq!((s.min.y, s.max.x), (-2.0, 12.0));
    }

    #[test]
    fn levels_and_collision_get_their_own_nodes() {
        let s = run("mat('m') box{at={0,0,0},size={1,1,1}} lod(60, function() quad({0,0,0},{1,0,0},{1,0,1},{0,0,1}) end) collision(function() box{at={0,0,0},size={1,1,1}} end)").unwrap();
        let details: Vec<i32> = s.parts.iter().map(|p| p.detail).collect();
        assert_eq!(details, [60, 2, COLLISION_DETAIL]);
        assert_eq!(s.triangles(), 12);
    }

    #[test]
    fn bad_scripts_are_refused() {
        assert!(run("mat('nope') box{at={0,0,0},size={1,1,1}}").is_err());
        assert!(run("box{at={0,0,0},size={1,1,1}}").is_err());
        let hidden = "mat('m') box{at={0,0,0},size={1,1,1}} \
                      collision(function() mat('nope') box{at={0,0,0},size={1,1,1}} end)";
        assert!(run(hidden).is_err());
        assert!(run("while true do end").is_err());
        assert!(run("os.exit(1)").is_err());
    }

    #[test]
    fn cutting_by_connection_leaves_the_neighbour() {
        let s = run("mat('m') box{at={0,0,0},size={1,1,1}} box{at={2,0,0},size={1,1,1}}").unwrap();
        let c = cut(
            &s,
            "piece".into(),
            Some(Vec3::new(2.0, 0.0, 1.0)),
            Some("paint"),
            |_, _| true,
        )
        .unwrap();
        assert_eq!((c.piece.triangles(), c.rest.triangles()), (12, 12));
        assert_eq!(c.piece.materials(), ["paint"]);
        assert_eq!(c.rest.materials(), ["m"]);
        assert!(c.piece.min.x > 1.0 && c.rest.max.x < 1.0);
    }

    #[test]
    fn what_a_cut_leaves_is_seen_from_as_far_as_before() {
        let script = "mat('m') box{at={0,0,0},size={1,1,1}} box{at={99,0,0},size={1,1,1}} \
                      lod(400, function() box{at={0.1,0,0},size={1.2,1,1}} box{at={99.1,0,0},size={1.2,1,1}} end)";
        let s = run(script).unwrap();
        let c = cut(&s, "piece".into(), None, None, |_, t| t[0].x > 50.0).unwrap();
        assert!(c.rest.max.x < 2.0);
        // The game goes by the size on screen, so the distance is radius / detail number.
        let distance = |s: &Shape| s.radius() / s.finest() as f32;
        assert!((distance(&c.rest) / distance(&s) - 1.0).abs() < 0.15);
        // Of what is gone nearby nothing may stay in the far-away version, also where that is a bit wider.
        let all = cut(&s, "piece".into(), None, None, |_, t| {
            t.iter().all(|v| v.x < 100.0)
        })
        .unwrap();
        assert!(all.rest.parts.is_empty());
    }
}
