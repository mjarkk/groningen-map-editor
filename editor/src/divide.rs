//! Dividing a whole map into tiles: every object gets the tile it belongs to, and what lies across a border is cut there.
//!
//! A house stays whole: it goes to one tile with all its walls, windows and roofs, also where these are pieces of other models. For
//! that the outlines of the buildings are needed, from the register of the municipality. All else is cut exactly on the border.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use glam::{DAffine3, DMat3, DVec2, DVec3, Vec3};
use parking_lot::Mutex;
use rayon::prelude::*;
use serde_json::Value;
use shared::grid::{ORIGIN, Place, Tile};

use crate::build::{Mesh, Triangle, resize_levels};
use crate::model::{
    COLLISION_DETAIL, Material, Object, Shape, Vertex, World, bounds, pack_normal, unpack_normal,
};
use crate::store::Scratch;

/// Sills, gutters and signs stick out of the outline of a house this far.
const EAVES: f64 = 0.8;
/// A triangle that reaches further from the house is ground or paving.
const NEAR: f64 = 3.0;
/// A building that reaches further into the next tile than this is cut like all else.
const LONGEST: f64 = 100.0;
/// A model wider than this belongs to the map as a whole.
const WIDEST: f64 = 3000.0;
/// Water that reaches further than this over the border is divided into smaller boxes.
const WATER: f64 = 60.0;
/// Nearer to a border than this is on it.
const ON_LINE: f64 = 0.001;
/// Points lie on a grid of half a millimetre, which is what 32 bits give at two kilometres from the middle.
const POINTS: f64 = 2048.0;
const PICTURE: f32 = 8192.0;

/// The outlines of buildings that stand across a border, and the tile that gets each.
#[derive(Default)]
pub struct Buildings {
    list: Vec<Building>,
    cells: HashMap<(i32, i32), Vec<u32>>,
}

struct Building {
    outline: Vec<DVec2>,
    tile: Tile,
}

const CELL: f64 = 32.0;

fn cells(min: DVec2, max: DVec2) -> impl Iterator<Item = (i32, i32)> {
    let (a, b) = (
        (min / CELL).floor().as_ivec2(),
        (max / CELL).floor().as_ivec2(),
    );
    (a.x..=b.x).flat_map(move |x| (a.y..=b.y).map(move |y| (x, y)))
}

fn around(points: &[DVec2]) -> (DVec2, DVec2) {
    let start = (DVec2::MAX, DVec2::MIN);
    points
        .iter()
        .fold(start, |(a, b), p| (a.min(*p), b.max(*p)))
}

impl Building {
    fn new(outline: Vec<DVec2>) -> Option<Self> {
        let sides = || (0..outline.len()).map(|i| (outline[i], outline[(i + 1) % outline.len()]));
        let from = *outline.first()?;
        let (mut twice, mut middle) = (0.0, DVec2::ZERO);
        for (a, b) in sides() {
            let part = (a - from).perp_dot(b - from);
            twice += part;
            middle += (a + b - 2.0 * from) * part;
        }
        if twice.abs() < 1.0 {
            return None;
        }
        let middle = from + middle / (3.0 * twice);
        let tile = Tile::at(middle.into());
        let furthest = outline.iter().map(|p| tile.outside((*p).into()));
        let furthest = furthest.fold(f64::MIN, f64::max);
        (furthest > -EAVES && furthest < LONGEST).then_some(Self { outline, tile })
    }

    /// Metres to the outline; negative inside.
    fn distance(&self, p: DVec2) -> f64 {
        let (mut nearest, mut inside) = (f64::MAX, false);
        for i in 0..self.outline.len() {
            let (a, b) = (self.outline[i], self.outline[(i + 1) % self.outline.len()]);
            let along = ((p - a).dot(b - a) / (b - a).length_squared().max(1e-12)).clamp(0.0, 1.0);
            nearest = nearest.min(p.distance_squared(a + (b - a) * along));
            if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) / (b.y - a.y) * (b.x - a.x) {
                inside = !inside;
            }
        }
        if inside {
            -nearest.sqrt()
        } else {
            nearest.sqrt()
        }
    }
}

impl Buildings {
    /// Reads all GeoJSON files below a folder whose name ends with `pand.geojson`, in RD New.
    pub fn read(folder: &Path) -> Result<Self> {
        fn find(folder: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
            let list = fs::read_dir(folder)
                .with_context(|| format!("cannot read {}", folder.display()))?;
            for entry in list {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    find(&entry.path(), out)?;
                } else if entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with("pand.geojson")
                {
                    out.push(entry.path());
                }
            }
            Ok(())
        }
        let mut files = vec![];
        find(folder, &mut files)?;
        files.sort_unstable();
        let read = |file: &PathBuf| -> Result<Vec<Building>> {
            let text = fs::read(file)?;
            let json: Value = serde_json::from_slice(&text)
                .with_context(|| format!("{} is not GeoJSON", file.display()))?;
            Ok(outlines(&json)
                .into_iter()
                .filter_map(Building::new)
                .collect())
        };
        let read: Vec<Vec<Building>> = files.par_iter().map(read).collect::<Result<_>>()?;
        let mut known = BTreeSet::new();
        let mut all = Self::default();
        for b in read.into_iter().flatten() {
            // Districts overlap, so the same house comes several times.
            let key = |p: &DVec2| ((p.x * 100.0) as i64, (p.y * 100.0) as i64);
            if known.insert(b.outline.iter().map(key).collect::<Vec<_>>()) {
                all.add(b);
            }
        }
        Ok(all)
    }

    fn add(&mut self, b: Building) {
        let (min, max) = around(&b.outline);
        for cell in cells(min - EAVES, max + EAVES) {
            self.cells
                .entry(cell)
                .or_default()
                .push(self.list.len() as u32);
        }
        self.list.push(b);
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The building that a point belongs to: the one it is in, or else the nearest.
    fn at(&self, p: DVec2) -> Option<&Building> {
        let cell = cells(p, p).next()?;
        let there = self
            .cells
            .get(&cell)?
            .iter()
            .map(|i| &self.list[*i as usize]);
        let there = there
            .map(|b| (b.distance(p), b))
            .filter(|(d, _)| *d < EAVES);
        there.min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, b)| b)
    }

    fn any_in(&self, min: DVec2, max: DVec2) -> bool {
        cells(min, max).any(|c| self.cells.contains_key(&c))
    }

    /// The tile of a small thing at this place.
    fn tile_of(&self, p: DVec2) -> Tile {
        self.at(p).map_or_else(|| Tile::at(p.into()), |b| b.tile)
    }
}

