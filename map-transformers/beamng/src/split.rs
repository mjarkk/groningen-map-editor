//! What becomes of every object of the map, and which square its geometry goes to.
//!
//! - What scripts of the game look up when the level starts stays an object of the level file.
//! - Models that stand on the map often stay models: a copy costs next to nothing once the first one is loaded.
//! - All else stands there once. It is cut along the squares of a grid and joined per material, because every model takes a
//!   material slot for each of its materials.

use std::collections::{BTreeMap, HashMap};

use glam::{DAffine3, DVec3, Vec3, Vec3A};
use serde_json::Value;

use crate::cdae::Vertex;
use crate::rays::{Hit, Tree};
use crate::solid;
use crate::store::{COLLISION, Map, Mesh, Object, Shape};

/// Metres of a square that is either near or far.
pub const CELL: f64 = 256.0;
/// From this many copies a model stays a model.
const COPIES: usize = 4;
/// Metres; what is larger is joined however often it is there, so that the far view has it.
const LARGEST_PROP: f64 = 25.0;

/// Fields that make the game's scripts look an object up when the level starts.
const LOOKED_UP: [&str; 2] = ["signalInstance", "dynamic"];
/// What a copy of a model gives those of its materials that ask for it.
pub const TINT: [&str; 5] =
    ["instanceColor", "instanceColor1", "instanceColor2", "nightEmissive", "nightEmissiveColor"];

pub type Cell = (i32, i32);

pub fn cell_of(x: f64, y: f64, side: f64) -> Cell {
    ((x / side).floor() as i32, (y / side).floor() as i32)
}

pub fn corner(c: Cell, side: f64) -> DVec3 {
    DVec3::new(f64::from(c.0) * side, f64::from(c.1) * side, 0.0)
}

#[derive(Clone, Copy)]
pub struct Bounds {
    pub min: Vec3,
    pub max: Vec3,
}

impl Bounds {
    pub const NONE: Self = Self { min: Vec3::MAX, max: Vec3::MIN };
    pub fn add(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }
    pub fn corners(&self) -> impl Iterator<Item = Vec3> {
        let b = *self;
        (0..8).map(move |i| {
            let pick = |bit: i32, a: f32, b: f32| if i & bit == 0 { a } else { b };
            Vec3::new(
                pick(1, b.min.x, b.max.x),
                pick(2, b.min.y, b.max.y),
                pick(4, b.min.z, b.max.z),
            )
        })
    }
}

pub fn bounds(mesh: &Mesh, shape: &Shape) -> Bounds {
    let mut b = Bounds::NONE;
    for p in &shape.parts {
        let own = &mesh.vertices[p.first_vertex as usize..(p.first_vertex + p.vertex_count) as usize];
        own.iter().for_each(|v| b.add(v.pos.into()));
    }
    b
}

/// Low and high x and y of a placed box.
pub fn placed(b: &Bounds, at: &DAffine3) -> [f64; 4] {
    b.corners().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |r, c| {
        let p = at.transform_point3(c.as_dvec3());
        [r[0].min(p.x), r[1].min(p.y), r[2].max(p.x), r[3].max(p.y)]
    })
}

/// The same for a body of water, whose place is the middle of its surface.
pub fn wet(water: &Object) -> [f64; 4] {
    placed(&Bounds { min: Vec3::new(-0.5, -0.5, 0.0), max: Vec3::new(0.5, 0.5, 0.0) }, &water.transform())
}

pub struct Placed<'a> {
    pub object: &'a Object,
    pub shape: usize,
    pub at: DAffine3,
}

#[derive(Default)]
pub struct Split<'a> {
    /// Stays in the level file.
    pub fixed: Vec<&'a Object>,
    pub props: Vec<Placed<'a>>,
    /// Per square what lies in it, at least partly.
    pub joined: BTreeMap<Cell, Vec<usize>>,
    pub once: Vec<Placed<'a>>,
    pub water: Vec<&'a Object>,
}

