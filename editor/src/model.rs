use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use bytemuck::{Pod, Zeroable};
use glam::{Affine3A, Mat3, Vec3};
use memmap2::Mmap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use shared::grid::Place;
use shared::tile::Plans;
pub use shared::tile::{COLLISION_DETAIL, Kind, Part};

use crate::claims::Lock;
use crate::files::{MapFile, MapFiles};
use crate::geom::Lookup;
use crate::near::Near;
use crate::signs::Signs;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    /// Octahedral, see [`pack_normal`].
    pub normal: [i16; 2],
    pub uv: [f32; 2],
}

pub fn pack_normal(n: Vec3) -> [i16; 2] {
    let n = n / (n.x.abs() + n.y.abs() + n.z.abs()).max(1e-20);
    let (x, y) = match n.z >= 0.0 {
        true => (n.x, n.y),
        false => (
            (1.0 - n.y.abs()) * 1f32.copysign(n.x),
            (1.0 - n.x.abs()) * 1f32.copysign(n.y),
        ),
    };
    [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
}

pub fn unpack_normal(p: [i16; 2]) -> Vec3 {
    let (x, y) = (p[0] as f32 / 32767.0, p[1] as f32 / 32767.0);
    let mut n = Vec3::new(x, y, 1.0 - x.abs() - y.abs());
    let t = (-n.z).max(0.0);
    n.x -= t.copysign(n.x);
    n.y -= t.copysign(n.y);
    n.normalize_or(Vec3::Z)
}

pub enum Geometry {
    Mapped {
        map: Arc<Mmap>,
        vertices: (u64, u32),
        indices: (u64, u32),
    },
    Owned {
        vertices: Vec<Vertex>,
        indices: Vec<u32>,
    },
}

impl Geometry {
    /// Another view of the same place in the pack; copies geometry that is only in memory.
    pub fn again(&self) -> Self {
        match self {
            Self::Mapped {
                map,
                vertices,
                indices,
            } => Self::Mapped {
                map: map.clone(),
                vertices: *vertices,
                indices: *indices,
            },
            Self::Owned { vertices, indices } => Self::Owned {
                vertices: vertices.clone(),
                indices: indices.clone(),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PackPos {
    pub vertices: (u64, u32),
    pub indices: (u64, u32),
}

/// A model that can be placed many times. Never changes: an edit makes a new one under the same name.
pub struct Shape {
    pub name: Arc<str>,
    pub parts: Vec<Part>,
    pub min: Vec3,
    pub max: Vec3,
    /// The Lua script that made it, when an agent wrote it.
    pub script: Option<String>,
    pub hash: u64,
    pub geometry: Geometry,
    /// Where the geometry was saved: (pack id, place in that pack).
    pub packed: Mutex<Option<(u64, PackPos)>>,
    pub lookup: Arc<Lookup>,
}

impl Shape {
    pub fn new(
        name: Arc<str>,
        parts: Vec<Part>,
        mut vertices: Vec<Vertex>,
        mut indices: Vec<u32>,
        script: Option<String>,
    ) -> Self {
        // Lists that grew have up to twice the room they need.
        vertices.shrink_to_fit();
        indices.shrink_to_fit();
        let hash = fingerprint(&vertices, &indices, &parts);
        let (min, max) = bounds(vertices.iter().map(|v| Vec3::from(v.pos)));
        Self {
            name,
            parts,
            min,
            max,
            script,
            hash,
            geometry: Geometry::Owned { vertices, indices },
            packed: Mutex::new(None),
            lookup: Default::default(),
        }
    }

    /// The same shape with its geometry elsewhere.
    pub fn moved(&self, geometry: Geometry) -> Self {
        Self {
            name: self.name.clone(),
            parts: self.parts.clone(),
            script: self.script.clone(),
            geometry,
            packed: Mutex::new(*self.packed.lock()),
            lookup: self.lookup.clone(),
            ..*self
        }
    }

    /// The same shape under another name, with some of its materials called otherwise.
    pub fn renamed(&self, name: Arc<str>, materials: &HashMap<String, String>) -> Self {
        let mut new = self.moved(self.geometry.again());
        new.name = name;
        let mut touched = false;
        for p in &mut new.parts {
            if let Some(m) = materials.get(&p.material) {
                p.material = m.clone();
                touched = true;
            }
        }
        if touched {
            new.hash = fingerprint(self.vertices(), self.indices(), &new.parts);
        }
        new
    }

    /// Whether both look and collide the same. Normals are rounded on the way through a build file, so they may differ a little.
    pub fn same_content(&self, other: &Self) -> bool {
        if self.hash == other.hash {
            return true;
        }
        let near = |a: &Vertex, b: &Vertex| {
            a.pos == b.pos
                && a.uv == b.uv
                && (a.normal == b.normal
                    || (unpack_normal(a.normal) - unpack_normal(b.normal)).length() < 5e-4)
        };
        let (a, b) = (self.vertices(), other.vertices());
        self.parts == other.parts
            && a.len() == b.len()
            && self.indices() == other.indices()
            && a.iter().zip(b).all(|(a, b)| near(a, b))
    }

    pub fn vertices(&self) -> &[Vertex] {
        match &self.geometry {
            Geometry::Mapped {
                map,
                vertices: (at, n),
                ..
            } => bytemuck::cast_slice(
                &map[*at as usize..*at as usize + *n as usize * size_of::<Vertex>()],
            ),
            Geometry::Owned { vertices, .. } => vertices,
        }
    }

    pub fn indices(&self) -> &[u32] {
        match &self.geometry {
            Geometry::Mapped {
                map,
                indices: (at, n),
                ..
            } => bytemuck::cast_slice(&map[*at as usize..*at as usize + *n as usize * 4]),
            Geometry::Owned { indices, .. } => indices,
        }
    }

    pub fn finest(&self) -> i32 {
        self.parts.iter().map(|p| p.detail).max().unwrap_or(0)
    }

    pub fn finest_parts(&self) -> impl Iterator<Item = &Part> {
        let finest = self.finest();
        self.parts.iter().filter(move |p| p.detail == finest)
    }

    pub fn triangle(&self, part: &Part, nth: u32) -> [Vec3; 3] {
        let at = (part.first_index + nth * 3) as usize;
        let i = &self.indices()[at..at + 3];
        let v = self.vertices();
        [0, 1, 2].map(|k| Vec3::from(v[(part.first_vertex + i[k]) as usize].pos))
    }

    pub fn triangles(&self) -> u32 {
        self.finest_parts().map(|p| p.index_count / 3).sum()
    }

    pub fn radius(&self) -> f32 {
        (self.max - self.min).length() / 2.0
    }

    pub fn center(&self) -> Vec3 {
        (self.min + self.max) / 2.0
    }

    /// Material names, each once.
    pub fn materials(&self) -> Vec<&str> {
        let mut m: Vec<&str> = self.parts.iter().map(|p| p.material.as_str()).collect();
        m.sort_unstable();
        m.dedup();
        m
    }
}

/// Tiles that are stored have been compared by it, so it must stay the same for the same model.
fn fingerprint(vertices: &[Vertex], indices: &[u32], parts: &[Part]) -> u64 {
    let mut hash = Fnv::default();
    hash.write(bytemuck::cast_slice(vertices));
    hash.write(bytemuck::cast_slice(indices));
    for p in parts {
        hash.write(p.node.as_bytes());
        hash.write(p.material.as_bytes());
        hash.write(&p.first_index.to_le_bytes());
    }
    let collides = parts.iter().any(|p| p.detail == COLLISION_DETAIL);
    hash.write(&[collides as u8]);
    hash.0
}

pub fn bounds(points: impl Iterator<Item = Vec3>) -> (Vec3, Vec3) {
    let (min, max) = points.fold((Vec3::MAX, Vec3::MIN), |(a, b), p| (a.min(p), b.max(p)));
    match min.x <= max.x {
        true => (min, max),
        false => (Vec3::ZERO, Vec3::ZERO),
    }
}

#[derive(Default)]
pub struct Fnv(pub u64);

impl Fnv {
    pub fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            self.mix(u64::from_le_bytes(c.try_into().unwrap()));
        }
        let mut last = [0u8; 8];
        last[..chunks.remainder().len()].copy_from_slice(chunks.remainder());
        self.mix(u64::from_le_bytes(last) ^ bytes.len() as u64);
    }

    fn mix(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// The same key for the same text, in the form of a UUID. What a build file made is found back by it.
pub fn key_of(text: &str) -> String {
    let (mut a, mut b) = (Fnv(1), Fnv(2));
    a.write(text.as_bytes());
    b.write(text.as_bytes());
    let h = format!("{:016x}{:016x}", a.0, b.0);
    format!("{}-{}-5{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..])
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Object {
    pub id: u64,
    pub kind: Kind,
    /// Folder of the scene tree, such as `streets/lamps`; empty at the top.
    pub group: Arc<str>,
    pub name: String,
    pub pos: [f64; 3],
    /// Local X, Y and Z axis as world vectors, one after another.
    pub rot: Option<[f64; 9]>,
    pub scale: Option<[f64; 3]>,
    pub shape: Option<Arc<str>>,
    /// Centre line of a road: x, y, z, width.
    pub nodes: Vec<[f64; 4]>,
    /// The fields of its kind, see [`Kind::fields`], as the text of a JSON object.
    pub extra: String,
    /// The tile it belongs to. A house stands in one tile as a whole, so this does not always follow from its place.
    pub tile: Option<Place>,
    pub rev: u64,
    pub by: Arc<str>,
    pub why: Arc<str>,
    pub at: u64,
}

impl Object {
    pub fn position(&self) -> Vec3 {
        Vec3::new(self.pos[0] as f32, self.pos[1] as f32, self.pos[2] as f32)
    }

    pub fn transform(&self) -> Affine3A {
        let r = self
            .rot
            .unwrap_or([1., 0., 0., 0., 1., 0., 0., 0., 1.])
            .map(|v| v as f32);
        let s = self.scale.unwrap_or([1.0; 3]).map(|v| v as f32);
        Affine3A::from_mat3_translation(
            Mat3::from_cols(
                Vec3::new(r[0], r[1], r[2]) * s[0],
                Vec3::new(r[3], r[4], r[5]) * s[1],
                Vec3::new(r[6], r[7], r[8]) * s[2],
            ),
            self.position(),
        )
    }

    /// Its own y axis: where a light shines, or who looks at it stands. Has length 1.
    pub fn facing(&self) -> Vec3 {
        let y = self.rot.map_or(Vec3::Y, |r| Vec3::new(r[3] as f32, r[4] as f32, r[5] as f32));
        y.try_normalize().unwrap_or(Vec3::Y)
    }

    /// Degrees, counter-clockwise from above.
    pub fn yaw(&self) -> f64 {
        self.rot.map_or(0.0, |r| r[1].atan2(r[0]).to_degrees())
    }

    pub fn set_yaw(&mut self, degrees: f64) {
        let (s, c) = degrees.to_radians().sin_cos();
        self.rot = (degrees != 0.0).then_some([c, s, 0., -s, c, 0., 0., 0., 1.]);
    }

    pub fn fields(&self) -> Map<String, Value> {
        serde_json::from_str(&self.extra).unwrap_or_default()
    }

    pub fn field(&self, key: &str) -> Option<Value> {
        self.fields().remove(key)
    }

    /// Looked at for every object of the map, so without reading the JSON.
    pub fn collides(&self) -> bool {
        self.kind == Kind::Sign || self.extra.contains("\"collision\"") && !self.extra.contains("\"collision\":\"none\"")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Material {
    pub name: String,
    /// The complete definition, a JSON object with fields of [`shared::tile::MATERIAL`]; everything below is read from it.
    pub json: String,
    pub base: Option<String>,
    pub normal: Option<String>,
    pub roughness_map: Option<String>,
    pub metallic_map: Option<String>,
    pub coat_map: Option<String>,
    /// Strength and roughness of the clear coat.
    pub coat: [f32; 2],
    pub mirrors_sky: bool,
    pub opacity: Option<String>,
    pub color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
    /// Below this opacity it is not drawn at all.
    pub cutoff: Option<f32>,
    pub two_sided: bool,
    pub translucent: bool,
    pub emissive: bool,
    pub surface: Option<String>,
    /// Colour, roughness and opacity variation laid over the maps at another scale.
    pub details: [Option<String>; 3],
    pub detail_strength: [f32; 3],
    pub detail_scale: [f32; 2],
}

impl Material {
    pub fn parse(name: &str, v: &Value) -> Result<Self> {
        let o = v.as_object().context("a material must be a JSON object")?;
        let text = |key: &str| o.get(key).and_then(Value::as_str).map(str::to_owned);
        let number = |key: &str, or: f32| o.get(key).and_then(Value::as_f64).map_or(or, |v| v as f32);
        let flag = |key: &str| o.get(key) == Some(&Value::Bool(true));
        let nth = |key: &str, i: usize| o.get(key)?.get(i)?.as_f64();
        let mut color = [0, 1, 2, 3].map(|i| nth("color", i).unwrap_or(1.0) as f32);
        color[3] *= number("opacity", 1.0);
        Ok(Self {
            name: name.to_owned(),
            json: serde_json::to_string(v)?,
            base: text("color_map"),
            normal: text("normal_map"),
            roughness_map: text("roughness_map"),
            metallic_map: text("metallic_map"),
            coat_map: text("coat_map"),
            coat: [number("coat", 0.0), number("coat_roughness", 0.0)],
            mirrors_sky: flag("mirrors_sky"),
            opacity: text("opacity_map"),
            color,
            roughness: number("roughness", 1.0),
            metallic: number("metallic", 0.0),
            cutoff: o.contains_key("cutoff").then(|| number("cutoff", 127.0) / 255.0),
            two_sided: flag("two_sided"),
            translucent: o.contains_key("blend"),
            emissive: flag("glow"),
            surface: text("surface"),
            details: ["detail_color_map", "detail_roughness_map", "detail_opacity_map"].map(text),
            detail_strength: ["detail_color_strength", "detail_roughness_strength", "detail_opacity_strength"].map(|k| number(k, 1.0)),
            detail_scale: [0, 1].map(|i| nth("detail_scale", i).unwrap_or(1.0) as f32),
        })
    }
}

type Edit<K, V> = (K, Option<Arc<V>>, Option<Arc<V>>);

#[derive(Clone)]
pub struct Change {
    pub rev: u64,
    pub at: u64,
    pub by: Arc<str>,
    pub why: Arc<str>,
    pub objects: Vec<Edit<u64, Object>>,
    pub shapes: Vec<Edit<Arc<str>, Shape>>,
    pub materials: Vec<Edit<Arc<str>, Material>>,
    pub files: Vec<Edit<Arc<str>, MapFile>>,
}

impl Change {
    pub fn summary(&self) -> String {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        fn word<T>(before: &Option<T>, after: &Option<T>) -> &'static str {
            match (before.is_some(), after.is_some()) {
                (false, _) => "added",
                (true, false) => "deleted",
                (true, true) => "changed",
            }
        }
        for (_, b, a) in &self.objects {
            *counts.entry(format!("objects {}", word(b, a))).or_default() += 1;
        }
        for (_, b, a) in &self.shapes {
            *counts.entry(format!("shapes {}", word(b, a))).or_default() += 1;
        }
        for (_, b, a) in &self.materials {
            *counts
                .entry(format!("materials {}", word(b, a)))
                .or_default() += 1;
        }
        for (_, b, a) in &self.files {
            *counts
                .entry(format!("files {}", word(b, a)))
                .or_default() += 1;
        }
        counts
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// An edit being prepared; nothing is visible to others until [`World::commit`].
#[derive(Default)]
pub struct Draft {
    pub objects: Vec<(u64, Option<Object>)>,
    pub shapes: Vec<(Arc<str>, Option<Shape>)>,
    pub materials: Vec<(Arc<str>, Option<Material>)>,
    pub files: Vec<(Arc<str>, Option<MapFile>)>,
}

#[derive(Default)]
pub struct World {
    pub objects: BTreeMap<u64, Arc<Object>>,
    pub shapes: HashMap<Arc<str>, Arc<Shape>>,
    pub materials: BTreeMap<Arc<str>, Arc<Material>>,
    pub files: MapFiles,
    pub history: Vec<Arc<Change>>,
    pub rev: u64,
    pub next_id: u64,
    /// Geometry that only undo still needs may take this many bytes; [`UNDO_GB`] when not set.
    pub undo_bytes: Option<u64>,
    /// The tiles in which people and agents may change something; None for a map that is not divided.
    pub open: Option<BTreeSet<Place>>,
    /// Those that they changed since the tile was fetched or published.
    pub touched: BTreeSet<Place>,
    /// Tiles in which nobody can work with this program, as far as the server was asked.
    pub locks: BTreeMap<Place, Lock>,
    /// What came with the tiles that this program keeps but does not read.
    pub plans: BTreeMap<Place, Plans>,
    /// How many times a save put shapes elsewhere, which is no change of the map.
    pub moves: u64,
    pub near: Near,
    /// The designs of signs, and the models that the program makes from them. They are no part of the map.
    pub signs: Signs,
}

/// How much old geometry a project keeps for undo, unless `undo_gb` in its project.json says otherwise.
pub const UNDO_GB: u32 = 4;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl World {
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// A copy of the lists without the history: work that takes long reads this, so that nobody waits for it.
    pub fn frozen(&self) -> Self {
        Self {
            objects: self.objects.clone(),
            shapes: self.shapes.clone(),
            materials: self.materials.clone(),
            files: self.files.clone(),
            history: vec![],
            rev: self.rev,
            next_id: self.next_id,
            undo_bytes: self.undo_bytes,
            open: self.open.clone(),
            touched: self.touched.clone(),
            locks: self.locks.clone(),
            plans: self.plans.clone(),
            moves: self.moves,
            near: Near::default(),
            signs: self.signs.clone(),
        }
    }

    /// The changes after `rev`; None when the history does not have all of them.
    pub fn since(&self, rev: u64) -> Option<&[Arc<Change>]> {
        let new = &self.history[self.history.partition_point(|c| c.rev <= rev)..];
        (Some(new.len() as u64) == self.rev.checked_sub(rev)).then_some(new)
    }

    /// What the program itself does. People and agents go through `change`, which looks whether they may.
    pub fn commit(&mut self, by: &str, why: &str, draft: Draft) -> Arc<Change> {
        self.rev += 1;
        let (rev, at) = (self.rev, now());
        let (by, why): (Arc<str>, Arc<str>) = (by.into(), why.into());
        let objects = draft.objects.into_iter().map(|(id, after)| {
            let after = after.map(|mut o| {
                (o.id, o.rev, o.at, o.by, o.why) = (id, rev, at, by.clone(), why.clone());
                Arc::new(o)
            });
            let before = match &after {
                Some(o) => self.objects.insert(id, o.clone()),
                None => self.objects.remove(&id),
            };
            (id, before, after)
        });
        let objects: Vec<Edit<u64, Object>> = objects.collect();
        self.follow_signs(objects.iter().map(|o| o.0));
        let shapes = draft.shapes.into_iter().map(|(key, after)| {
            let after = after.map(Arc::new);
            let before = match &after {
                Some(s) => self.shapes.insert(key.clone(), s.clone()),
                None => self.shapes.remove(&key),
            };
            (key, before, after)
        });
        let shapes = shapes.collect();
        let materials = draft.materials.into_iter().map(|(key, after)| {
            let after = after.map(Arc::new);
            let before = match &after {
                Some(m) => self.materials.insert(key.clone(), m.clone()),
                None => self.materials.remove(&key),
            };
            (key, before, after)
        });
        let materials = materials.collect();
        let files = draft.files.into_iter().map(|(key, after)| {
            let after = after.map(Arc::new);
            let before = match &after {
                Some(f) => self.files.insert(key.clone(), f.clone()),
                None => self.files.remove(&key),
            };
            (key, before, after)
        });
        let files = files.collect();
        let change = Arc::new(Change {
            rev,
            at,
            by,
            why,
            objects,
            shapes,
            materials,
            files,
        });
        self.history.push(change.clone());
        self.trim_history();
        change
    }

    /// Bytes of meshes that changes after `rev` keep in memory until a save puts them in the pack.
    pub fn only_in_memory(&self, rev: u64) -> usize {
        let new = self.history.iter().rev().take_while(|c| c.rev > rev);
        new.flat_map(|c| &c.shapes)
            .filter_map(|(_, _, after)| match &after.as_ref()?.geometry {
                Geometry::Owned { vertices, indices } => {
                    Some(size_of_val(&vertices[..]) + size_of_val(&indices[..]))
                }
                Geometry::Mapped { .. } => None,
            })
            .sum()
    }

    /// Forgets the oldest changes when the history lists too much, or holds too much geometry that is gone from the map.
    pub fn trim_history(&mut self) {
        const ITEMS: usize = 400_000;
        let most = self.undo_bytes.unwrap_or(u64::from(UNDO_GB) << 30);
        // Where the geometry is; several shapes may share it.
        let place = |s: &Shape| match *s.packed.lock() {
            Some((pack, at)) => (pack, at.vertices.0),
            None => (u64::MAX, s.vertices().as_ptr() as u64),
        };
        let mut seen: HashSet<(u64, u64)> = self.shapes.values().map(|s| place(s)).collect();
        let (mut kept, mut old) = (0, 0);
        let from = self.history.iter().rposition(|c| {
            kept += c.objects.len() + c.shapes.len() + 1;
            for (_, before, after) in &c.shapes {
                for s in before.iter().chain(after) {
                    if seen.insert(place(s)) {
                        old += (size_of_val(s.vertices()) + size_of_val(s.indices())) as u64;
                    }
                }
            }
            kept > ITEMS || old > most
        });
        if let Some(from) = from.filter(|from| from + 1 < self.history.len()) {
            self.history.drain(..=from);
        }
    }

    /// Swaps shapes for their saved versions, after a save. The history keeps every version for undo; in memory that was several
    /// GB per hour of work.
    pub fn read_from_pack(&mut self, saved: &[(Arc<Shape>, Shape)]) {
        let mut new: HashMap<*const Shape, Arc<Shape>> = HashMap::new();
        self.moves += u64::from(!saved.is_empty());
        for (old, shape) in saved {
            new.insert(
                Arc::as_ptr(old),
                Arc::new(shape.moved(shape.geometry.again())),
            );
        }
        for s in self.shapes.values_mut() {
            if let Some(n) = new.get(&Arc::as_ptr(s)) {
                *s = n.clone();
            }
        }
        // Keeps the old ones alive until the end, so that no new shape gets the address of one.
        let mut old: Vec<Arc<Shape>> = vec![];
        for c in &mut self.history {
            let stale = |s: &Arc<Shape>| new.contains_key(&Arc::as_ptr(s));
            if !c
                .shapes
                .iter()
                .any(|(_, b, a)| b.iter().chain(a).any(stale))
            {
                continue;
            }
            for (_, b, a) in &mut Arc::make_mut(c).shapes {
                for s in b.iter_mut().chain(a) {
                    if let Some(n) = new.get(&Arc::as_ptr(s)) {
                        old.push(std::mem::replace(s, n.clone()));
                    }
                }
            }
        }
    }

    /// Takes one change back. Fails, changing nothing, when someone edited the same things afterwards.
    pub fn undo(&mut self, rev: u64, by: &str) -> Result<Arc<Change>> {
        let change = self
            .history
            .iter()
            .find(|c| c.rev == rev)
            .with_context(|| format!("change {rev} is not in the history"))?
            .clone();
        fn same<T>(a: Option<&Arc<T>>, b: Option<&Arc<T>>, equal: impl Fn(&T, &T) -> bool) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || equal(a, b),
                _ => false,
            }
        }
        let newer = |id: &u64| {
            self.objects
                .get(id)
                .map_or("deleted since".to_owned(), |o| {
                    format!("changed by {} in change {}", o.by, o.rev)
                })
        };
        if let Some((id, ..)) = change
            .objects
            .iter()
            .find(|(id, _, a)| !same(self.objects.get(id), a.as_ref(), Object::eq))
        {
            bail!("object {id} was {}; undo that first", newer(id));
        }
        if let Some((k, ..)) = change
            .shapes
            .iter()
            .find(|(k, _, a)| !same(self.shapes.get(k), a.as_ref(), |a, b| a.hash == b.hash))
        {
            bail!("shape {k} was changed again afterwards; undo that first");
        }
        if let Some((k, ..)) = change
            .materials
            .iter()
            .find(|(k, _, a)| !same(self.materials.get(k), a.as_ref(), Material::eq))
        {
            bail!("material {k} was changed again afterwards; undo that first");
        }
        if let Some((k, ..)) = change
            .files
            .iter()
            .find(|(k, _, a)| !same(self.files.get(k), a.as_ref(), MapFile::eq))
        {
            let touches = |c: &&Arc<Change>| c.files.iter().any(|(name, ..)| name == k);
            let last = self.history.iter().rfind(touches).unwrap_or(&change);
            bail!(
                "{k} was changed again by {} in change {}; undo that first",
                last.by,
                last.rev
            );
        }
        self.may_undo(&change)?;
        self.rev += 1;
        for (id, before, _) in &change.objects {
            match before {
                Some(o) => self.objects.insert(*id, o.clone()),
                None => self.objects.remove(id),
            };
        }
        self.follow_signs(change.objects.iter().map(|o| o.0));
        for (k, before, _) in &change.shapes {
            match before {
                Some(s) => self.shapes.insert(k.clone(), s.clone()),
                None => self.shapes.remove(k),
            };
        }
        for (k, before, _) in &change.materials {
            match before {
                Some(m) => self.materials.insert(k.clone(), m.clone()),
                None => self.materials.remove(k),
            };
        }
        for (k, before, _) in &change.files {
            match before {
                Some(f) => self.files.insert(k.clone(), f.clone()),
                None => self.files.remove(k),
            };
        }
        let swap = Change {
            rev: self.rev,
            at: now(),
            by: by.into(),
            why: format!("undo of change {rev} ({})", change.why).into(),
            objects: change
                .objects
                .iter()
                .map(|(k, b, a)| (*k, a.clone(), b.clone()))
                .collect(),
            shapes: change
                .shapes
                .iter()
                .map(|(k, b, a)| (k.clone(), a.clone(), b.clone()))
                .collect(),
            materials: change
                .materials
                .iter()
                .map(|(k, b, a)| (k.clone(), a.clone(), b.clone()))
                .collect(),
            files: change
                .files
                .iter()
                .map(|(k, b, a)| (k.clone(), a.clone(), b.clone()))
                .collect(),
        };
        let swap = Arc::new(swap);
        self.history.push(swap.clone());
        Ok(swap)
    }

    /// The model of the map that it has. See also `model_of`.
    pub fn shape_of(&self, o: &Object) -> Option<&Arc<Shape>> {
        o.shape.as_ref().and_then(|s| self.shapes.get(s))
    }

    /// Centre and radius in the world.
    pub fn sphere(&self, o: &Object) -> (Vec3, f32) {
        if let Some(s) = self.model_of(o) {
            let xf = o.transform();
            let scale = xf
                .matrix3
                .x_axis
                .length()
                .max(xf.matrix3.y_axis.length())
                .max(xf.matrix3.z_axis.length());
            return (xf.transform_point3(s.center()), s.radius() * scale);
        }
        if !o.nodes.is_empty() {
            let (a, b) = bounds(
                o.nodes
                    .iter()
                    .map(|n| Vec3::new(n[0] as f32, n[1] as f32, n[2] as f32)),
            );
            return ((a + b) / 2.0, (b - a).length() / 2.0);
        }
        let extent = match o.kind {
            Kind::Water => o.scale.map_or(0.0, |s| (s[0].hypot(s[1]) / 2.0) as f32),
            _ => 0.5,
        };
        (o.position(), extent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_keeps_no_more_old_geometry_than_allowed() {
        let shape = |x: f32| {
            let v = vec![
                Vertex {
                    pos: [x, 0., 0.],
                    ..Default::default()
                };
                3
            ];
            Shape::new("s".into(), vec![], v, vec![0, 1, 2], None)
        };
        // Each version is 84 bytes: the one in the map is free, two old ones fit.
        let mut w = World {
            undo_bytes: Some(200),
            ..Default::default()
        };
        for x in 0..6 {
            let d = Draft {
                shapes: vec![("s".into(), Some(shape(x as f32)))],
                ..Default::default()
            };
            w.commit("me", "try", d);
        }
        assert_eq!(w.history.iter().map(|c| c.rev).collect::<Vec<_>>(), [5, 6]);
        w.undo(6, "me").unwrap();
        assert_eq!(w.shapes["s"].vertices()[0].pos[0], 4.);
    }

    #[test]
    fn normals_survive_packing() {
        for n in [
            Vec3::X,
            -Vec3::Y,
            Vec3::Z,
            -Vec3::Z,
            Vec3::new(0.3, -0.5, -0.8).normalize(),
        ] {
            assert!((unpack_normal(pack_normal(n)) - n).length() < 1e-4, "{n}");
        }
    }

    fn lamp(x: f64) -> Object {
        Object {
            id: 0,
            kind: Kind::Model,
            group: "g".into(),
            name: String::new(),
            pos: [x, 0., 0.],
            rot: None,
            scale: None,
            shape: None,
            nodes: vec![],
            extra: "{}".into(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        }
    }

    #[test]
    fn undo_restores_and_refuses_when_someone_built_on_it() {
        let mut w = World::default();
        let id = w.new_id();
        let one = w.commit(
            "a",
            "add",
            Draft {
                objects: vec![(id, Some(lamp(1.)))],
                ..Default::default()
            },
        );
        let two = w.commit(
            "b",
            "move",
            Draft {
                objects: vec![(id, Some(lamp(2.)))],
                ..Default::default()
            },
        );
        assert!(w.undo(one.rev, "a").is_err());
        w.undo(two.rev, "b").unwrap();
        assert_eq!(w.objects[&id].pos[0], 1.0);
        w.undo(one.rev, "a").unwrap();
        assert!(w.objects.is_empty());
    }
}