/// The outer rings of all areas that exist now.
fn outlines(json: &Value) -> Vec<Vec<DVec2>> {
    let ring = |v: &Value| -> Option<Vec<DVec2>> {
        let mut points: Vec<DVec2> = vec![];
        for p in v.as_array()? {
            let p = DVec2::new(p.get(0)?.as_f64()?, p.get(1)?.as_f64()?) - DVec2::from(ORIGIN);
            if points.last() != Some(&p) {
                points.push(p);
            }
        }
        if points.len() > 1 && points.first() == points.last() {
            points.pop();
        }
        (points.len() > 2).then_some(points)
    };
    let mut found = vec![];
    for f in json["features"].as_array().into_iter().flatten() {
        if !f["properties"]["eind_registratie"].is_null() {
            continue;
        }
        let c = &f["geometry"]["coordinates"];
        match f["geometry"]["type"].as_str() {
            Some("Polygon") => found.extend(ring(&c[0])),
            Some("MultiPolygon") => {
                let parts = c.as_array().into_iter().flatten();
                found.extend(parts.filter_map(|p| ring(&p[0])));
            }
            _ => {}
        }
    }
    found
}

/// A tile that a model may reach into, with its borders at hand.
struct Candidate {
    tile: Tile,
    outline: [DVec2; 4],
}

impl Candidate {
    fn new(tile: Tile) -> Self {
        Self {
            tile,
            outline: tile.outline().map(DVec2::from),
        }
    }

    /// Metres that a point lies inside each of the four borders.
    fn inside(&self, p: DVec2) -> [f64; 4] {
        std::array::from_fn(|i| {
            let (a, b) = (self.outline[i], self.outline[(i + 1) % 4]);
            let d = (b - a).normalize().perp_dot(p - a);
            if d.abs() < ON_LINE { 0.0 } else { d }
        })
    }

    fn reaches(&self, min: DVec2, max: DVec2) -> bool {
        let corners = [min, DVec2::new(max.x, min.y), max, DVec2::new(min.x, max.y)];
        let d = corners.map(|c| self.inside(c));
        (0..4).all(|side| d.iter().any(|d| d[side] > 0.0))
    }
}

fn candidates(min: DVec2, max: DVec2) -> Vec<Candidate> {
    let corners = [min, DVec2::new(max.x, min.y), max, DVec2::new(min.x, max.y)];
    let at = corners.map(|c| Tile::at(c.into()));
    let range =
        |v: [u32; 4]| v.iter().copied().min().unwrap_or(0)..=v.iter().copied().max().unwrap_or(0);
    let (xs, ys) = (range(at.map(|t| t.x)), range(at.map(|t| t.y)));
    let all = xs.flat_map(|x| ys.clone().map(move |y| Tile { x, y }));
    let mut found: Vec<Candidate> = all
        .map(Candidate::new)
        .filter(|c| c.reaches(min, max))
        .collect();
    if found.is_empty() {
        found.push(Candidate::new(at[0]));
    }
    found
}

#[derive(Clone, Copy)]
struct Corner {
    /// In the world.
    at: DVec3,
    vertex: Vertex,
}

/// Where a side crosses a border. The same from both ends and for both tiles, so that no crack opens.
fn crossing(a: &Corner, b: &Corner, off_a: f64, off_b: f64) -> Corner {
    let order = |c: &Corner| c.vertex.pos.map(f32::to_bits);
    let (a, b, off_a, off_b) = match order(a) <= order(b) {
        true => (a, b, off_a, off_b),
        false => (b, a, off_b, off_a),
    };
    let part = off_a / (off_a - off_b);
    let mix = |x: f32, y: f32| (f64::from(x) + (f64::from(y) - f64::from(x)) * part) as f32;
    let (n, m) = (
        unpack_normal(a.vertex.normal),
        unpack_normal(b.vertex.normal),
    );
    let normal = match a.vertex.normal == b.vertex.normal {
        true => a.vertex.normal,
        false => pack_normal(n.lerp(m, part as f32).normalize_or(n)),
    };
    Corner {
        at: a.at.lerp(b.at, part),
        vertex: Vertex {
            pos: std::array::from_fn(|i| mix(a.vertex.pos[i], b.vertex.pos[i])),
            normal,
            uv: std::array::from_fn(|i| mix(a.vertex.uv[i], b.vertex.uv[i])),
        },
    }
}