/// `bounds` is per shape.
pub fn split<'a>(map: &'a Map, bounds: &[Bounds]) -> Split<'a> {
    let mut copies: HashMap<usize, usize> = HashMap::new();
    for s in map.objects.iter().filter_map(|o| o.shape) {
        *copies.entry(s).or_default() += 1;
    }
    let mut out = Split::default();
    for object in &map.objects {
        if object.class == "WaterBlock" {
            out.water.push(object);
            continue;
        }
        let shape = object.shape.filter(|_| object.class == "TSStatic");
        let Some(shape) = shape.filter(|_| !LOOKED_UP.iter().any(|f| object.fields.contains_key(*f))) else {
            out.fixed.push(object);
            continue;
        };
        let at = object.transform();
        let own = Placed { object, shape, at };
        let b = &bounds[shape];
        let [x0, y0, x1, y1] = placed(b, &at);
        if b.min.x > b.max.x {
            continue;
        }
        let wide = (x1 - x0).max(y1 - y0);
        // Trees get a board for far away.
        if map.shapes[shape].plant || (copies[&shape] >= COPIES && wide <= LARGEST_PROP) {
            out.props.push(own);
            continue;
        }
        let (low, high) = (cell_of(x0, y0, CELL), cell_of(x1, y1, CELL));
        for x in low.0..=high.0 {
            for y in low.1..=high.1 {
                out.joined.entry((x, y)).or_default().push(out.once.len());
            }
        }
        out.once.push(own);
    }
    out
}

/// The part of a polygon on the inner side of a line across x or y.
fn clip(p: &[Vertex], axis: usize, at: f32, keep_above: bool) -> Vec<Vertex> {
    let side = |v: &Vertex| if keep_above { v.pos[axis] - at } else { at - v.pos[axis] };
    let mut out = Vec::with_capacity(p.len() + 1);
    for (i, a) in p.iter().enumerate() {
        let b = &p[(i + 1) % p.len()];
        let (da, db) = (side(a), side(b));
        if da >= 0.0 {
            out.push(*a);
        }
        if (da > 0.0 && db < 0.0) || (da < 0.0 && db > 0.0) {
            // From the same end for both squares, so that they get the same point.
            let first = a.pos.to_array() <= b.pos.to_array();
            let (a, b, da, db) = if first { (a, b, da, db) } else { (b, a, db, da) };
            let t = da / (da - db);
            let mut pos = a.pos.lerp(b.pos, t);
            pos[axis] = at;
            let normal = a.normal.lerp(b.normal, t).normalize_or(a.normal);
            out.push(Vertex { pos, normal, uv: a.uv.lerp(b.uv, t) });
        }
    }
    out
}

/// Metres that water in a view from afar lies below the real one, which covers it from closer by.
const SUNK: f32 = 0.1;

/// Triangles of a square, counted from its corner.
#[derive(Clone, Default)]
pub struct Soup {
    /// Corners, three per triangle.
    pub corners: Vec<Vertex>,
    /// Per triangle, in [`Map::materials`].
    pub materials: Vec<u32>,
    /// Per triangle the object that it comes from: in [`Split::once`].
    pub owner: Vec<u32>,
}

impl Soup {
    pub fn len(&self) -> usize {
        self.materials.len()
    }
    pub fn tree(&self) -> Tree {
        Tree::new(self.corners.iter().map(|v| v.pos.into()))
    }
    pub fn keep(&mut self, stays: impl Fn(usize) -> bool) {
        let list: Vec<usize> = (0..self.len()).filter(|i| stays(*i)).collect();
        self.corners = list.iter().flat_map(|i| self.triangle(*i)).collect();
        self.materials = list.iter().map(|i| self.materials[*i]).collect();
        self.owner = list.iter().map(|i| self.owner[*i]).collect();
    }
    pub fn push(&mut self, t: [Vertex; 3], material: u32, owner: u32) {
        self.corners.extend(t);
        self.materials.push(material);
        self.owner.push(owner);
    }
    pub fn triangle(&self, i: usize) -> [Vertex; 3] {
        [0, 1, 2].map(|c| self.corners[3 * i + c])
    }

