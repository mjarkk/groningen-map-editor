//! The map as the editor stores it: a manifest per tile and the files that it names, see `docs/server.md` of
//! groningen-map-editor. Only read. Two tiles may give one name to different things, so everything gets a number of its own here.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail};
use bytemuck::{Pod, Zeroable};
use glam::{DAffine3, DMat3, DVec3, Vec3, Vec3A};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Map as Json, Value, json};

use crate::names::{self, Asks};
use crate::util::hash;

const FORMATS: [&str; 2] = ["groningen-tile-2", "groningen-tile-3"];
/// Of before, with the names of the game.
const OLD: &str = "groningen-tile-1";
/// Detail number of the parts that cars hit.
pub const COLLISION: i32 = -1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Packed {
    pub pos: [f32; 3],
    normal: [i16; 2],
    pub uv: [f32; 2],
}

impl Packed {
    pub fn normal(&self) -> Vec3 {
        let [x, y] = self.normal.map(|n| f32::from(n) / 32767.0);
        let mut n = Vec3::new(x, y, 1.0 - x.abs() - y.abs());
        let t = (-n.z).max(0.0);
        n.x -= t.copysign(n.x);
        n.y -= t.copysign(n.y);
        n.normalize_or(Vec3::Z)
    }
}

#[derive(Deserialize)]
struct Tiles {
    tiles: BTreeMap<String, Version>,
}

#[derive(Deserialize)]
struct Version {
    version: u32,
    /// None for a tile that somebody claimed and never published.
    manifest: Option<String>,
}

#[derive(Deserialize)]
struct Head {
    format: String,
}

/// A tile as the map has it: [`names`] makes a [`Manifest`] of it.
#[derive(Deserialize)]
struct Tile {
    objects: Vec<Thing>,
    shapes: BTreeMap<String, Model>,
    materials: BTreeMap<String, Json<String, Value>>,
    files: BTreeMap<String, Stored>,
    loose: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Thing {
    kind: String,
    #[serde(default)]
    group: String,
    #[serde(default)]
    name: String,
    pos: [f64; 3],
    rot: Option<[f64; 9]>,
    scale: Option<[f64; 3]>,
    shape: Option<String>,
    #[serde(default)]
    nodes: Vec<[f64; 4]>,
    fields: Json<String, Value>,
}

/// The same with the names of the game.
#[derive(Deserialize)]
struct Manifest {
    objects: Vec<Item>,
    shapes: BTreeMap<String, Model>,
    materials: BTreeMap<String, Json<String, Value>>,
    files: BTreeMap<String, Stored>,
    loose: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Item {
    class: String,
    group: String,
    #[serde(default)]
    name: String,
    pos: [f64; 3],
    rot: Option<[f64; 9]>,
    scale: Option<[f64; 3]>,
    shape: Option<String>,
    #[serde(default)]
    nodes: Vec<[f64; 4]>,
    fields: Json<String, Value>,
}

#[derive(Deserialize)]
struct Model {
    blob: String,
    at: u64,
    vertices: u32,
    indices: u32,
    parts: Vec<RawPart>,
}

#[derive(Deserialize)]
struct RawPart {
    detail: i32,
    material: String,
    first_vertex: u32,
    vertex_count: u32,
    first_index: u32,
    index_count: u32,
}

#[derive(Clone, Deserialize)]
pub struct Stored {
    pub blob: String,
    #[serde(default)]
    pub zstd: bool,
}

/// The last of the materials.
pub const WATER: &str = "grn_far_water";

pub struct Object {
    pub class: String,
    pub group: String,
    pub name: String,
    pub pos: DVec3,
    pub rot: Option<[f64; 9]>,
    pub scale: Option<[f64; 3]>,
    pub shape: Option<usize>,
    pub nodes: Vec<[f64; 4]>,
    pub fields: Json<String, Value>,
}

impl Object {
    pub fn transform(&self) -> DAffine3 {
        let rot = self.rot.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        // Axis by axis: the first three numbers say where x goes.
        let m = DMat3::from_cols_array(&rot)
            * DMat3::from_diagonal(DVec3::from(self.scale.unwrap_or([1.0; 3])));
        DAffine3::from_mat3_translation(m, self.pos)
    }