/// The part of a triangle that lies in a tile.
fn clip(t: &[Corner; 3], tile: &Candidate, out: &mut Vec<[Corner; 3]>) {
    let mut left = t.to_vec();
    for side in 0..4 {
        let off: Vec<f64> = left
            .iter()
            .map(|c| tile.inside(c.at.truncate())[side])
            .collect();
        if off.iter().all(|d| *d <= 0.0) {
            return;
        }
        let mut next = Vec::with_capacity(left.len() + 1);
        for i in 0..left.len() {
            let j = (i + 1) % left.len();
            if off[i] >= 0.0 {
                next.push(left[i]);
            }
            if off[i] * off[j] < 0.0 {
                next.push(crossing(&left[i], &left[j], off[i], off[j]));
            }
        }
        left = next;
    }
    for i in 1..left.len().saturating_sub(1) {
        let piece = [left[0], left[i], left[i + 1]];
        let area = (piece[1].at - piece[0].at)
            .cross(piece[2].at - piece[0].at)
            .length();
        if area > 1e-6 {
            out.push(piece);
        }
    }
}

/// As `Object::transform`, without losing the last digits.
fn transform(o: &Object) -> DAffine3 {
    let r = o.rot.unwrap_or([1., 0., 0., 0., 1., 0., 0., 0., 1.]);
    let s = o.scale.unwrap_or([1.0; 3]);
    let axis = |i: usize| DVec3::new(r[3 * i], r[3 * i + 1], r[3 * i + 2]) * s[i];
    DAffine3::from_mat3_translation(DMat3::from_cols(axis(0), axis(1), axis(2)), o.pos.into())
}

fn is_plain(o: &Object) -> bool {
    let r = o.rot.unwrap_or([1., 0., 0., 0., 1., 0., 0., 0., 1.]);
    let s = o.scale.unwrap_or([1.0; 3]);
    r == [1., 0., 0., 0., 1., 0., 0., 0., 1.] && s == [1.0; 3]
}

/// Bounds of a model in the world, from its eight corners.
fn box_of(s: &Shape, xf: &DAffine3) -> (DVec3, DVec3) {
    let (a, b) = (s.min.as_dvec3(), s.max.as_dvec3());
    let corner = |i: u8| DVec3::select(glam::BVec3::new(i & 1 == 0, i & 2 == 0, i & 4 == 0), a, b);
    let corners = (0..8).map(|i| xf.transform_point3(corner(i)));
    corners.fold((DVec3::MAX, DVec3::MIN), |(a, b), p| (a.min(p), b.max(p)))
}

/// The triangles of a model per tile.
fn sort_out(
    s: &Shape,
    xf: &DAffine3,
    tiles: &[Candidate],
    buildings: &Buildings,
) -> BTreeMap<Tile, Mesh> {
    let mut meshes: BTreeMap<Tile, Mesh> = BTreeMap::new();
    let (vertices, indices) = (s.vertices(), s.indices());
    let mut pieces = vec![];
    for p in &s.parts {
        let mut lists: BTreeMap<Tile, Vec<Triangle>> = BTreeMap::new();
        for t in 0..p.index_count as usize / 3 {
            let at = p.first_index as usize + t * 3;
            let corners: [Corner; 3] = std::array::from_fn(|k| {
                let vertex = vertices[(p.first_vertex + indices[at + k]) as usize];
                let local = Vec3::from(vertex.pos).as_dvec3();
                Corner {
                    at: xf.transform_point3(local),
                    vertex,
                }
            });
            let whole = corners.map(|c| c.vertex);
            let flat = corners.map(|c| c.at.truncate());
            let middle = (flat[0] + flat[1] + flat[2]) / 3.0;
            let house = buildings.at(middle);
            if let Some(b) = house.filter(|b| flat.iter().all(|p| b.distance(*p) < NEAR)) {
                lists.entry(b.tile).or_default().push(whole);
                continue;
            }
            let off = |c: &Candidate| flat.map(|p| c.inside(p));
            let holds = |c: &&Candidate| off(c).iter().flatten().all(|d| *d >= 0.0);
            let mut around = tiles.iter().filter(holds);
            match (around.next(), around.next()) {
                (Some(one), None) => {
                    lists.entry(one.tile).or_default().push(whole);
                    continue;
                }
                // It lies in the border itself.
                (Some(_), Some(_)) => {
                    lists
                        .entry(Tile::at(middle.into()))
                        .or_default()
                        .push(whole);
                    continue;
                }
                (None, _) => {}
            }
            for c in tiles {
                pieces.clear();
                clip(&corners, c, &mut pieces);
                if !pieces.is_empty() {
                    let done = pieces.iter().map(|t| t.map(|c| c.vertex));
                    lists.entry(c.tile).or_default().extend(done);
                }
            }
        }
        for (tile, list) in lists {
            let of = meshes
                .entry(tile)
                .or_default()
                .triangles
                .entry((p.detail, p.material.clone()));
            of.or_default().extend(list);
        }
    }
    let finest = s.finest();
    for mesh in meshes.values_mut() {
        if finest != COLLISION_DETAIL && !mesh.triangles.keys().any(|k| k.0 == finest) {
            // Scraps of the versions for far away, of something that stands in the next tile.
            mesh.triangles.retain(|k, _| k.0 == COLLISION_DETAIL);
        }
    }
    meshes.retain(|_, m| !m.triangles.is_empty());
    meshes
}

/// Points of a model that stands in one place are counted from the corner of its tile, on a grid.
pub(crate) fn settle(mesh: &mut Mesh, xf: &DAffine3, origin: DVec3) {
    for v in mesh.triangles.values_mut().flatten().flatten() {
        let world = xf.transform_point3(Vec3::from(v.pos).as_dvec3());
        v.pos = (((world - origin) * POINTS).round() / POINTS)
            .as_vec3()
            .into();
        v.uv = v.uv.map(|u| (u * PICTURE).round() / PICTURE);
    }
    for list in mesh.triangles.values_mut() {
        list.retain(|t| t[0].pos != t[1].pos && t[1].pos != t[2].pos && t[2].pos != t[0].pos);
    }
    mesh.triangles.retain(|_, l| !l.is_empty());
}