    /// Adds the surface of a body of water, as far as it lies in the square.
    pub fn add_water(&mut self, water: &Object, material: u32, square: (DVec3, f64)) {
        let (from, side) = (square.0, square.1 as f32);
        let at = water.transform();
        let mut rest: Vec<Vertex> = [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)]
            .map(|(x, y)| at.transform_point3(DVec3::new(x, y, 0.0)) - from)
            .map(|p| Vertex { pos: p.as_vec3() - Vec3::Z * SUNK, normal: Vec3::Z, ..Default::default() })
            .to_vec();
        for (axis, at, above) in [(0, 0.0, true), (0, side, false), (1, 0.0, true), (1, side, false)] {
            rest = clip(&rest, axis, at, above);
        }
        for i in 2..rest.len() {
            self.push([rest[0], rest[i - 1], rest[i]], material, 0);
        }
    }

    /// Adds what of a placed model lies in the square with this corner and side.
    pub fn add(&mut self, map: &Map, p: &Placed, owner: u32, mesh: &Mesh, square: (DVec3, f64), what: What) {
        let (from, side) = square;
        let side = side as f32;
        let upright = p.at.matrix3.inverse().transpose();
        let mirrored = p.at.matrix3.determinant() < 0.0;
        let shape = &map.shapes[p.shape];
        let kind = p.object.text("collisionType").unwrap_or("Collision Mesh");
        let hidden = what == What::Hit && !matches!(kind, "None" | "Visible Mesh" | "Visible Mesh Final");
        let tight = if hidden { solid::tight(map, shape, mesh) } else { None };
        let parts: Vec<_> = match (what, kind) {
            (What::Drawn, _) | (What::Hit, "Visible Mesh" | "Visible Mesh Final") => shape.finest().collect(),
            (What::Hit, "None") => return,
            _ if tight.is_some() => shape.finest().filter(|p| solid::is_firm(map, shape, p)).collect(),
            (What::Hit, _) => shape.parts.iter().filter(|p| p.detail == COLLISION).collect(),
        };
        for part in parts {
            let first = part.first_vertex as usize;
            let own = &mesh.vertices[first..first + part.vertex_count as usize];
            let placed: Vec<Vertex> = own
                .iter()
                .map(|v| Vertex {
                    pos: (p.at.transform_point3(Vec3::from(v.pos).as_dvec3()) - from).as_vec3(),
                    normal: (upright * v.normal().as_dvec3()).normalize_or(DVec3::Z).as_vec3(),
                    uv: v.uv.into(),
                })
                .collect();
            for t in mesh.triangles(part) {
                if tight.is_some_and(|b| !solid::is_in(mesh, t, b)) {
                    continue;
                }
                let mut t = t.map(|i| placed[i - first]);
                if mirrored {
                    t.swap(1, 2);
                }
                let low = t[0].pos.min(t[1].pos).min(t[2].pos);
                let high = t[0].pos.max(t[1].pos).max(t[2].pos);
                if high.x < 0.0 || high.y < 0.0 || low.x >= side || low.y >= side {
                    continue;
                }
                if (t[1].pos - t[0].pos).cross(t[2].pos - t[0].pos).length_squared() < 1e-14 {
                    continue;
                }
                let inside = low.x >= 0.0 && low.y >= 0.0 && high.x <= side && high.y <= side;
                if inside {
                    self.push(t, part.material as u32, owner);
                    continue;
                }
                let mut rest = t.to_vec();
                for (axis, at, above) in [(0, 0.0, true), (0, side, false), (1, 0.0, true), (1, side, false)] {
                    rest = clip(&rest, axis, at, above);
                }
                for i in 2..rest.len() {
                    let t = [rest[0], rest[i - 1], rest[i]];
                    if (t[1].pos - t[0].pos).cross(t[2].pos - t[0].pos).length_squared() > 1e-10 {
                        self.push(t, part.material as u32, owner);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum What {
    Drawn,
    Hit,
}

/// What an object gives the materials that ask for it, as a text to compare.
pub fn tint(o: &Object) -> String {
    let own: BTreeMap<&str, &Value> =
        TINT.iter().filter_map(|k| o.fields.get(*k).map(|v| (*k, v))).collect();
    if own.is_empty() { String::new() } else { serde_json::to_string(&own).unwrap_or_default() }
}

/// Per triangle the width of the loose part that it belongs to: of its widest face, or of its body where that is thicker.
/// `parts` are from [`loose_parts`].
pub fn widths(s: &Soup, parts: &[u32]) -> Vec<f32> {
    let count = parts.iter().max().map_or(0, |m| *m as usize + 1);
    let mut sum = vec![(Vec3::ZERO, 0.0f32); count];
    let mut around = vec![Bounds::NONE; count];
    let mut widest = vec![0.0f32; count];
    for (i, &p) in parts.iter().enumerate() {
        let t = s.triangle(i).map(|v| v.pos);
        let twice = (t[1] - t[0]).cross(t[2] - t[0]).length();
        let longest = (0..3).map(|k| t[k].distance(t[(k + 1) % 3])).fold(0.0, f32::max);
        // The height of a triangle on its longest side.
        widest[p as usize] = widest[p as usize].max(twice / longest.max(1e-6));
        sum[p as usize].0 += t[0] + t[1] + t[2];
        sum[p as usize].1 += 3.0;
        t.iter().for_each(|q| around[p as usize].add(*q));
    }
    let width: Vec<f32> = (0..count)
        .map(|p| {
            let mut e = (around[p].max - around[p].min).to_array();
            e.sort_by(f32::total_cmp);
            // Upright and level things show their true sides in the box; a slanting one looks wider, which only keeps it longer.
            widest[p].min(e[1]).max(e[0].min(e[1]))
        })
        .collect();
    parts.iter().map(|p| width[*p as usize]).collect()
}

/// Per triangle the number of its loose part: triangles that share corners, to the millimetre, within one object.
pub fn loose_parts(s: &Soup) -> Vec<u32> {
    let mut root: Vec<u32> = vec![];
    fn find(root: &mut [u32], mut i: u32) -> u32 {
        while root[i as usize] != i {
            root[i as usize] = root[root[i as usize] as usize];
            i = root[i as usize];
        }
        i
    }
    let mut seen: HashMap<(u32, [i32; 3]), u32> = HashMap::with_capacity(s.len());
    let mut first = Vec::with_capacity(s.len());
    for i in 0..s.len() {
        let c = [0, 1, 2].map(|k| {
            let key = (s.corners[3 * i + k].pos * 1000.0).round().as_ivec3().to_array();
            *seen.entry((s.owner[i], key)).or_insert_with(|| {
                root.push(root.len() as u32);
                root.len() as u32 - 1
            })
        });
        for k in [1, 2] {
            let (a, b) = (find(&mut root, c[0]), find(&mut root, c[k]));
            root[a as usize] = b;
        }
        first.push(c[0]);
    }
    let mut number: HashMap<u32, u32> = HashMap::new();
    let each = first.into_iter().map(|c| {
        let next = number.len() as u32;
        *number.entry(find(&mut root, c)).or_insert(next)
    });
    each.collect()
}

/// Per loose part whether it lies against something larger, within `gap` metres, over nearly all of its surface: a frame on
/// a wall, paint on a road. Without it the wall or road is still there.
pub fn trims(s: &Soup, parts: &[u32], tree: &Tree, widest: f32, gap: f32) -> Vec<bool> {
    let count = parts.iter().max().map_or(0, |m| *m as usize + 1);
    let mut around = vec![Bounds::NONE; count];
    let mut size = vec![0f32; count];
    let mut lists: Vec<Vec<u32>> = vec![vec![]; count];
    for (i, &p) in parts.iter().enumerate() {
        let t = s.triangle(i).map(|v| v.pos);
        t.iter().for_each(|q| around[p as usize].add(*q));
        size[p as usize] += (t[1] - t[0]).cross(t[2] - t[0]).length() / 2.0;
        lists[p as usize].push(i as u32);
    }
    (0..count)
        .map(|p| {
            let mut wide = (around[p].max - around[p].min).to_array();
            wide.sort_by(f32::total_cmp);
            if wide[1] > widest || wide[0] > 2.0 * gap + widest {
                return false;
            }
            let step = lists[p].len().div_ceil(12);
            let (mut on, mut all) = (0, 0);
            for &i in lists[p].iter().step_by(step) {
                let t = s.triangle(i as usize).map(|v| Vec3A::from(v.pos));
                let up = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
                let middle = (t[0] + t[1] + t[2]) / 3.0;
                let other = |h: &Hit| {
                    let q = parts[h.triangle as usize] as usize;
                    q != p && size[q] > 2.0 * size[p]
                };
                // A box has a face on every side; one of the six directions leads to what it hangs on.
                let near = [-up, up, Vec3A::X, Vec3A::NEG_X, Vec3A::Y, Vec3A::NEG_Y, Vec3A::NEG_Z]
                    .iter()
                    .any(|d| tree.cast(middle, *d, gap, other).is_some());
                all += 1;
                on += usize::from(near);
            }
            on * 10 >= all * 9
        })
        .collect()
}