    pub fn text(&self, field: &str) -> Option<&str> {
        self.fields.get(field).and_then(Value::as_str)
    }
}

#[derive(Clone, Debug)]
pub struct Part {
    pub detail: i32,
    /// In [`Map::materials`].
    pub material: usize,
    pub first_vertex: u32,
    pub vertex_count: u32,
    pub first_index: u32,
    pub index_count: u32,
}

/// Where a model lies, and what it is made of.
pub struct Shape {
    pub name: String,
    pub parts: Vec<Part>,
    /// Of its geometry and its materials, with their pictures.
    pub hash: u64,
    /// Gets a board for when it is far away, see [`is_tree`].
    pub plant: bool,
    /// Set when its hidden shape for cars sticks out of what is seen of it, see [`crate::solid::tight`].
    pub tight: OnceLock<Option<[Vec3A; 2]>>,
    blob: String,
    at: u64,
    vertices: u32,
    indices: u32,
}

impl Shape {
    /// Bytes of its geometry in memory.
    pub fn size(&self) -> usize {
        self.vertices as usize * size_of::<Packed>() + self.indices as usize * 4
    }

    pub fn finest(&self) -> impl Iterator<Item = &Part> {
        let best = self.parts.iter().map(|p| p.detail).max().unwrap_or(0);
        self.parts.iter().filter(move |p| p.detail == best && best != COLLISION)
    }
}

/// The points of a model, unpacked.
pub struct Mesh {
    pub vertices: Vec<Packed>,
    pub indices: Vec<u32>,
}

impl Mesh {
    /// Corners of the triangles of a part, as numbers of its vertices.
    pub fn triangles<'a>(&'a self, p: &Part) -> impl Iterator<Item = [usize; 3]> + 'a {
        let first = p.first_vertex as usize;
        let own = &self.indices[p.first_index as usize..(p.first_index + p.index_count) as usize];
        own.chunks_exact(3).map(move |t| [0, 1, 2].map(|i| first + t[i] as usize))
    }
}

pub struct Material {
    /// Names end in a hash of what the material is, so that a tile that changes one leaves the others as they are.
    pub name: String,
    /// The same for all that look the same, whatever kind of ground they are.
    pub shown: String,
    /// The first material that looks exactly the same: in [`Map::materials`].
    pub look: usize,
    pub ground: String,
    pub json: Json<String, Value>,
    pub hash: u64,
    /// Its name in the tile where it was first met.
    pub plain: String,
}

pub struct Map {
    root: PathBuf,
    pub objects: Vec<Object>,
    pub shapes: Vec<Shape>,
    pub materials: Vec<Material>,
    /// Path in the level -> picture.
    pub files: BTreeMap<String, Stored>,
    /// Name of a JSON file of the level -> its parts, one per tile.
    pub loose: BTreeMap<String, Vec<Value>>,
    pub tiles: usize,
}

fn blob(root: &Path, sha: &str) -> Result<Vec<u8>> {
    let path = root.join("blobs").join(sha.get(..2).unwrap_or("")).join(sha);
    fs::read(&path).with_context(|| format!("cannot read {}", path.display()))
}

/// A path without its last extension: a material may ask for a .png where there is a .dds.
pub fn stem(path: &str) -> &str {
    match path.rfind('.') {
        Some(dot) if !path[dot..].contains('/') => &path[..dot],
        _ => path,
    }
}

pub const LEVEL: &str = "/levels/groningen/";

/// The contents of the list of a tile.
fn list(root: &Path, tile: &str, of: &Version, sha: &str) -> Result<Vec<u8>> {
    if root.join("blobs").join(sha.get(..2).unwrap_or("")).join(sha).is_file() {
        return blob(root, sha);
    }
    // When the server only translated a tile, the editor takes over its new number without getting the list, since it says the same as
    // the one that is here. That one is named by what the editor kept of before. After two new formats it can be two versions back.
    let kept = fs::read_dir(root.join("map"))?.flatten().map(|f| f.path());
    for folder in kept.filter(|f| f.file_name().is_some_and(|n| n.to_string_lossy().starts_with("before-"))) {
        let Ok(bytes) = fs::read(folder.join("tiles.json")) else { continue };
        let before: Tiles = serde_json::from_slice(&bytes).with_context(|| folder.display().to_string())?;
        let same = before.tiles.get(tile).filter(|b| b.version + 1 == of.version);
        if let Some(bytes) = same.and_then(|b| list(root, tile, b, b.manifest.as_ref()?).ok()) {
            return Ok(bytes);
        }
    }
    bail!("the list of version {} of tile {tile} is not on this computer; Config -> Tiles -> Refresh all in the editor gets it", of.version)
}