fn mesh_of(s: &Shape) -> Mesh {
    let mut mesh = Mesh::default();
    let (v, i) = (s.vertices(), s.indices());
    for p in &s.parts {
        let list = mesh
            .triangles
            .entry((p.detail, p.material.clone()))
            .or_default();
        list.extend((0..p.index_count as usize / 3).map(|t| {
            let at = p.first_index as usize + t * 3;
            [0, 1, 2].map(|k| v[(p.first_vertex + i[at + k]) as usize])
        }));
    }
    mesh
}

/// `a/b.dae` -> `a/b.16984-10641.dae`
fn name_in(tile: Tile, name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, end)) if !end.contains('/') => format!("{stem}.{tile}.{end}"),
        _ => format!("{name}.{tile}"),
    }
}

/// Fields that a second piece of an object must not share with the first.
fn without_identity(extra: &str) -> String {
    let mut fields: serde_json::Map<String, Value> =
        serde_json::from_str(extra).unwrap_or_default();
    fields.remove("persistentId");
    Value::Object(fields).to_string()
}

/// What becomes of one object.
struct Pieces {
    id: u64,
    list: Vec<(Object, Option<Shape>)>,
}

fn divide_model(o: &Object, s: &Shape, buildings: &Buildings) -> Vec<(Object, Option<Shape>)> {
    let (min, max) = box_of(s, &transform(o));
    if (max - min).truncate().max_element() > WIDEST {
        return vec![(
            Object {
                tile: Some(Place::Base),
                ..o.clone()
            },
            None,
        )];
    }
    cut_model(o, s, buildings)
}

/// The pieces of a model, each with its tile. One that needs no other points comes without a shape.
pub(crate) fn cut_model(o: &Object, s: &Shape, buildings: &Buildings) -> Vec<(Object, Option<Shape>)> {
    let xf = transform(o);
    let (min, max) = box_of(s, &xf);
    let (low, high) = (min.truncate(), max.truncate());
    let tiles = candidates(low, high);
    // Points in coordinates of the world lose digits far from the middle of the map.
    let far = (((min + max) / 2.0).truncate() - DVec2::new(o.pos[0], o.pos[1])).length() > 100.0;
    let rebase = is_plain(o) && far;
    let whole = tiles.len() == 1 && !buildings.any_in(low, high);
    if whole && !rebase {
        return vec![(
            Object {
                tile: Some(Place::At(tiles[0].tile)),
                ..o.clone()
            },
            None,
        )];
    }
    let mut meshes = match whole {
        true => BTreeMap::from([(tiles[0].tile, mesh_of(s))]),
        false => sort_out(s, &xf, &tiles, buildings),
    };
    if let (1, false, Some(tile)) = (meshes.len(), rebase, meshes.keys().next()) {
        return vec![(
            Object {
                tile: Some(Place::At(*tile)),
                ..o.clone()
            },
            None,
        )];
    }
    let several = meshes.len() > 1;
    let before = s.radius();
    let mut done: Vec<(Object, Option<Shape>)> = vec![];
    for (tile, mesh) in &mut meshes {
        let mut new = Object {
            tile: Some(Place::At(*tile)),
            ..o.clone()
        };
        if rebase {
            let origin = DVec3::from(tile.origin());
            settle(mesh, &xf, origin);
            new.pos = origin.into();
        }
        let mut name = o.shape.clone().unwrap_or_default();
        if several {
            let corners = mesh.triangles.values().flatten().flatten();
            let (a, b) = bounds(corners.map(|v| Vec3::from(v.pos)));
            resize_levels(mesh, (b - a).length() / 2.0, before);
            name = name_in(*tile, &name).into();
        }
        if mesh.triangles.is_empty() {
            continue;
        }
        new.shape = Some(name.clone());
        let script = s.script.clone().filter(|_| !several && !rebase);
        let shape = std::mem::take(mesh).into_shape(name, s.billboard.clone(), script);
        done.push((new, Some(shape)));
    }
    // The largest piece goes on as the object it was.
    done.sort_by_key(|(_, s)| std::cmp::Reverse(s.as_ref().map_or(0, |s| s.indices().len())));
    for (o, _) in done.iter_mut().skip(1) {
        o.extra = without_identity(&o.extra);
    }
    done
}

/// A road is cut where it crosses a border; both ends get a node there.
fn divide_road(o: &Object) -> Vec<Object> {
    let flat = |n: &[f64; 4]| DVec2::new(n[0], n[1]);
    let points: Vec<DVec2> = o.nodes.iter().map(flat).collect();
    let (min, max) = around(&points);
    let tiles = candidates(min, max);
    let in_tile = |tile: Tile| Object {
        tile: Some(Place::At(tile)),
        ..o.clone()
    };
    if tiles.len() == 1 {
        return vec![in_tile(tiles[0].tile)];
    }
    let mut parts: Vec<(Tile, Vec<[f64; 4]>)> = vec![];
    for pair in o.nodes.windows(2) {
        let (a, b) = (flat(&pair[0]), flat(&pair[1]));
        let mut cuts = vec![0.0, 1.0];
        for c in &tiles {
            let (from, to) = (c.inside(a), c.inside(b));
            cuts.extend(
                (0..4)
                    .filter(|i| from[*i] * to[*i] < 0.0)
                    .map(|i| from[i] / (from[i] - to[i])),
            );
        }
        cuts.sort_by(f64::total_cmp);
        // The same border seen from both of its tiles.
        cuts.dedup_by(|x, y| (*x - *y).abs() * a.distance(b) < ON_LINE);
        let node = |part: f64| -> [f64; 4] {
            std::array::from_fn(|i| pair[0][i] + (pair[1][i] - pair[0][i]) * part)
        };
        for cut in cuts.windows(2) {
            let tile = Tile::at(a.lerp(b, (cut[0] + cut[1]) / 2.0).into());
            let (from, to) = (node(cut[0]), node(cut[1]));
            match parts.last_mut().filter(|p| p.0 == tile) {
                Some((_, nodes)) => nodes.push(to),
                None => parts.push((tile, vec![from, to])),
            }
        }
    }
    let length = |nodes: &[[f64; 4]]| -> f64 {
        nodes
            .windows(2)
            .map(|p| flat(&p[0]).distance(flat(&p[1])))
            .sum()
    };
    let longest =
        (0..parts.len()).max_by(|a, b| length(&parts[*a].1).total_cmp(&length(&parts[*b].1)));
    let mut done: Vec<Object> = vec![];
    for (i, (tile, nodes)) in parts.into_iter().enumerate() {
        let mut new = in_tile(tile);
        // A road stands where its first node is.
        if o.nodes.first().is_some_and(|n| n[..3] == o.pos) {
            new.pos = [nodes[0][0], nodes[0][1], nodes[0][2]];
        }
        new.nodes = nodes;
        if Some(i) == longest {
            done.insert(0, new);
            continue;
        }
        new.extra = without_identity(&o.extra);
        if !o.name.is_empty() {
            new.name = format!("{}_part{}", o.name, i + 1);
        }
        done.push(new);
    }
    done
}

/// A box of water that reaches far into other tiles becomes smaller boxes.
fn divide_water(o: &Object, out: &mut Vec<Object>) {
    let xf = transform(&Object {
        scale: None,
        ..o.clone()
    });
    let size = o.scale.unwrap_or([1.0; 3]);
    let corner =
        |x: f64, y: f64| xf.transform_point3(DVec3::new(x * size[0], y * size[1], 0.0) / 2.0);
    let corners = [
        corner(-1., -1.),
        corner(1., -1.),
        corner(1., 1.),
        corner(-1., 1.),
    ];
    let tile = Tile::at([o.pos[0], o.pos[1]]);
    let out_of_it = corners
        .iter()
        .map(|c| tile.outside([c.x, c.y]))
        .fold(f64::MIN, f64::max);
    if out_of_it < WATER {
        out.push(Object {
            tile: Some(Place::At(tile)),
            ..o.clone()
        });
        return;
    }
    let long = usize::from(size[1] > size[0]);
    for side in [-0.25, 0.25] {
        let mut half = o.clone();
        let mut moved = DVec3::ZERO;
        moved[long] = side * size[long];
        half.pos = xf.transform_point3(moved).into();
        let mut smaller = size;
        smaller[long] /= 2.0;
        half.scale = Some(smaller);
        divide_water(&half, out);
    }
}

fn divide_object(
    w: &World,
    o: &Object,
    once: bool,
    buildings: &Buildings,
) -> Vec<(Object, Option<Shape>)> {
    let plain = |list: Vec<Object>| list.into_iter().map(|o| (o, None)).collect();
    match (&*o.class, w.shape_of(o)) {
        ("TSStatic", Some(s)) if once => divide_model(o, s, buildings),
        ("TSStatic" | "SpotLight" | "PointLight", s) => {
            let pos = DVec2::new(o.pos[0], o.pos[1]);
            let middle = s.map(|s| {
                let (a, b) = box_of(s, &transform(o));
                ((a + b) / 2.0).truncate()
            });
            let at = middle.filter(|m| m.distance(pos) > 20.0).unwrap_or(pos);
            plain(vec![Object {
                tile: Some(Place::At(buildings.tile_of(at))),
                ..o.clone()
            }])
        }
        ("DecalRoad", _) if o.nodes.len() > 1 => plain(divide_road(o)),
        ("WaterBlock", _) => {
            let mut boxes = vec![];
            divide_water(o, &mut boxes);
            for (i, b) in boxes.iter_mut().enumerate().skip(1) {
                b.extra = without_identity(&o.extra);
                if !o.name.is_empty() {
                    b.name = format!("{}_part{}", o.name, i + 1);
                }
            }
            plain(boxes)
        }
        _ => plain(vec![Object {
            tile: Some(Place::Base),
            ..o.clone()
        }]),
    }
}

#[derive(Debug, Default)]
pub struct Divided {
    pub cut_models: usize,
    pub cut_roads: usize,
    pub cut_water: usize,
    pub objects: usize,
    pub unused_shapes: usize,
    pub unused_materials: usize,
}