fn read_tile(list: &[u8]) -> Result<Manifest> {
    let head: Head = serde_json::from_slice(list)?;
    match head.format.as_str() {
        f if FORMATS.contains(&f) => translate(serde_json::from_slice(list)?),
        OLD => {
            let mut m: Manifest = serde_json::from_slice(list)?;
            m.materials.values_mut().for_each(|json| *json = names::plain(std::mem::take(json)));
            Ok(m)
        }
        other => bail!("it has format {other}, this program knows {}", FORMATS.join(" and ")),
    }
}

fn translate(tile: Tile) -> Result<Manifest> {
    let asks: HashMap<&str, Asks> = tile.materials.iter().map(|(k, m)| (k.as_str(), names::asks(m))).collect();
    let most = |s: &Model| {
        let all = s.parts.iter().filter_map(|p| asks.get(p.material.as_str()).copied());
        all.fold(Asks::Nothing, |a, b| if b > a { b } else { a })
    };
    let most: HashMap<&str, Asks> = tile.shapes.iter().map(|(k, s)| (k.as_str(), most(s))).collect();
    let mut objects = Vec::with_capacity(tile.objects.len());
    // Of a signal the game takes where one stops from signals.json, and which roads lead there it finds out itself.
    for o in tile.objects.into_iter().filter(|o| o.kind != "signal") {
        let asks = o.shape.as_ref().and_then(|s| most.get(s.as_str())).copied().unwrap_or_default();
        let (class, fields) = names::object(&o.kind, o.fields, asks)?;
        let group = names::group(&o.kind, &o.group);
        objects.push(Item {
            class: class.into(),
            group,
            name: o.name,
            pos: o.pos,
            rot: o.rot,
            scale: o.scale,
            shape: o.shape,
            nodes: o.nodes,
            fields,
        });
    }
    let material = |(name, m): (String, Json<String, Value>)| {
        let new = names::material(&m).with_context(|| format!("material {name}"))?;
        Ok((name, new))
    };
    Ok(Manifest {
        objects,
        materials: tile.materials.into_iter().map(material).collect::<Result<_>>()?,
        shapes: tile.shapes,
        files: tile.files,
        loose: tile.loose.into_iter().map(|(name, v)| names::loose(&name, v)).collect::<Result<_>>()?,
    })
}

/// Trees are the only models with five levels of detail that all have leaves, around a hidden trunk for cars.
fn is_tree(parts: &[Part], materials: &[Material]) -> bool {
    const LEVELS: usize = 5;
    let mut leaves: BTreeMap<i32, bool> = BTreeMap::new();
    for p in parts {
        *leaves.entry(p.detail).or_default() |= materials[p.material].json.contains_key("alphaTest");
    }
    leaves.remove(&COLLISION).is_some() && leaves.len() >= LEVELS && leaves.values().all(|l| *l)
}