/// The same map in which every object has its tile and nothing is wider than that. Leaves out models and materials that nothing on
/// the map uses. `dir` gets the new points for as long as the world lives.
pub fn divide(w: &World, dir: &Path, buildings: &Buildings) -> Result<(World, Divided)> {
    let mut uses: HashMap<&Arc<str>, usize> = HashMap::new();
    for name in w.objects.values().filter_map(|o| o.shape.as_ref()) {
        *uses.entry(name).or_default() += 1;
    }
    let scratch = Mutex::new((Scratch::create(dir)?, 0usize));
    // Automatic ground is of no tile: every program lays its own.
    let objects: Vec<&Arc<Object>> = w.objects.values().filter(|o| !crate::ground::is_automatic(o)).collect();
    // One after another in groups, so that only the points of one group are in memory.
    let mut done: Vec<Pieces> = vec![];
    let mut order: HashMap<Arc<str>, usize> = HashMap::new();
    for group in objects.chunks(512) {
        let pieces: Vec<Pieces> = group
            .par_iter()
            .map(|o| {
                let once = o.shape.as_ref().is_some_and(|s| uses[s] == 1);
                Pieces {
                    id: o.id,
                    list: divide_object(w, o, once, buildings),
                }
            })
            .collect();
        for mut p in pieces {
            let mut scratch = scratch.lock();
            for (o, shape) in &mut p.list {
                if let Some(s) = shape.take() {
                    order.insert(
                        o.shape.clone().context("a shape without a name")?,
                        scratch.1,
                    );
                    scratch.0.add(s)?;
                    scratch.1 += 1;
                }
            }
            done.push(p);
        }
    }
    let new: Vec<Arc<Shape>> = scratch
        .into_inner()
        .0
        .finish()?
        .into_iter()
        .map(Arc::new)
        .collect();
    let mut out = World {
        level: w.level.clone(),
        files: w.files.clone(),
        rev: 1,
        next_id: w.next_id,
        ..Default::default()
    };
    let mut report = Divided::default();
    for p in done {
        if p.list.len() > 1 {
            match &*p.list[0].0.class {
                "DecalRoad" => report.cut_roads += 1,
                "WaterBlock" => report.cut_water += 1,
                _ => report.cut_models += 1,
            }
        }
        for (i, (mut o, _)) in p.list.into_iter().enumerate() {
            o.id = if i == 0 { p.id } else { out.new_id() };
            o.rev = 1;
            if let Some(name) = &o.shape {
                let shape = match order.get(name) {
                    Some(n) => Some(new[*n].clone()),
                    None => w.shapes.get(name).cloned(),
                };
                if let Some(s) = shape {
                    out.shapes.insert(name.clone(), s);
                }
            }
            out.objects.insert(o.id, Arc::new(o));
        }
    }
    let used: BTreeSet<&str> = out.shapes.values().flat_map(|s| s.materials()).collect();
    let named = |m: &Material| {
        let quoted = format!("\"{}\"", m.name);
        out.objects
            .values()
            .any(|o| o.shape.is_none() && o.extra.contains(&quoted))
    };
    let kept = w
        .materials
        .iter()
        .filter(|(k, m)| used.contains(&***k) || named(m));
    let kept = kept.map(|(k, m)| (k.clone(), m.clone())).collect();
    out.materials = kept;
    report.objects = out.objects.len();
    report.unused_shapes = w.shapes.keys().filter(|k| !uses.contains_key(k)).count();
    report.unused_materials = w.materials.len() - out.materials.len();
    Ok((out, report))
}

/// Square metres of every material, over all placed models.
fn surface(w: &World) -> BTreeMap<String, f64> {
    let mut uses: HashMap<&Arc<str>, f64> = HashMap::new();
    for name in w.objects.values().filter_map(|o| o.shape.as_ref()) {
        *uses.entry(name).or_default() += 1.0;
    }
    let uses: Vec<_> = uses.into_iter().collect();
    let of = |(name, n): &(&Arc<str>, f64)| {
        let mut sum: BTreeMap<String, f64> = BTreeMap::new();
        for (s, p) in w
            .shapes
            .get(*name)
            .iter()
            .flat_map(|s| s.finest_parts().map(move |p| (s, p)))
        {
            let area = |t| {
                let [a, b, c] = s.triangle(p, t).map(|v| v.as_dvec3());
                (b - a).cross(c - a).length() / 2.0
            };
            let all: f64 = (0..p.index_count / 3).map(area).sum();
            *sum.entry(p.material.clone()).or_default() += all * n;
        }
        sum
    };
    let add = |mut a: BTreeMap<String, f64>, b: BTreeMap<String, f64>| {
        for (k, v) in b {
            *a.entry(k).or_default() += v;
        }
        a
    };
    uses.par_iter().map(of).reduce(BTreeMap::new, add)
}

/// A loose file, without the order of its lists of things: tiles are put together in another order.
fn unordered(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Array(list) => {
            let mut list: Vec<Value> = list.iter().map(unordered).collect();
            if list.iter().all(Value::is_object) {
                list.sort_by_cached_key(Value::to_string);
            }
            list.into()
        }
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), unordered(v))).collect(),
        other => other.clone(),
    }
}

/// The loose files (labels, signals, parking) and materials of a divided map that did not come back as they were.
pub fn lost(before: &World, after: &World) -> Result<Vec<String>> {
    let mut wrong = vec![];
    let names: BTreeSet<&Arc<str>> = before.files.keys().chain(after.files.keys()).collect();
    for name in names {
        let read = |w: &World| -> Result<_> {
            let bytes = w.files.get(name).map(|f| f.bytes()).transpose()?;
            let json = bytes.map(|b| serde_json::from_slice(&b)).transpose();
            Ok(json
                .with_context(|| name.to_string())?
                .map(|v| unordered(&v)))
        };
        if read(before)? != read(after)? {
            wrong.push(format!("the file {name} is not the same"));
        }
    }
    let differs = |(k, m): &(&Arc<str>, &Arc<Material>)| after.materials.get(*k) != Some(*m);
    let materials = before.materials.iter().filter(differs);
    wrong.extend(materials.map(|(k, _)| format!("the material {k} is not the same")));
    Ok(wrong)
}

/// What another version of the same map lacks or has too much, by material. Empty when no surface got lost.
pub fn differences(before: &World, after: &World) -> Vec<String> {
    let (a, b) = rayon::join(|| surface(before), || surface(after));
    let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let of = |all: &BTreeMap<String, f64>, k: &String| all.get(k).copied().unwrap_or(0.0);
    let differs = names.into_iter().map(|k| (k, of(&a, k), of(&b, k)));
    // Points move by up to a quarter of a millimetre, which counts for many thin triangles.
    let differs = differs.filter(|(_, a, b)| (a - b).abs() > 0.5 + a * 0.002);
    differs
        .map(|(k, a, b)| format!("{k}: {a:.1} m2 became {b:.1} m2"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn border() -> f64 {
        // East side of the middle tile, at y = 0.
        let [_, se, ne, _] = Tile { x: 16984, y: 10641 }.outline();
        se[0] + (ne[0] - se[0]) * (0.0 - se[1]) / (ne[1] - se[1])
    }

    fn square(x: f32, y: f32, half: f32, z: f32) -> Vec<Triangle> {
        let v = |dx: f32, dy: f32| Vertex {
            pos: [x + dx * half, y + dy * half, z],
            normal: pack_normal(Vec3::Z),
            uv: [dx, dy],
        };
        let c = [v(-1., -1.), v(1., -1.), v(1., 1.), v(-1., 1.)];
        vec![[c[0], c[1], c[2]], [c[0], c[2], c[3]]]
    }

    fn shape(name: &str, lists: Vec<(&str, Vec<Triangle>)>) -> Shape {
        let mut mesh = Mesh::default();
        for (m, l) in lists {
            mesh.triangles.insert((200, m.into()), l);
        }
        mesh.into_shape(name.into(), None, None)
    }

    fn object(class: &str, shape: Option<&str>) -> Object {
        Object {
            id: 0,
            class: class.into(),
            group: "g".into(),
            name: "thing".into(),
            pos: [0.0; 3],
            rot: None,
            scale: None,
            shape: shape.map(Into::into),
            nodes: vec![],
            extra: r#"{"persistentId":"a","keep":1}"#.into(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        }
    }

    fn world(objects: Vec<Object>, shapes: Vec<Shape>) -> World {
        let mut w = World::default();
        for mut o in objects {
            o.id = w.new_id();
            w.objects.insert(o.id, Arc::new(o));
        }
        w.shapes = shapes
            .into_iter()
            .map(|s| (s.name.clone(), Arc::new(s)))
            .collect();
        w
    }

    fn area(w: &World, material: &str, tile: Option<Tile>) -> f64 {
        let mut sum = 0.0;
        for o in w
            .objects
            .values()
            .filter(|o| tile.is_none_or(|t| o.tile == Some(Place::At(t))))
        {
            let Some(s) = w.shape_of(o) else { continue };
            for p in s.finest_parts().filter(|p| p.material == material) {
                for t in 0..p.index_count / 3 {
                    let [a, b, c] = s.triangle(p, t).map(|v| v.as_dvec3());
                    sum += (b - a).cross(c - a).length() / 2.0;
                }
            }
        }
        sum
    }

    fn run(w: &World, buildings: &Buildings, name: &str) -> (World, Divided) {
        let dir = std::env::temp_dir().join(format!("gme-divide-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let done = divide(w, &dir, buildings).unwrap();
        assert!(
            fs::read_dir(&dir).unwrap().next().is_none(),
            "nothing stays behind"
        );
        fs::remove_dir(dir).unwrap();
        done
    }

    const WEST: Tile = Tile { x: 16984, y: 10641 };
    const EAST: Tile = Tile { x: 16985, y: 10641 };

    #[test]
    fn ground_is_cut_on_the_border_and_none_gets_lost() {
        let x = border() as f32;
        let s = shape("g.dae", vec![("grass", square(x, 0.0, 100.0, 1.0))]);
        let (w, done) = run(
            &world(vec![object("TSStatic", Some("g.dae"))], vec![s]),
            &Buildings::default(),
            "ground",
        );
        assert_eq!(
            (done.cut_models, w.objects.len(), w.shapes.len()),
            (1, 2, 2)
        );
        assert!((area(&w, "grass", None) - 40_000.0).abs() < 1.0);
        for tile in [WEST, EAST] {
            assert!(
                (area(&w, "grass", Some(tile)) - 20_000.0).abs() < 200.0,
                "about half each"
            );
            let o = w
                .objects
                .values()
                .find(|o| o.tile == Some(Place::At(tile)))
                .unwrap();
            assert_eq!(o.pos, tile.origin());
            let s = w.shape_of(o).unwrap();
            for v in s.vertices() {
                let p = DVec3::from(o.pos) + Vec3::from(v.pos).as_dvec3();
                assert!(tile.outside([p.x, p.y]) < 0.002, "{p} sticks out of {tile}");
            }
        }
        let own = w
            .objects
            .values()
            .filter(|o| o.extra.contains("persistentId"))
            .count();
        assert_eq!(own, 1, "two objects never share an identity");
        assert!(w.objects.values().all(|o| o.extra.contains("keep")));
    }

    #[test]
    fn both_sides_of_a_cut_have_the_same_points() {
        let x = border() as f32;
        // Two triangles that share a sloping side across the border.
        let mut ground = square(x + 3.0, 5.0, 50.0, 1.0);
        for v in ground.iter_mut().flatten() {
            v.pos[2] = v.pos[0] * 0.01 + v.pos[1] * 0.013;
        }
        let s = shape("g.dae", vec![("grass", ground)]);
        let (w, _) = run(
            &world(vec![object("TSStatic", Some("g.dae"))], vec![s]),
            &Buildings::default(),
            "seam",
        );
        let on_border = |tile: Tile| -> BTreeSet<[i64; 3]> {
            let o = w
                .objects
                .values()
                .find(|o| o.tile == Some(Place::At(tile)))
                .unwrap();
            let points = w
                .shape_of(o)
                .unwrap()
                .vertices()
                .iter()
                .map(|v| DVec3::from(o.pos) + Vec3::from(v.pos).as_dvec3());
            let near = points.filter(|p| WEST.outside([p.x, p.y]).abs() < 0.01);
            near.map(|p| (p * POINTS).round().to_array().map(|v| v as i64))
                .collect()
        };
        let (a, b) = (on_border(WEST), on_border(EAST));
        assert_eq!(a.len(), 3);
        assert_eq!(a, b);
    }

    #[test]
    fn a_house_on_the_border_stays_whole_and_its_garden_is_cut() {
        let x = border();
        let outline = [[-2.0, -5.0], [6.0, -5.0], [6.0, 5.0], [-2.0, 5.0]];
        let mut buildings = Buildings::default();
        buildings.add(Building::new(outline.map(|p| DVec2::new(x + p[0], p[1])).to_vec()).unwrap());
        let roof = square(x as f32 + 2.0, 0.0, 4.2, 8.0);
        let s = shape(
            "m.dae",
            vec![("roof", roof), ("grass", square(x as f32, 0.0, 100.0, 1.0))],
        );
        // A window in the west wall, which is a model of its own placed twice.
        let window = shape("window.dae", vec![("glass", square(0.0, 0.0, 0.4, 0.0))]);
        let mut a = object("TSStatic", Some("window.dae"));
        a.pos = [x - 2.0, 1.0, 3.0];
        let b = Object {
            pos: [x - 40.0, 1.0, 3.0],
            ..a.clone()
        };
        let w = world(
            vec![object("TSStatic", Some("m.dae")), a, b],
            vec![s, window],
        );
        let (w, _) = run(&w, &buildings, "house");
        assert_eq!(area(&w, "roof", Some(WEST)), 0.0);
        assert!((area(&w, "roof", Some(EAST)) - 70.56).abs() < 0.1);
        assert!((area(&w, "grass", Some(WEST)) - 20_000.0).abs() < 300.0);
        assert!((area(&w, "grass", None) - 40_000.0).abs() < 1.0);
        let windows = w
            .objects
            .values()
            .filter(|o| o.shape.as_deref() == Some("window.dae"));
        let tiles: Vec<_> = windows.map(|o| o.tile).collect();
        assert_eq!(tiles, [Some(Place::At(EAST)), Some(Place::At(WEST))]);
    }

    #[test]
    fn a_wall_in_the_border_goes_to_one_tile() {
        let [_, se, ne, _] = WEST.outline();
        let v = |p: [f64; 2], z: f32| Vertex {
            pos: [p[0] as f32, p[1] as f32, z],
            ..Default::default()
        };
        let wall = vec![
            [v(se, 0.0), v(ne, 0.0), v(ne, 3.0)],
            [v(se, 0.0), v(ne, 3.0), v(se, 3.0)],
        ];
        let before: f64 = 732.16 * 3.0;
        let s = shape("wall.dae", vec![("brick", wall)]);
        let (w, _) = run(
            &world(vec![object("TSStatic", Some("wall.dae"))], vec![s]),
            &Buildings::default(),
            "wall",
        );
        assert!(
            (area(&w, "brick", None) - before).abs() < 2.0,
            "{}",
            area(&w, "brick", None)
        );
    }

    #[test]
    fn roads_and_water_are_divided_and_the_sky_belongs_to_all() {
        let x = border();
        let mut road = object("DecalRoad", None);
        road.nodes = vec![
            [x - 100.0, 0.0, 1.0, 6.0],
            [x + 60.0, 0.0, 2.6, 6.0],
            [x + 80.0, 0.0, 2.6, 4.0],
        ];
        let mut water = object("WaterBlock", None);
        (water.pos, water.scale) = ([x, 0.0, 0.5], Some([400.0, 30.0, 8.0]));
        let w = world(vec![road, water, object("ScatterSky", None)], vec![]);
        let (w, done) = run(&w, &Buildings::default(), "roads");
        assert_eq!((done.cut_roads, done.cut_water), (1, 1));
        let of = |class: &'static str| w.objects.values().filter(move |o| &*o.class == class);
        let roads: Vec<_> = of("DecalRoad").collect();
        assert_eq!(roads.len(), 2);
        let (west, east) = (&roads[0], &roads[1]);
        assert_eq!(
            (west.tile, east.tile),
            (Some(Place::At(WEST)), Some(Place::At(EAST)))
        );
        assert_eq!((west.nodes.len(), east.nodes.len()), (2, 3));
        assert_eq!(west.nodes[1], east.nodes[0], "they meet in one node");
        assert!((west.nodes[1][2] - 2.0).abs() < 0.01, "on the slope");
        assert_ne!(west.name, east.name);
        let covered: f64 = of("WaterBlock")
            .map(|o| o.scale.unwrap()[0] * o.scale.unwrap()[1])
            .sum();
        assert_eq!(covered, 12_000.0);
        for o in of("WaterBlock") {
            let Some(Place::At(t)) = o.tile else {
                panic!("water has a tile")
            };
            let half = o.scale.unwrap()[0] / 2.0;
            assert!(
                [-half, half]
                    .iter()
                    .all(|d| t.outside([o.pos[0] + d, 0.0]) < WATER)
            );
        }
        assert_eq!(of("ScatterSky").next().unwrap().tile, Some(Place::Base));
    }

    #[test]
    fn a_long_hall_is_cut_like_all_else() {
        let x = border();
        let hall = |long: f64| {
            Building::new(vec![
                DVec2::new(x - 1.2 * long, 0.0),
                DVec2::new(x + long, 0.0),
                DVec2::new(x + long, 20.0),
                DVec2::new(x - 1.2 * long, 20.0),
            ])
        };
        assert!(hall(30.0).is_some());
        assert!(hall(150.0).is_none());
    }
}