/// Gives every file of the level that a value names the name that it has here.
fn rename(v: &mut Value, names: &HashMap<String, String>) {
    match v {
        Value::String(s) => {
            if let Some(new) = s.strip_prefix(LEVEL).and_then(|p| names.get(stem(p))) {
                *s = format!("{LEVEL}{new}");
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|v| rename(v, names)),
        Value::Object(o) => o.values_mut().for_each(|v| rename(v, names)),
        _ => {}
    }
}

/// Takes out what does not change how a material looks, and returns its kind of ground.
fn look_only(json: &mut Json<String, Value>) -> String {
    for k in ["name", "mapTo", "persistentId", "groundDepth"] {
        json.remove(k);
    }
    json.remove("groundType").and_then(|g| g.as_str().map(str::to_owned)).unwrap_or_default()
}

/// What a material looks like, as a text to compare: with the contents of its pictures for their names.
fn look_print(mut json: Json<String, Value>, contents: &HashMap<String, String>) -> Result<(String, String)> {
    let ground = look_only(&mut json);
    let mut json = Value::Object(json);
    fn replace(v: &mut Value, contents: &HashMap<String, String>) {
        match v {
            Value::String(s) => {
                if let Some(blob) = s.strip_prefix(LEVEL).and_then(|p| contents.get(stem(p))) {
                    *s = blob.clone();
                }
            }
            Value::Array(list) => list.iter_mut().for_each(|v| replace(v, contents)),
            Value::Object(o) => o.values_mut().for_each(|v| replace(v, contents)),
            _ => {}
        }
    }
    replace(&mut json, contents);
    Ok((serde_json::to_string(&json)?, ground))
}

impl Map {
    pub fn read(root: &Path) -> Result<Self> {
        let list = root.join("map/tiles.json");
        let list: Tiles = serde_json::from_slice(
            &fs::read(&list).with_context(|| format!("cannot read {}", list.display()))?,
        )?;
        let manifests: Vec<(&String, Manifest)> = list
            .tiles
            .par_iter()
            .filter_map(|(name, v)| Some((name, v, v.manifest.as_ref()?)))
            .map(|(name, v, sha)| {
                let bytes = zstd::decode_all(&self::list(root, name, v, sha)?[..])?;
                Ok((name, read_tile(&bytes).with_context(|| format!("tile {name} cannot be read"))?))
            })
            .collect::<Result<_>>()?;

        let mut map = Self {
            root: root.to_owned(),
            objects: vec![],
            shapes: vec![],
            materials: vec![],
            files: BTreeMap::new(),
            loose: BTreeMap::new(),
            tiles: manifests.len(),
        };
        // The name of a look is the first in the alphabet of all that have it.
        type Prints = HashMap<String, (String, String)>;
        let prints: Vec<Prints> = manifests
            .par_iter()
            .map(|(_, m)| {
                let contents = m.files.iter().map(|(p, f)| (stem(p).to_owned(), f.blob.clone())).collect();
                let one = |(name, json): (&String, &Json<String, Value>)| Ok((name.clone(), look_print(json.clone(), &contents)?));
                m.materials.iter().map(one).collect()
            })
            .collect::<Result<_>>()?;
        let mut names: HashMap<&str, &str> = HashMap::new();
        for (name, (print, _)) in prints.iter().flatten() {
            names.entry(print).and_modify(|n| *n = (*n).min(name)).or_insert(name);
        }
        let mut looks: HashMap<&String, usize> = HashMap::new();
        let mut same_material: HashMap<(usize, String), usize> = HashMap::new();
        let mut same_shape: HashMap<u64, usize> = HashMap::new();
        for ((_, m), prints) in manifests.into_iter().zip(&prints) {
            let mut paths = HashMap::new();
            for (path, stored) in m.files {
                let mut own = path.clone();
                if map.files.get(&own).is_some_and(|f| f.blob != stored.blob) {
                    // The ending says what a picture holds: x.color.png
                    let (folder, file) = path.rsplit_once('/').unwrap_or(("", &path));
                    own = format!("{folder}/{}_{file}", &stored.blob[..8]);
                }
                let ending = &own[stem(&own).len()..];
                // The game finds the .dds for a .png, also when it is made here.
                let asked = if [".dds", ".jpg", ".jpeg"].contains(&ending) { ".png" } else { ending };
                paths.insert(stem(&path).to_owned(), format!("{}{asked}", stem(&own)));
                map.files.insert(own, stored);
            }
            let mut materials = HashMap::new();
            for (name, mut json) in m.materials {
                json.values_mut().for_each(|v| rename(v, &paths));
                look_only(&mut json);
                let (print, ground) = &prints[&name];
                let next = map.materials.len();
                let look = *looks.entry(print).or_insert(next);
                let number = *same_material.entry((look, ground.clone())).or_insert(next);
                if number == next {
                    let first = names[print.as_str()];
                    let hash = hash(format!("{first}\n{ground}\n{print}").as_bytes());
                    let shown = format!("{first}_{:08x}", self::hash(print.as_bytes()) as u32);
                    let own = format!("{first}_{:08x}", hash as u32);
                    let own = if ground.is_empty() { shown.clone() } else { own };
                    let ground = ground.clone();
                    map.materials.push(Material { name: own, shown, look, ground, json, hash, plain: name.clone() });
                }
                materials.insert(name, number);
            }
            let mut shapes = HashMap::new();
            for (name, s) in m.shapes {
                let mut parts = Vec::with_capacity(s.parts.len());
                let mut print = format!("{}@{}", s.blob, s.at);
                for p in s.parts {
                    let material = *materials
                        .get(&p.material)
                        .with_context(|| format!("{name} uses unknown material {}", p.material))?;
                    print += &format!("/{:x}", map.materials[material].hash);
                    parts.push(Part {
                        detail: p.detail,
                        material,
                        first_vertex: p.first_vertex,
                        vertex_count: p.vertex_count,
                        first_index: p.first_index,
                        index_count: p.index_count,
                    });
                }
                let hash = hash(print.as_bytes());
                let next = map.shapes.len();
                let number = *same_shape.entry(hash).or_insert(next);
                if number == next {
                    map.shapes.push(Shape {
                        name: name.clone(),
                        plant: is_tree(&parts, &map.materials),
                        parts,
                        hash,
                        tight: OnceLock::new(),
                        blob: s.blob,
                        at: s.at,
                        vertices: s.vertices,
                        indices: s.indices,
                    });
                }
                shapes.insert(name, number);
            }
            for o in m.objects {
                let shape = match &o.shape {
                    Some(s) => Some(
                        *shapes.get(s).with_context(|| format!("{s} is placed but not there"))?,
                    ),
                    None => None,
                };
                let mut fields = o.fields;
                fields.values_mut().for_each(|v| rename(v, &paths));
                map.objects.push(Object {
                    class: o.class,
                    group: o.group,
                    name: o.name,
                    pos: o.pos.into(),
                    rot: o.rot,
                    scale: o.scale,
                    shape,
                    nodes: o.nodes,
                    fields,
                });
            }
            for (name, v) in m.loose {
                map.loose.entry(name).or_default().push(v);
            }
        }
        if !map.objects.iter().any(|o| o.class == "SimGroup" && o.name == "MissionGroup") {
            map.objects.extend(names::folders());
        }
        let about = map.loose.remove("about.json").and_then(|mut parts| parts.pop());
        if !map.loose.contains_key("info.json") {
            let starts: Vec<&str> = map.objects.iter().filter(|o| o.class == names::START).map(|o| o.name.as_str()).collect();
            let info = names::info(&about.unwrap_or_default(), &starts, &|file| map.files.contains_key(file))?;
            map.loose.insert("info.json".into(), vec![info]);
        }
        // Water is no model in the map. From far away it is one.
        let json = json!({
            "class": "Material", "version": 1.5,
            "Stages": [{"baseColorFactor": [0.016, 0.03, 0.024, 1.0], "roughnessFactor": 0.12}],
        });
        let Value::Object(json) = json else { unreachable!() };
        let own = map.materials.len();
        map.materials.push(Material {
            name: WATER.into(),
            shown: WATER.into(),
            plain: WATER.into(),
            look: own,
            ground: String::new(),
            hash: hash(Value::Object(json.clone()).to_string().as_bytes()),
            json,
        });
        Ok(map)
    }

    pub fn file(&self, path: &str) -> Result<Vec<u8>> {
        let f = self.files.get(path).with_context(|| format!("{path} is not in the map"))?;
        let bytes = blob(&self.root, &f.blob)?;
        Ok(match f.zstd {
            true => zstd::decode_all(&bytes[..])?,
            false => bytes,
        })
    }

    /// The geometry of the models asked for.
    pub fn meshes(&self, wanted: &BTreeSet<usize>) -> Result<HashMap<usize, Arc<Mesh>>> {
        let mut packs: HashMap<&str, Vec<usize>> = HashMap::new();
        for &s in wanted {
            packs.entry(&self.shapes[s].blob).or_default().push(s);
        }
        let read = packs.into_par_iter().map(|(sha, list)| {
            let pack = zstd::decode_all(&blob(&self.root, sha)?[..])?;
            list.into_iter()
                .map(|i| {
                    let s = &self.shapes[i];
                    let mesh = decode(s, &pack);
                    Ok((i, Arc::new(mesh.with_context(|| format!("{} is damaged", s.name))?)))
                })
                .collect::<Result<Vec<_>>>()
        });
        Ok(read.collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
    }
}

/// Undoes what the editor does to pack tightly: every number less the one before it, first bytes of all, then second bytes...
fn columns<const N: usize>(bytes: &[u8], rows: usize) -> Vec<[u32; N]> {
    let mut last = [0u32; N];
    let row = |r: usize| {
        let step = |i: usize| u32::from_le_bytes(std::array::from_fn(|b| bytes[(4 * i + b) * rows + r]));
        last = std::array::from_fn(|i| last[i].wrapping_add(step(i)));
        last
    };
    (0..rows).map(row).collect()
}

fn decode(s: &Shape, pack: &[u8]) -> Option<Mesh> {
    let points = s.vertices as usize * size_of::<Packed>();
    let all = pack.get(usize::try_from(s.at).ok()?..)?.get(..points + s.indices as usize * 4)?;
    let vertices: Vec<Packed> =
        bytemuck::cast_vec(columns::<6>(&all[..points], s.vertices as usize));
    let indices: Vec<u32> = bytemuck::cast_vec(columns::<1>(&all[points..], s.indices as usize));
    let sound = s.parts.iter().all(|p| {
        let end = p.first_index as usize + p.index_count as usize;
        let own = indices.get(p.first_index as usize..end);
        p.index_count % 3 == 0
            && u64::from(p.first_vertex) + u64::from(p.vertex_count) <= u64::from(s.vertices)
            && own.is_some_and(|l| l.iter().all(|i| *i < p.vertex_count))
    });
    sound.then_some(Mesh { vertices, indices })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the editor stores, in a folder of its own.
    struct Store(PathBuf);

    impl Store {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("transformer_{name}_{}", std::process::id()));
            _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("map/before-1")).unwrap();
            Self(root)
        }

        fn put(&self, bytes: &[u8]) -> String {
            let name = format!("{:016x}", hash(bytes));
            let folder = self.0.join("blobs").join(&name[..2]);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(&name), bytes).unwrap();
            name
        }

        fn list(&self, list: &Value) -> String {
            self.put(&zstd::encode_all(list.to_string().as_bytes(), 1).unwrap())
        }

        fn tiles(&self, file: &str, version: u32, manifest: &str) {
            let tiles = json!({"tiles": {"base": {"version": version, "manifest": manifest}, "claimed": {"version": 0, "manifest": null}}});
            fs::write(self.0.join("map").join(file), tiles.to_string()).unwrap();
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    fn road(format: &str) -> Value {
        let mut list = json!({"format": format, "shapes": {}, "materials": {}, "files": {}, "loose": {}});
        list["objects"] = match format {
            "groningen-tile-3" => json!([
                {"id": 1, "kind": "road", "group": "ai", "pos": [0, 0, 0], "nodes": [[0, 0, 0, 3]], "fields": {"lanes_left": 1, "signals": ["a"]}},
                {"id": 2, "kind": "signal", "group": "ai", "pos": [0, 0, 5], "fields": {"signal": "a", "stop": [1, 2, 0], "road": "r"}}]),
            "groningen-tile-2" => json!([{"id": 1, "kind": "road", "group": "ai", "pos": [0, 0, 0], "nodes": [[0, 0, 0, 3]], "fields": {"lanes_left": 1}}]),
            _ => json!([{"id": 1, "class": "DecalRoad", "group": "main/MissionGroup/generated/ai", "pos": [0, 0, 0], "nodes": [[0, 0, 0, 3]],
                "fields": {"lanesLeft": 1}}]),
        };
        list
    }

    #[test]
    fn every_format_gives_the_same_road() {
        let store = Store::new("formats");
        for format in FORMATS.into_iter().chain([OLD]) {
            store.tiles("tiles.json", 5, &store.list(&road(format)));
            let map = Map::read(&store.0).unwrap();
            let own = map.objects.iter().find(|o| o.class == "DecalRoad").unwrap();
            assert_eq!((own.group.as_str(), &own.fields["lanesLeft"]), ("main/MissionGroup/generated/ai", &json!(1)));
            assert!(!own.fields.contains_key("signals") && map.objects.iter().all(|o| o.pos == DVec3::ZERO));
            assert!(map.objects.iter().any(|o| o.name == "PlayerDropPoints") && map.loose.contains_key("info.json"));
        }
        store.tiles("tiles.json", 5, &store.list(&road("groningen-tile-4")));
        assert!(format!("{:#}", Map::read(&store.0).err().unwrap()).contains("groningen-tile-4"));
    }

    #[test]
    fn a_list_that_was_only_translated_is_read_as_it_was_before() {
        let store = Store::new("before");
        store.tiles("before-1/tiles.json", 5, &store.list(&road(OLD)));
        store.tiles("tiles.json", 6, "ffff");
        assert!(Map::read(&store.0).unwrap().objects.iter().any(|o| o.class == "DecalRoad"));
        store.tiles("tiles.json", 7, "ffff");
        assert!(format!("{:#}", Map::read(&store.0).err().unwrap()).contains("Refresh all"));
        fs::create_dir(store.0.join("map/before-2")).unwrap();
        store.tiles("before-2/tiles.json", 6, "eeee");
        assert!(Map::read(&store.0).unwrap().objects.iter().any(|o| o.class == "DecalRoad"));
    }

    #[test]
    fn pictures_of_any_size_and_kind_fit_the_game() {
        let store = Store::new("pictures");
        let picture = |format| {
            let mut bytes = std::io::Cursor::new(vec![]);
            image::RgbImage::from_pixel(100, 7, image::Rgb([128, 90, 250])).write_to(&mut bytes, format).unwrap();
            json!({"blob": store.put(&bytes.into_inner()), "size": 1})
        };
        let list = json!({
            "format": FORMATS[0], "objects": [], "shapes": {}, "loose": {},
            "materials": {"m": {"color_map": "art/a.jpg", "normal_map": "art/n.normal.png"}},
            "files": {"art/a.jpg": picture(image::ImageFormat::Jpeg), "art/n.normal.png": picture(image::ImageFormat::Png)}
        });
        store.tiles("tiles.json", 1, &store.list(&list));
        let map = Map::read(&store.0).unwrap();
        let work = crate::build::Work { out: store.0.join("out"), state: store.0.join("state") };
        assert_eq!(crate::level::pictures(&map, &work).unwrap(), ["art/a.dds", "art/n.normal.dds"]);
        for (file, asked, format) in [("a", "baseColorMap", 99), ("n.normal", "normalMap", 83)] {
            let dds = fs::read(work.out.join(format!("art/{file}.dds"))).unwrap();
            let number = |at: usize| u32::from_le_bytes(dds[at..at + 4].try_into().unwrap());
            assert_eq!((number(16), number(12), number(128)), (128, 16, format));
            assert_eq!(map.materials[0].json["Stages"][0][asked], format!("{LEVEL}art/{file}.png"));
        }
    }

    /// In the map x of a model goes where the first three numbers say. The editor calls this 30 degrees to the left.
    #[test]
    fn a_turn_to_the_left_goes_to_the_left() {
        let (s, c) = 30f64.to_radians().sin_cos();
        let o = Object {
            class: "TSStatic".into(),
            group: String::new(),
            name: String::new(),
            pos: DVec3::new(10.0, 20.0, 1.0),
            rot: Some([c, s, 0.0, -s, c, 0.0, 0.0, 0.0, 1.0]),
            scale: Some([2.0, 1.0, 1.0]),
            shape: None,
            nodes: vec![],
            fields: Json::new(),
        };
        let off = |p: DVec3, to: DVec3| (o.transform().transform_point3(p) - to).length();
        assert!(off(DVec3::X, DVec3::new(10.0 + 2.0 * c, 20.0 + 2.0 * s, 1.0)) < 1e-9);
        assert!(off(DVec3::Y, DVec3::new(10.0 - s, 20.0 + c, 1.0)) < 1e-9);
    }
}
