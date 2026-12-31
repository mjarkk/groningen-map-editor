//! A version of a tile as it is stored: a manifest that lists everything in it, and the files that it names, see `docs/server.md`.
//!
//! [`write`] makes one from the open map, [`read`] checks one that came from elsewhere, [`Loading`] puts tiles in a map. Tiles come from
//! other people, so nothing in them is trusted before [`read`] and [`models`] have looked at it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use shared::api::{Blob, LARGEST_BLOB, Sha};
use shared::grid::{Place, Tile};

use crate::files::{LevelFile, LevelFiles};
use crate::ground;
use crate::labels::{self, Label};
use crate::level::{files_in, relative, stem};
use crate::model::{Draft, Material, Object, Part, Shape, Vertex, World};
use crate::parking::{FILE as PARKING, LIST as SPOTS};
use crate::store::Scratch;

const FORMAT: &str = "groningen-tile-1";
/// Unpacked size of a pack, unless one model alone is larger.
const PACK: usize = 32 << 20;
const LARGEST_PACK: u64 = 1 << 30;
const LARGEST_MANIFEST: u64 = 256 << 20;
const LARGEST_PICTURE: u64 = 128 << 20;
const LEVEL: i32 = 9;
/// What a tile may bring along.
const PICTURES: [&str; 4] = ["dds", "png", "jpg", "jpeg"];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    format: String,
    pub tile: Place,
    /// For other programs; this one computes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outline: Option<[[f64; 2]; 4]>,
    pub packs: BTreeMap<Sha, Pack>,
    pub objects: Vec<Item>,
    pub shapes: BTreeMap<Arc<str>, Model>,
    pub materials: BTreeMap<Arc<str>, Value>,
    /// Path in the level -> picture.
    pub files: BTreeMap<String, Stored>,
    /// Name of a JSON file of the level -> the part of it that lies here.
    pub loose: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pack {
    pub size: u64,
    /// Unpacked.
    pub raw: u64,
    /// Other tiles use it too, so it stays as it is when this one uses little of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: u64,
    pub class: Arc<str>,
    pub group: Arc<str>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub pos: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rot: Option<[f64; 9]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<Arc<str>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<[f64; 4]>,
    pub fields: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub blob: Sha,
    pub at: u64,
    pub vertices: u32,
    pub indices: u32,
    pub parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collision_node: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billboard: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stored {
    pub blob: Sha,
    pub size: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zstd: bool,
}

impl Model {
    fn raw(&self) -> u64 {
        u64::from(self.vertices) * size_of::<Vertex>() as u64 + u64::from(self.indices) * 4
    }
}

impl Manifest {
    /// All files it needs.
    pub fn blobs(&self) -> Vec<Blob> {
        let packs = self.packs.iter().map(|(s, p)| (s, p.size));
        let files = self.files.values().map(|f| (&f.blob, f.size));
        let all: BTreeMap<&Sha, u64> = packs.chain(files).collect();
        let blob = |(s, size): (&Sha, u64)| Blob {
            sha256: s.clone(),
            size,
        };
        all.into_iter().map(blob).collect()
    }

    pub fn store(&self, blobs: &Blobs) -> Result<Blob> {
        blobs.put(&zstd::encode_all(&serde_json::to_vec(self)?[..], LEVEL)?)
    }

    /// Adds objects with their models. The materials of those and their pictures come from another tile, which has them.
    pub fn add(&mut self, new: &[(Object, Arc<Shape>)], from: &Self, blobs: &Blobs) -> Result<()> {
        let shapes: Vec<&Arc<Shape>> = new.iter().map(|(_, s)| s).collect();
        let (packs, models) = pack(&shapes, false, blobs)?;
        self.packs.extend(packs);
        self.shapes.extend(shapes.iter().map(|s| s.name.clone()).zip(models));
        for (o, _) in new {
            self.objects.push(item(o)?);
        }
        self.add_materials(shapes.iter().flat_map(|s| s.materials()), from)
    }

    /// With their pictures.
    pub fn add_materials<'a>(&mut self, names: impl Iterator<Item = &'a str>, from: &Self) -> Result<()> {
        for name in names {
            let (name, material) = from.materials.get_key_value(name).with_context(|| format!("the material {name} is missing"))?;
            if self.materials.get(name).is_some_and(|m| m != material) {
                bail!("tile {} has another material with the name {name}", self.tile);
            }
            self.materials.insert(name.clone(), material.clone());
            let text = material.to_string();
            for (path, stored) in from.files.iter().filter(|(path, _)| text.contains(stem(path))) {
                if self.files.get(path).is_some_and(|f| f != stored) {
                    bail!("tile {} has another picture with the name {path}", self.tile);
                }
                self.files.insert(path.clone(), stored.clone());
            }
        }
        Ok(())
    }
}

/// Files named after their content, in a folder of this computer.
#[derive(Clone)]
pub struct Blobs {
    dir: PathBuf,
}

impl Blobs {
    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn path(&self, sha: &Sha) -> PathBuf {
        self.dir.join(&sha.as_str()[..2]).join(sha.as_str())
    }

    pub fn has(&self, blob: &Blob) -> bool {
        fs::metadata(self.path(&blob.sha256)).is_ok_and(|m| m.len() == blob.size)
    }

    pub fn put(&self, bytes: &[u8]) -> Result<Blob> {
        let sha256 = Sha::of_digest(&Sha256::digest(bytes).into());
        let blob = Blob {
            sha256,
            size: bytes.len() as u64,
        };
        if blob.size > LARGEST_BLOB {
            bail!(
                "a file of {} MB is larger than the storage takes",
                blob.size >> 20
            );
        }
        if !self.has(&blob) {
            self.keep(&blob, bytes)?;
        }
        Ok(blob)
    }

    /// Takes in what came from elsewhere, when it is what it should be.
    pub fn take(&self, blob: &Blob, bytes: &[u8]) -> Result<()> {
        let is = Sha::of_digest(&Sha256::digest(bytes).into());
        if is != blob.sha256 || bytes.len() as u64 != blob.size {
            bail!("the file {} arrived damaged", blob.sha256);
        }
        self.keep(blob, bytes)
    }

    /// The file has its name only once it is complete.
    fn keep(&self, blob: &Blob, bytes: &[u8]) -> Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let path = self.path(&blob.sha256);
        let folder = path.parent().context("a file without a folder")?;
        fs::create_dir_all(folder).with_context(|| format!("cannot make {}", folder.display()))?;
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let temp = folder.join(format!(".{}-{number}.tmp", std::process::id()));
        let written = fs::File::create(&temp).and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_data()
        });
        if let Err(e) = written.and_then(|()| fs::rename(&temp, &path)) {
            fs::remove_file(&temp).ok();
            return Err(e).with_context(|| format!("cannot write {}", path.display()));
        }
        Ok(())
    }

    /// Takes away the files that are not what their name says any more, so that they are fetched again. Gives how many.
    pub fn drop_damaged(&self) -> Result<usize> {
        let mut files = vec![];
        for folder in fs::read_dir(&self.dir).into_iter().flatten() {
            let folder = folder?.path();
            if folder.is_dir() {
                for file in fs::read_dir(folder)? {
                    files.push(file?.path());
                }
            }
        }
        // Others are on their way in, or are not of this program.
        files.retain(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| Sha::new(n).is_some()));
        let dropped = files.par_iter().map(|path| -> Result<usize> {
            let is = hash_of(path).with_context(|| format!("cannot read {}", path.display()))?;
            if path.file_name().is_some_and(|n| n == is.as_str()) {
                return Ok(0);
            }
            fs::remove_file(path).with_context(|| format!("cannot remove {}", path.display()))?;
            Ok(1)
        });
        dropped.try_reduce(|| 0, |a, b| Ok(a + b))
    }

    fn unpacked(&self, sha: &Sha, most: u64) -> Result<Vec<u8>> {
        let file = fs::File::open(self.path(sha))
            .with_context(|| format!("the file {sha} is not here"))?;
        unpack(file, most)
    }
}

/// A part at a time: many large files are looked at together.
fn hash_of(path: &Path) -> std::io::Result<Sha> {
    use std::io::Read;
    let (mut file, mut hash, mut part) = (fs::File::open(path)?, Sha256::new(), vec![0; 1 << 18]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(Sha::of_digest(&hash.finalize().into())),
            n => hash.update(&part[..n]),
        }
    }
}

fn unpack(from: impl std::io::Read, most: u64) -> Result<Vec<u8>> {
    let mut out = vec![];
    zstd::stream::read::Decoder::new(from)?
        .take(most + 1)
        .read_to_end(&mut out)?;
    if out.len() as u64 > most {
        bail!("a file is larger than allowed when unpacked");
    }
    Ok(out)
}

/// Every number minus the one before, and then the first byte of all, the second byte of all...: neighbours differ little, so most
/// of these are zero.
fn into_columns<const N: usize>(rows: &[[u32; N]], out: &mut Vec<u8>) {
    let mut last = [0u32; N];
    let steps: Vec<[u32; N]> = rows
        .iter()
        .map(|r| {
            let step = std::array::from_fn(|i| r[i].wrapping_sub(last[i]));
            last = *r;
            step
        })
        .collect();
    for i in 0..N {
        for byte in 0..4 {
            out.extend(steps.iter().map(|s| s[i].to_le_bytes()[byte]));
        }
    }
}

fn from_columns<const N: usize>(bytes: &[u8], rows: usize) -> Vec<[u32; N]> {
    let mut last = [0u32; N];
    let row = |r: usize| {
        let step =
            |i: usize| u32::from_le_bytes(std::array::from_fn(|b| bytes[(4 * i + b) * rows + r]));
        last = std::array::from_fn(|i| last[i].wrapping_add(step(i)));
        last
    };
    (0..rows).map(row).collect()
}

fn encode(s: &Shape, out: &mut Vec<u8>) {
    into_columns::<6>(bytemuck::cast_slice(s.vertices()), out);
    into_columns::<1>(bytemuck::cast_slice(s.indices()), out);
}

fn decode(name: &Arc<str>, m: &Model, pack: &[u8]) -> Result<Shape> {
    let wrong = || format!("the model {name} is damaged");
    let from = usize::try_from(m.at)?;
    let points = m.vertices as usize * size_of::<Vertex>();
    let all = pack
        .get(from..)
        .and_then(|b| b.get(..m.raw() as usize))
        .with_context(wrong)?;
    let vertices: Vec<Vertex> =
        bytemuck::cast_vec(from_columns::<6>(&all[..points], m.vertices as usize));
    let indices: Vec<u32> =
        bytemuck::cast_vec(from_columns::<1>(&all[points..], m.indices as usize));
    for p in &m.parts {
        let own = p
            .first_index
            .checked_add(p.index_count)
            .and_then(|end| indices.get(p.first_index as usize..end as usize));
        let last = p
            .first_vertex
            .checked_add(p.vertex_count)
            .filter(|end| *end <= m.vertices);
        let own = own
            .filter(|_| last.is_some() && p.index_count % 3 == 0)
            .with_context(wrong)?;
        if own.iter().any(|i| *i >= p.vertex_count) {
            bail!(wrong());
        }
    }
    let sound = |v: &Vertex| {
        v.pos
            .iter()
            .chain(&v.uv)
            .all(|n| n.is_finite() && n.abs() < 1e6)
    };
    if !vertices.iter().all(sound) {
        bail!(wrong());
    }
    let (billboard, script) = (m.billboard.clone(), m.script.clone());
    Ok(Shape::new(
        name.clone(),
        m.parts.clone(),
        vertices,
        indices,
        m.collision_node,
        billboard,
        script,
    ))
}

/// Puts models in packs and says where each is.
fn pack(
    shapes: &[&Arc<Shape>],
    shared: bool,
    blobs: &Blobs,
) -> Result<(BTreeMap<Sha, Pack>, Vec<Model>)> {
    let size = |s: &Shape| size_of_val(s.vertices()) + size_of_val(s.indices());
    let mut groups: Vec<(usize, Vec<&Arc<Shape>>)> = vec![];
    for s in shapes {
        match groups.last_mut().filter(|g| g.0 + size(s) <= PACK) {
            Some(g) => (g.0, _) = (g.0 + size(s), g.1.push(s)),
            None => groups.push((size(s), vec![s])),
        }
    }
    let written = groups.par_iter().map(|(raw, list)| {
        let mut bytes = Vec::with_capacity(*raw);
        let starts: Vec<u64> = list
            .iter()
            .map(|s| {
                let at = bytes.len() as u64;
                encode(s, &mut bytes);
                at
            })
            .collect();
        let blob = blobs.put(&zstd::encode_all(&bytes[..], LEVEL)?)?;
        let models = list.iter().zip(starts).map(|(s, at)| Model {
            blob: blob.sha256.clone(),
            at,
            vertices: s.vertices().len() as u32,
            indices: s.indices().len() as u32,
            parts: s.parts.clone(),
            collision_node: s.collision_node,
            billboard: s.billboard.clone(),
            script: s.script.clone(),
        });
        let about = Pack {
            size: blob.size,
            raw: *raw as u64,
            shared,
        };
        Ok(((blob.sha256.clone(), about), models.collect::<Vec<_>>()))
    });
    let written: Vec<_> = written.collect::<Result<_>>()?;
    let (packs, models): (Vec<_>, Vec<Vec<Model>>) = written.into_iter().unzip();
    Ok((
        packs.into_iter().collect(),
        models.into_iter().flatten().collect(),
    ))
}

/// What is known of models that are stored already, so that they are not stored again.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Known {
    pub packs: BTreeMap<Sha, Pack>,
    /// Name -> fingerprint of the model in memory, and where it is stored.
    pub models: BTreeMap<Arc<str>, (u64, Model)>,
}

impl Known {
    pub fn of(m: &Manifest, prints: &HashMap<Arc<str>, u64>) -> Self {
        let models = m
            .shapes
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), (*prints.get(k)?, v.clone()))));
        Self {
            packs: m.packs.clone(),
            models: models.collect(),
        }
    }

    fn find(&self, s: &Shape) -> Option<&Model> {
        let (print, model) = self.models.get(&s.name)?;
        let same = *print == s.hash
            && model.billboard == s.billboard
            && model.script == s.script
            && model.parts == s.parts;
        same.then_some(model)
    }
}

/// The tile of an object that was never given one.
pub fn place_of(o: &Object) -> Place {
    o.tile.unwrap_or_else(|| match &*o.class {
        "TSStatic" | "SpotLight" | "PointLight" | "WaterBlock" => {
            Place::At(Tile::at([o.pos[0], o.pos[1]]))
        }
        "DecalRoad" => {
            let first = o
                .nodes
                .first()
                .map_or([o.pos[0], o.pos[1]], |n| [n[0], n[1]]);
            Place::At(Tile::at(first))
        }
        _ => Place::Base,
    })
}

/// Stores the models that stand in several tiles in packs of their own, for all of them.
pub fn share(w: &World, blobs: &Blobs) -> Result<Known> {
    let mut places: HashMap<&Arc<str>, BTreeSet<Place>> = HashMap::new();
    for o in w.objects.values() {
        if let Some(s) = &o.shape {
            places.entry(s).or_default().insert(place_of(o));
        }
    }
    let shared = places
        .iter()
        .filter(|(_, p)| p.len() > 1)
        .filter_map(|(s, _)| w.shapes.get(*s));
    let mut shared: Vec<&Arc<Shape>> = shared.collect();
    shared.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let (packs, models) = pack(&shared, true, blobs)?;
    let models = shared
        .iter()
        .zip(models)
        .map(|(s, m)| (s.name.clone(), (s.hash, m)));
    Ok(Known {
        packs,
        models: models.collect(),
    })
}

/// The pictures of a level, by their path without extension.
pub struct Pictures {
    level: PathBuf,
    all: BTreeMap<String, Vec<String>>,
    /// Those stored earlier: path -> length, time of change and where it is.
    stored: parking_lot::Mutex<BTreeMap<String, (u64, u128, Stored)>>,
    list: PathBuf,
}

impl Pictures {
    /// `list` is a file that remembers what was stored, so that it is packed only once.
    pub fn of(level: &Path, list: PathBuf) -> Result<Self> {
        fn find(root: &Path, folder: &Path, all: &mut BTreeMap<String, Vec<String>>) -> Result<()> {
            for entry in fs::read_dir(folder)? {
                let (entry, path) = entry.map(|e| (e.file_type(), e.path()))?;
                if entry?.is_dir() {
                    find(root, &path, all)?;
                } else if path.to_str().is_some() {
                    let name = relative(root, &path);
                    if is_picture(&name) {
                        all.entry(stem(&name).to_owned()).or_default().push(name);
                    }
                }
            }
            Ok(())
        }
        let mut all = BTreeMap::new();
        if level.is_dir() {
            find(level, level, &mut all)?;
        }
        let stored = fs::read(&list).ok();
        let stored: Option<BTreeMap<_, _>> = stored.and_then(|b| serde_json::from_slice(&b).ok());
        Ok(Self {
            level: level.to_owned(),
            all,
            stored: stored.unwrap_or_default().into(),
            list,
        })
    }

    fn store(&self, name: &str, blobs: &Blobs) -> Result<Stored> {
        let path = self.level.join(name);
        let meta = fs::metadata(&path)?;
        let changed = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let known = self.stored.lock().get(name).cloned();
        if let Some((len, at, s)) = known
            && (len, at) == (meta.len(), changed)
            && blobs.has(&Blob {
                sha256: s.blob.clone(),
                size: s.size,
            })
        {
            return Ok(s);
        }
        let bytes = fs::read(&path)?;
        let packed = zstd::encode_all(&bytes[..], LEVEL)?;
        // A picture that is packed already gets no smaller.
        let zstd = packed.len() < bytes.len() / 20 * 19;
        let blob = blobs.put(if zstd { &packed } else { &bytes })?;
        let stored = Stored {
            blob: blob.sha256,
            size: blob.size,
            zstd,
        };
        self.stored
            .lock()
            .insert(name.to_owned(), (meta.len(), changed, stored.clone()));
        Ok(stored)
    }

    pub fn remember(&self) -> Result<()> {
        Ok(fs::write(
            &self.list,
            serde_json::to_vec(&*self.stored.lock())?,
        )?)
    }
}

/// A path that stays in the level and names a picture.
fn is_picture(name: &str) -> bool {
    let plain = |p: &str| !p.is_empty() && !p.starts_with('.') && !p.contains(['\\', ':', '\0']);
    let end = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    name.split('/').all(plain) && end.is_some_and(|e| PICTURES.contains(&&*e))
}

fn round(v: f64, per: f64) -> f64 {
    // Without a minus in front of zero.
    (v * per).round() / per + 0.0
}

fn item(o: &Object) -> Result<Item> {
    Ok(Item {
        id: o.id,
        class: o.class.clone(),
        group: o.group.clone(),
        name: o.name.clone(),
        pos: o.pos.map(|v| round(v, 1e4)),
        rot: o.rot.map(|r| r.map(|v| round(v, 1e7))),
        scale: o.scale,
        shape: o.shape.clone(),
        nodes: o.nodes.iter().map(|n| n.map(|v| round(v, 1e4))).collect(),
        fields: serde_json::from_str(&o.extra)
            .with_context(|| format!("the fields of object {}", o.id))?,
    })
}

/// The loose files by the tile in which their parts lie. `base` has what lies nowhere.
fn loose_parts(files: &LevelFiles) -> Result<BTreeMap<Place, BTreeMap<String, Value>>> {
    let mut parts: BTreeMap<Place, BTreeMap<String, Value>> = BTreeMap::new();
    let divided = |list: &mut Value, of: &dyn Fn(&Value) -> Option<Place>| {
        let mut own: BTreeMap<Place, Vec<Value>> = BTreeMap::new();
        for v in list.as_array_mut().map(std::mem::take).unwrap_or_default() {
            own.entry(of(&v).unwrap_or(Place::Base)).or_default().push(v);
        }
        own
    };
    for (name, file) in files {
        let mut all: Value = serde_json::from_slice(&file.bytes()?)
            .with_context(|| format!("{name} is not JSON"))?;
        let mut put = |place: Place, v: Value| {
            parts.entry(place).or_default().insert(name.to_string(), v);
        };
        match &**name {
            labels::FILE => {
                let middle = |v: &Value| {
                    let m = serde_json::from_value::<Label>(v.clone()).ok()?.middle();
                    Some(Place::At(Tile::at([m.x.into(), m.y.into()])))
                };
                for (place, own) in divided(&mut all, &middle) {
                    put(place, own.into());
                }
            }
            PARKING if all[SPOTS].is_array() => {
                let at = |v: &Value| {
                    let at = [v["pos"][0].as_f64()?, v["pos"][1].as_f64()?];
                    Some(Place::At(Tile::at(at)))
                };
                let mut own = divided(&mut all[SPOTS], &at);
                all[SPOTS] = own.remove(&Place::Base).unwrap_or_default().into();
                put(Place::Base, all);
                for (place, own) in own {
                    put(place, json!({SPOTS: own}));
                }
            }
            _ => put(Place::Base, all),
        }
    }
    Ok(parts)
}

/// The tiles in which a loose file is no longer the same.
pub fn places_changed(
    name: &Arc<str>,
    before: Option<&Arc<LevelFile>>,
    after: Option<&LevelFile>,
) -> Result<BTreeSet<Place>> {
    let parts = |f: Option<Arc<LevelFile>>| -> Result<BTreeMap<Place, Value>> {
        let Some(f) = f else {
            return Ok(BTreeMap::new());
        };
        let parts = loose_parts(&LevelFiles::from([(name.clone(), f)]))?;
        let only = |(place, files): (Place, BTreeMap<String, Value>)| Some((place, files.into_values().next()?));
        Ok(parts.into_iter().filter_map(only).collect())
    };
    let (a, b) = (
        parts(before.cloned())?,
        parts(after.map(|f| Arc::new(f.clone())))?,
    );
    let all: BTreeSet<Place> = a.keys().chain(b.keys()).copied().collect();
    Ok(all.into_iter().filter(|p| a.get(p) != b.get(p)).collect())
}

/// Every tile that the map has something in.
pub fn places(w: &World) -> Result<BTreeSet<Place>> {
    let mut all: BTreeSet<Place> = w.objects.values().map(|o| place_of(o)).collect();
    all.insert(Place::Base);
    all.extend(loose_parts(&w.files)?.into_keys());
    Ok(all)
}

/// Stores a tile of the map and gives its manifest. What `before` has, stays where it is stored.
pub fn write(
    w: &World,
    place: Place,
    pictures: &Pictures,
    before: &[&Known],
    blobs: &Blobs,
) -> Result<(Blob, Manifest)> {
    let objects: Vec<&Arc<Object>> = w
        .objects
        .values()
        .filter(|o| place_of(o) == place)
        .collect();
    let names: BTreeSet<&Arc<str>> = objects.iter().filter_map(|o| o.shape.as_ref()).collect();
    let shapes = names.iter().map(|n| {
        w.shapes
            .get(*n)
            .with_context(|| format!("the model {n} is missing"))
    });
    let shapes: Vec<&Arc<Shape>> = shapes.collect::<Result<_>>()?;

    let find = |s: &Shape| before.iter().find_map(|k| Some((*k, k.find(s)?)));
    let mut used: HashMap<&Sha, u64> = HashMap::new();
    for (_, m) in shapes.iter().filter_map(|s| find(s)) {
        *used.entry(&m.blob).or_default() += m.raw();
    }
    let worn = |k: &Known, m: &Model| {
        k.packs
            .get(&m.blob)
            .is_none_or(|p| !p.shared && used[&m.blob] * 2 < p.raw)
    };
    let (mut packs, mut models, mut fresh) = (BTreeMap::new(), BTreeMap::new(), vec![]);
    for s in shapes.iter().copied() {
        match find(s).filter(|(k, m)| !worn(k, m)) {
            Some((k, m)) => {
                packs.insert(m.blob.clone(), k.packs[&m.blob].clone());
                models.insert(s.name.clone(), m.clone());
            }
            None => fresh.push(s),
        }
    }
    let (new, places) = pack(&fresh, false, blobs)?;
    packs.extend(new);
    models.extend(fresh.iter().map(|s| s.name.clone()).zip(places));

    let mut materials: BTreeSet<&str> = shapes.iter().flat_map(|s| s.materials()).collect();
    // Roads and the like name one in their fields.
    let named = objects
        .iter()
        .filter(|o| o.shape.is_none())
        .flat_map(|o| o.extra.split('"'));
    materials.extend(named.filter(|n| w.materials.contains_key(*n)));
    let materials = materials
        .iter()
        .filter_map(|m| w.materials.get_key_value(*m));
    let materials: BTreeMap<&Arc<str>, &Arc<Material>> = materials.collect();
    let texts = materials.values().map(|m| m.json.as_str());
    let texts = texts.chain(objects.iter().map(|o| o.extra.as_str()));
    let stems: BTreeSet<&str> = texts.flat_map(|t| files_in(w, t)).collect();
    let mut files: Vec<&String> = stems
        .iter()
        .filter_map(|s| pictures.all.get(*s))
        .flatten()
        .collect();
    if place == Place::Base {
        // The picture of the level itself and the like.
        files.extend(
            pictures
                .all
                .values()
                .flatten()
                .filter(|f| !f.starts_with("art/")),
        );
        files.sort_unstable();
        files.dedup();
    }
    let files = files
        .par_iter()
        .map(|f| Ok(((*f).clone(), pictures.store(f, blobs)?)));
    let manifest = Manifest {
        format: FORMAT.into(),
        tile: place,
        outline: match place {
            Place::At(t) => Some(t.outline()),
            Place::Base => None,
        },
        packs,
        objects: objects.iter().map(|o| item(o)).collect::<Result<_>>()?,
        shapes: models,
        materials: materials
            .into_iter()
            .map(|(k, m)| Ok((k.clone(), serde_json::from_str(&m.json)?)))
            .collect::<Result<_>>()?,
        files: files.collect::<Result<_>>()?,
        loose: loose_parts(&w.files)?.remove(&place).unwrap_or_default(),
    };
    Ok((manifest.store(blobs)?, manifest))
}

/// What a tile may hold. BeamNG runs what some other objects carry: it pastes the `luaFunction` of a BeamNGTrigger into Lua, for one.
const CLASSES: [&str; 9] = [
    "TSStatic",
    "DecalRoad",
    "River",
    "MeshRoad",
    "WaterBlock",
    "WaterPlane",
    "SpotLight",
    "PointLight",
    "SpawnSphere",
];
/// Parts of the names of fields that hold code, or say what is spawned or read.
const NOT_FIELDS: [&str; 7] = ["script", "command", "function", "lua", "class", "spawn", "file"];
const LARGEST_FIELDS: usize = 16 << 10;

fn no_code(key: &str, words: &[&str]) -> Result<()> {
    // The game does not mind the case of a field name.
    let low = key.to_ascii_lowercase();
    if words.iter().any(|w| low.contains(w)) {
        bail!("the field {key} cannot be used: BeamNG may run it, or read a file by it");
    }
    Ok(())
}

/// Tiles go to everybody, and later into the game. So nothing in them may be more than a thing to look at or drive on. `base` holds the
/// sky and the settings of the level, which admins make.
pub fn harmless(place: Place, class: &str, name: &str, fields: &Map<String, Value>) -> Result<()> {
    let words = match place {
        Place::Base => &NOT_FIELDS[..4],
        Place::At(_) => &NOT_FIELDS[..],
    };
    if place != Place::Base && !CLASSES.contains(&class) {
        bail!("a tile holds no {class}; only {}", CLASSES.join(", "));
    }
    let plain = |c: char| c.is_alphanumeric() || " _-.".contains(c);
    if !name.chars().all(plain) {
        bail!("a name holds letters, digits, spaces, `_`, `-` and `.`");
    }
    fields.keys().try_for_each(|k| no_code(k, words))
}

/// The same for a material: BeamNG makes an object of the `class` it names.
pub fn harmless_material(name: &str, material: &Value) -> Result<()> {
    let fields = material.as_object().with_context(|| format!("the material {name} is no object"))?;
    if fields.get("class").is_some_and(|c| c != "Material") {
        bail!("the material {name} is not of the class Material");
    }
    fields.keys().try_for_each(|k| no_code(k, &NOT_FIELDS[..4])).with_context(|| format!("material {name}"))
}

/// Reads and checks a manifest. `place` is the tile it was given out as.
pub fn read(blobs: &Blobs, sha: &Sha, place: Place) -> Result<Manifest> {
    let bytes = blobs.unpacked(sha, LARGEST_MANIFEST)?;
    let m: Manifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("the list of tile {place} cannot be read"))?;
    if m.format != FORMAT {
        bail!(
            "tile {place} has the format {:?}; a newer version of this program may read it",
            m.format
        );
    }
    if m.tile != place {
        bail!("the list of tile {place} is that of {}", m.tile);
    }
    if let Some(f) = m.files.keys().find(|f| !is_picture(f)) {
        bail!("tile {place} has a file {f:?}, which is not a picture of the level");
    }
    for (name, model) in &m.shapes {
        if name.starts_with(ground::FOLDER) {
            bail!("tile {place} has the model {name}, but automatic ground belongs to no tile");
        }
        if !m.packs.contains_key(&model.blob) {
            bail!("the model {name} of tile {place} is in no pack");
        }
    }
    let sound = |o: &Item| {
        let numbers = o
            .pos
            .iter()
            .chain(o.rot.iter().flatten())
            .chain(o.scale.iter().flatten());
        numbers
            .chain(o.nodes.iter().flatten())
            .all(|n| n.is_finite() && n.abs() < 1e7)
            && o.fields.is_object()
    };
    if let Some(o) = m.objects.iter().find(|o| !sound(o)) {
        bail!(
            "object {} of tile {place} has impossible numbers or fields",
            o.id
        );
    }
    if let Some(name) = m
        .objects
        .iter()
        .filter_map(|o| o.shape.as_ref())
        .find(|s| !m.shapes.contains_key(*s))
    {
        bail!("tile {place} uses the model {name} but does not have it");
    }
    for o in &m.objects {
        let fields = o.fields.as_object().context("no fields")?;
        harmless(place, &o.class, &o.name, fields)
            .and_then(|()| match o.fields.to_string().len() > LARGEST_FIELDS {
                true => Err(anyhow!("it has more than {} KB of fields", LARGEST_FIELDS >> 10)),
                false => Ok(()),
            })
            .with_context(|| format!("object {} of tile {place}", o.id))?;
    }
    for (name, material) in &m.materials {
        harmless_material(name, material).with_context(|| format!("tile {place}"))?;
    }
    if let Some(name) = m.loose.keys().find(|n| !crate::files::loose(n)) {
        bail!("tile {place} has a file {name:?}, which does not belong in a level");
    }
    Ok(m)
}

/// Tiles on their way into the map.
pub struct Loading {
    pub parts: Vec<Manifest>,
    /// Of each part, by the name in its manifest.
    models: Vec<HashMap<Arc<str>, Shape>>,
}

/// What a tile brought, for the next time it is stored.
pub type Knowns = BTreeMap<Place, Known>;

impl Loading {
    /// Unpacks the models. They go through a file in `dir` without a name, not through memory.
    pub fn new(parts: Vec<Manifest>, dir: &Path, blobs: &Blobs) -> Result<Self> {
        let mut wanted: BTreeMap<&Sha, Vec<(usize, &Arc<str>, &Model)>> = BTreeMap::new();
        for (i, m) in parts.iter().enumerate() {
            for (name, model) in &m.shapes {
                wanted
                    .entry(&model.blob)
                    .or_default()
                    .push((i, name, model));
            }
        }
        let scratch = parking_lot::Mutex::new((Scratch::create(dir)?, vec![]));
        wanted
            .par_iter()
            .try_for_each(|(sha, list)| -> Result<()> {
                let bytes = blobs.unpacked(sha, LARGEST_PACK)?;
                // Tiles share models, and then the same place in the same pack.
                let mut once: BTreeMap<(u64, &Arc<str>), Vec<usize>> = BTreeMap::new();
                let mut of: HashMap<(u64, &Arc<str>), &Model> = HashMap::new();
                for (i, name, model) in list {
                    let key = (model.at, *name);
                    if *of.entry(key).or_insert(model) != *model {
                        bail!("the model {name} is described in two ways");
                    }
                    once.entry(key).or_default().push(*i);
                }
                for (key, users) in once {
                    let shape = decode(key.1, of[&key], &bytes)?;
                    let mut scratch = scratch.lock();
                    scratch.0.add(shape)?;
                    scratch.1.push(users);
                }
                Ok(())
            })?;
        let (scratch, users) = scratch.into_inner();
        let mut models: Vec<HashMap<Arc<str>, Shape>> =
            parts.iter().map(|_| HashMap::new()).collect();
        for (shape, users) in scratch.finish()?.into_iter().zip(users) {
            for i in &users[1..] {
                models[*i].insert(shape.name.clone(), shape.moved(shape.geometry.again()));
            }
            models[users[0]].insert(shape.name.clone(), shape);
        }
        Ok(Self { parts, models })
    }

    /// Writes the pictures of the tiles into the level. One that is there with other content gets the name of the tile added,
    /// also in the materials.
    pub fn pictures(&mut self, level: &Path, level_name: &str, blobs: &Blobs) -> Result<usize> {
        let mut new = 0;
        for m in &mut self.parts {
            let place = m.tile;
            let files: Vec<(&String, &Stored)> = m.files.iter().collect();
            let done: Vec<Option<(String, String)>> = files
                .par_iter()
                .map(|(name, s)| {
                    let bytes = match s.zstd {
                        true => blobs.unpacked(&s.blob, LARGEST_PICTURE)?,
                        false => fs::read(blobs.path(&s.blob))?,
                    };
                    let path = level.join(name);
                    let there = fs::read(&path).ok();
                    if there.as_ref() == Some(&bytes) {
                        return Ok(None);
                    }
                    let to = match there {
                        None => (*name).clone(),
                        Some(_) => beside(name, place),
                    };
                    let path = level.join(&to);
                    fs::create_dir_all(path.parent().context("a file without a folder")?)?;
                    fs::write(&path, bytes)?;
                    Ok(Some(((*name).clone(), to)))
                })
                .collect::<Result<_>>()?;
            let done: Vec<(String, String)> = done.into_iter().flatten().collect();
            new += done.len();
            for (from, to) in done.iter().filter(|(a, b)| a != b) {
                rename_picture(m, level_name, from, to)?;
            }
        }
        Ok(new)
    }

    /// The change that puts these tiles in the place of what the map has of them. Things of other tiles keep their names and numbers;
    /// what clashes with them gets another here.
    pub fn draft(&self, w: &World) -> Result<(Draft, Knowns)> {
        let coming: BTreeSet<Place> = self.parts.iter().map(|p| p.tile).collect();
        let stays = |o: &Object| !coming.contains(&place_of(o));
        let mut shapes: HashMap<Arc<str>, u64> = HashMap::new();
        let mut materials: HashMap<Arc<str>, Value> = HashMap::new();
        let mut leaving: HashSet<Arc<str>> = HashSet::new();
        for o in w.objects.values() {
            let Some(s) = w.shape_of(o) else { continue };
            if !stays(o) {
                leaving.insert(s.name.clone());
                continue;
            }
            if shapes.insert(s.name.clone(), look(s)).is_none() {
                for m in s.materials() {
                    if let Some((k, m)) = w
                        .materials
                        .get_key_value(m)
                        .filter(|(k, _)| !materials.contains_key(*k))
                    {
                        materials.insert(k.clone(), serde_json::from_str(&m.json)?);
                    }
                }
            }
        }
        let kept: HashSet<u64> = w
            .objects
            .values()
            .filter(|o| stays(o))
            .map(|o| o.id)
            .collect();
        let mut draft = Draft::default();
        let mut knowns = Knowns::new();
        let mut taken = kept.clone();
        let mut next = w.next_id;
        next = next.max(
            self.parts
                .iter()
                .flat_map(|p| &p.objects)
                .map(|o| o.id)
                .filter(|id| *id < 1 << 53)
                .max()
                .unwrap_or(0),
        );
        for (m, models) in self.parts.iter().zip(&self.models) {
            let place = m.tile;
            let prints = models.iter().map(|(k, s)| (k.clone(), s.hash)).collect();
            knowns.insert(place, Known::of(m, &prints));

            let mut other: HashMap<String, String> = HashMap::new();
            for (name, v) in &m.materials {
                let (name, v) = match materials.get(name) {
                    Some(there) if there == v => continue,
                    None => (name.clone(), v.clone()),
                    Some(_) => {
                        let new: Arc<str> = format!("{name}@{place}").into();
                        other.insert(name.to_string(), new.to_string());
                        (new.clone(), named(v, name, &new))
                    }
                };
                let new = Material::parse(&name, &v)?;
                if w.materials.get(&name).is_none_or(|m| **m != new) {
                    draft.materials.push((name.clone(), Some(new)));
                }
                materials.insert(name, v);
            }

            let mut called: HashMap<Arc<str>, Arc<str>> = HashMap::new();
            let mut names: Vec<Arc<str>> = models.keys().cloned().collect();
            names.sort_unstable();
            for name in names {
                let shape = &models[&name];
                let mut shape = shape.moved(shape.geometry.again());
                if shape.materials().iter().any(|m| other.contains_key(*m)) {
                    shape = shape.renamed(name.clone(), &other);
                }
                let print = look(&shape);
                if shapes.get(&name).is_some_and(|there| *there != print) {
                    let new: Arc<str> = beside(&name, place).into();
                    called.insert(name.clone(), new.clone());
                    shape = shape.renamed(new, &HashMap::new());
                }
                let name = shape.name.clone();
                if shapes.insert(name.clone(), print).is_none()
                    && w.shapes.get(&name).is_none_or(|s| look(s) != print)
                {
                    draft.shapes.push((name, Some(shape)));
                }
            }

            for i in &m.objects {
                let mut id = i.id;
                if id == 0 || id >= 1 << 53 || !taken.insert(id) {
                    next += 1;
                    id = next;
                    taken.insert(id);
                }
                let shape = i.shape.as_ref().map(|s| called.get(s).unwrap_or(s).clone());
                let new = Object {
                    id,
                    class: i.class.clone(),
                    group: i.group.clone(),
                    name: i.name.clone(),
                    pos: i.pos,
                    rot: i.rot,
                    scale: i.scale,
                    shape,
                    nodes: i.nodes.clone(),
                    extra: serde_json::to_string(&i.fields)?,
                    tile: Some(place),
                    rev: 0,
                    by: "".into(),
                    why: "".into(),
                    at: 0,
                };
                let same = |o: &Arc<Object>| {
                    let bare = Object {
                        rev: o.rev,
                        by: o.by.clone(),
                        why: o.why.clone(),
                        at: o.at,
                        ..new.clone()
                    };
                    **o == bare
                };
                if !w.objects.get(&id).is_some_and(same) {
                    draft.objects.push((id, Some(new)));
                }
            }
        }
        let gone = w.objects.keys().filter(|id| !taken.contains(id));
        draft.objects.extend(gone.map(|id| (*id, None)));
        let gone = leaving.iter().filter(|s| !shapes.contains_key(*s));
        draft.shapes.extend(gone.map(|s| (s.clone(), None)));
        draft.files = self.loose(w, &coming)?;
        Ok((draft, knowns))
    }

    /// The loose files with the parts of these tiles in place of what was there of them.
    fn loose(
        &self,
        w: &World,
        coming: &BTreeSet<Place>,
    ) -> Result<Vec<(Arc<str>, Option<LevelFile>)>> {
        let mut parts = loose_parts(&w.files)?;
        parts.retain(|p, _| !coming.contains(p));
        parts.extend(self.parts.iter().map(|m| (m.tile, m.loose.clone())));
        let mut whole: BTreeMap<String, Value> = BTreeMap::new();
        for part in parts.into_values() {
            for (name, v) in part {
                match whole.get_mut(&name) {
                    None => {
                        whole.insert(name, v);
                    }
                    Some(Value::Array(all)) => {
                        if let Value::Array(more) = v {
                            all.extend(more);
                        }
                    }
                    Some(all) => {
                        if let (Some(all), Some(more)) =
                            (all[SPOTS].as_array_mut(), v[SPOTS].as_array())
                        {
                            all.extend(more.iter().cloned());
                        }
                    }
                }
            }
        }
        let mut changes = vec![];
        for (name, v) in whole {
            let new = LevelFile::new(&serde_json::to_vec_pretty(&v)?);
            let there = w.files.get(&*name).map(|f| f.bytes()).transpose()?;
            let there = there.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            if there.as_ref() != Some(&v) {
                changes.push((name.into(), Some(new)));
            }
        }
        Ok(changes)
    }
}

/// All that makes a model what it is, but for its name.
fn look(s: &Shape) -> u64 {
    let mut all = crate::model::Fnv(s.hash);
    for text in [&s.billboard, &s.script].into_iter().flatten() {
        all.write(text.as_bytes());
    }
    all.0
}

/// `art/a.dds` -> `art/a@16984-10641.dds`
fn beside(name: &str, place: Place) -> String {
    let stem = stem(name);
    format!("{stem}@{place}{}", &name[stem.len()..])
}

/// A definition of a material under another name.
fn named(v: &Value, old: &str, new: &str) -> Value {
    let mut v = v.clone();
    for key in ["name", "mapTo", "internalName"] {
        if v.get(key).and_then(Value::as_str) == Some(old) {
            v[key] = new.into();
        }
    }
    v
}

fn rename_picture(m: &mut Manifest, level: &str, from: &str, to: &str) -> Result<()> {
    let (old, new) = (stem(from), stem(to));
    fn walk(v: &mut Value, change: &impl Fn(&str) -> Option<String>) {
        match v {
            Value::String(s) => {
                if let Some(new) = change(s) {
                    *s = new;
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|v| walk(v, change)),
            Value::Object(o) => o.values_mut().for_each(|v| walk(v, change)),
            _ => {}
        }
    }
    let change = |s: &str| {
        let whole = format!("/levels/{level}/{old}");
        let here = stem(s) == whole || stem(s) == old || stem(s) == &whole[1..];
        here.then(|| s.replace(old, new))
    };
    m.materials.values_mut().for_each(|v| walk(v, &change));
    m.objects
        .iter_mut()
        .for_each(|o| walk(&mut o.fields, &change));
    Ok(())
}

/// What [`store`] did.
pub struct Outcome {
    pub tiles: BTreeMap<Place, Blob>,
    /// Of all files together, each counted once.
    pub bytes: u64,
    pub files: usize,
    pub largest: Vec<(Place, u64)>,
}

/// Stores a whole divided map.
pub fn store(
    w: &World,
    level: &Path,
    folder: &Path,
    say: &(dyn Fn(String) + Sync),
) -> Result<Outcome> {
    let blobs = Blobs::at(folder.join("blobs"));
    let pictures = Pictures::of(level, folder.join("pictures.json"))?;
    say("storing the models that several tiles share".into());
    let shared = share(w, &blobs)?;
    let (mut tiles, mut all, mut sizes) = (BTreeMap::new(), BTreeMap::new(), vec![]);
    for place in places(w)? {
        let (blob, manifest) = write(w, place, &pictures, &[&shared], &blobs)?;
        let own = manifest.blobs();
        let size = own.iter().map(|b| b.size).sum::<u64>() + blob.size;
        say(format!(
            "{place}: {} objects, {} models, {:.1} MB",
            manifest.objects.len(),
            manifest.shapes.len(),
            size as f64 / 1e6
        ));
        all.extend(own.into_iter().map(|b| (b.sha256, b.size)));
        all.insert(blob.sha256.clone(), blob.size);
        sizes.push((place, size));
        tiles.insert(place, blob);
    }
    pictures.remember()?;
    sizes.sort_by_key(|s| std::cmp::Reverse(s.1));
    fs::write(
        folder.join("tiles.json"),
        serde_json::to_vec_pretty(&tiles)?,
    )?;
    Ok(Outcome {
        tiles,
        bytes: all.values().sum(),
        files: all.len(),
        largest: sizes,
    })
}

/// Puts all tiles of a folder of [`store`] in a new map, with their pictures in `level`.
pub fn open_all(folder: &Path, level_name: &str, dir: &Path) -> Result<World> {
    let blobs = Blobs::at(folder.join("blobs"));
    let tiles: BTreeMap<Place, Blob> =
        serde_json::from_slice(&fs::read(folder.join("tiles.json"))?)?;
    let parts = tiles
        .par_iter()
        .map(|(p, b)| read(&blobs, &b.sha256, *p))
        .collect::<Result<_>>()?;
    let mut loading = Loading::new(parts, dir, &blobs)?;
    loading.pictures(&dir.join("level"), level_name, &blobs)?;
    let mut w = World {
        level: level_name.into(),
        ..Default::default()
    };
    let (draft, _) = loading.draft(&w)?;
    w.commit("server", "", draft);
    w.next_id = w.objects.keys().last().copied().unwrap_or(0);
    w.history.clear();
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::pack_normal;
    use glam::Vec3;

    const A: Place = Place::At(Tile { x: 16984, y: 10641 });
    const B: Place = Place::At(Tile { x: 16985, y: 10641 });

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("gme-tile-{name}-{}", std::process::id()));
            fs::create_dir_all(dir.join("level/art")).unwrap();
            Self(dir)
        }

        fn blobs(&self) -> Blobs {
            Blobs::at(self.0.join("blobs"))
        }

        fn pictures(&self) -> Pictures {
            Pictures::of(&self.0.join("level"), self.0.join("pictures.json")).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn only_damaged_files_are_dropped() {
        let folder = Folder::new("damaged");
        let blobs = folder.blobs();
        assert_eq!(blobs.drop_damaged().unwrap(), 0, "nothing was fetched yet");
        let [good, bad] = [b"good".as_slice(), b"soon bad"].map(|b| blobs.put(b).unwrap());
        // As long as before, so that its size says nothing.
        fs::write(blobs.path(&bad.sha256), b"now bad!").unwrap();
        let coming = blobs.path(&good.sha256).with_file_name(".1-1.tmp");
        fs::write(&coming, b"half").unwrap();
        assert!(blobs.has(&bad));
        assert_eq!(blobs.drop_damaged().unwrap(), 1);
        assert!(blobs.has(&good) && !blobs.has(&bad) && coming.exists());
    }

    fn shape(name: &str, material: &str, x: f32, triangles: u32) -> Shape {
        let vertices = (0..triangles * 3).map(|i| Vertex {
            pos: [x + i as f32 * 0.37, (i % 7) as f32, 1.5],
            normal: pack_normal(Vec3::Z),
            uv: [i as f32 * 0.1, -0.5],
        });
        let n = triangles * 3;
        let part = Part {
            node: "a_a2".into(),
            detail: 2,
            material: material.into(),
            first_vertex: 0,
            vertex_count: n,
            first_index: 0,
            index_count: n,
        };
        Shape::new(
            name.into(),
            vec![part],
            vertices.collect(),
            (0..n).collect(),
            false,
            None,
            None,
        )
    }

    fn object(shape: &str, x: f64, place: Place) -> Object {
        Object {
            id: 0,
            class: "TSStatic".into(),
            group: "g".into(),
            name: "".into(),
            pos: [x, 1.0, 2.0],
            rot: None,
            scale: None,
            shape: Some(shape.into()),
            nodes: vec![],
            extra: r#"{"collisionType":"None"}"#.into(),
            tile: Some(place),
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        }
    }

    fn material(name: &str, colour: &str) -> (Arc<str>, Option<Material>) {
        let v = json!({"name": name, "mapTo": name, "Stages": [{"baseColorMap": format!("/levels/l/art/{colour}.png")}]});
        (name.into(), Some(Material::parse(name, &v).unwrap()))
    }

    fn world(folder: &Folder) -> World {
        for colour in ["red", "blue"] {
            fs::write(
                folder.0.join(format!("level/art/{colour}.dds")),
                colour.repeat(100),
            )
            .unwrap();
        }
        let mut w = World {
            level: "l".into(),
            ..Default::default()
        };
        let list = [
            object("tree.dae", 1.0, A),
            object("tree.dae", 500.0, B),
            object("house.dae", 2.0, A),
            object("shed.dae", 501.0, B),
        ];
        let mut draft = Draft::default();
        draft.objects = list.into_iter().map(|o| (w.new_id(), Some(o))).collect();
        draft.shapes = [
            ("tree.dae", "leaf", 5),
            ("house.dae", "brick", 40),
            ("shed.dae", "wood", 9),
        ]
        .map(|(n, m, t)| (n.into(), Some(shape(n, m, 0.0, t))))
        .into();
        draft.materials = vec![
            material("leaf", "red"),
            material("brick", "red"),
            material("wood", "blue"),
        ];
        let labels = json!([
            {"name": "Here", "spot": {"at": [1.0, 1.0, 0.0], "radius": 5.0}},
            {"name": "There", "spot": {"at": [500.0, 1.0, 0.0], "radius": 5.0}}
        ]);
        let spots =
            json!({"name": "s", SPOTS: [{"pos": [1.0, 1.0, 0.0]}, {"pos": [500.0, 1.0, 0.0]}]});
        for (name, v) in [
            ("labels.json", labels),
            (PARKING, spots),
            ("info.json", json!({"title": "x"})),
        ] {
            draft
                .files
                .push((name.into(), Some(LevelFile::new(v.to_string().as_bytes()))));
        }
        w.commit("a", "start", draft);
        w
    }

    fn load(w: &mut World, folder: &Folder, from: &[(Place, Sha)], blobs: &Blobs) -> Knowns {
        let parts = from
            .iter()
            .map(|(p, s)| read(blobs, s, *p).unwrap())
            .collect();
        let mut loading = Loading::new(parts, &folder.0, blobs).unwrap();
        loading
            .pictures(&folder.0.join("level"), "l", blobs)
            .unwrap();
        let (draft, knowns) = loading.draft(w).unwrap();
        w.next_id = w
            .next_id
            .max(draft.objects.iter().map(|o| o.0).max().unwrap_or(0));
        w.commit("server", "", draft);
        knowns
    }

    fn store_all(w: &World, folder: &Folder) -> Vec<(Place, Sha)> {
        let (blobs, pictures) = (folder.blobs(), folder.pictures());
        let shared = share(w, &blobs).unwrap();
        let all = places(w).unwrap().into_iter();
        all.map(|p| {
            (
                p,
                write(w, p, &pictures, &[&shared], &blobs).unwrap().0.sha256,
            )
        })
        .collect()
    }

    fn bare(w: &World) -> Vec<Object> {
        let bare = |o: &Arc<Object>| Object {
            rev: 0,
            at: 0,
            by: "".into(),
            why: "".into(),
            ..(**o).clone()
        };
        w.objects.values().map(bare).collect()
    }

    #[test]
    fn columns_give_back_what_went_in() {
        let rows: Vec<[u32; 6]> = (0..101u32)
            .map(|i| std::array::from_fn(|k| i.wrapping_mul(0x9E37_79B9) ^ k as u32))
            .collect();
        let mut bytes = vec![];
        into_columns(&rows, &mut bytes);
        assert_eq!(
            (bytes.len(), from_columns::<6>(&bytes, 101)),
            (101 * 24, rows)
        );
    }

    #[test]
    fn a_map_comes_back_from_its_tiles() {
        let (from, to) = (Folder::new("from"), Folder::new("to"));
        let w = world(&from);
        let tiles = store_all(&w, &from);
        assert_eq!(
            tiles.iter().map(|t| t.0).collect::<Vec<_>>(),
            [Place::Base, A, B]
        );
        let mut new = World {
            level: "l".into(),
            ..Default::default()
        };
        load(&mut new, &to, &tiles, &from.blobs());
        assert_eq!(bare(&new), bare(&w));
        assert_eq!(new.materials, w.materials);
        assert_eq!(new.shapes.len(), 3);
        for (name, s) in &w.shapes {
            assert!(s.same_content(&new.shapes[name]), "{name}");
            assert_eq!(s.vertices(), new.shapes[name].vertices());
        }
        for name in w.files.keys() {
            let json = |w: &World| {
                serde_json::from_slice::<Value>(&w.files[name].bytes().unwrap()).unwrap()
            };
            assert_eq!(json(&w), json(&new), "{name}");
        }
        let picture = fs::read(to.0.join("level/art/blue.dds")).unwrap();
        assert_eq!(picture, "blue".repeat(100).as_bytes());
        assert_eq!(store_all(&new, &to), tiles, "stored again it is the same");
    }

    #[test]
    fn a_light_goes_with_the_tile_it_stands_in() {
        use crate::lights;
        let (from, to) = (Folder::new("light-from"), Folder::new("light-to"));
        let mut w = world(&from);
        let light = Object {
            class: lights::SPOT.into(),
            shape: None,
            rot: Some(lights::aimed([0.3, 0.0, -1.0]).unwrap()),
            extra: lights::LAMP.into(),
            tile: None,
            ..object("", 500.0, B)
        };
        let id = w.new_id();
        w.commit("a", "", Draft { objects: vec![(id, Some(light))], ..Default::default() });
        let tiles = store_all(&w, &from);
        let lights_in = |place: Place| {
            let mut new = World { level: "l".into(), ..Default::default() };
            let one: Vec<_> = tiles.iter().filter(|t| t.0 == place).cloned().collect();
            load(&mut new, &to, &one, &from.blobs());
            new.objects.values().filter_map(|o| lights::of(o)).collect::<Vec<_>>()
        };
        assert!(lights_in(A).is_empty());
        let (sent, came) = (lights::of(&w.objects[&id]).unwrap(), lights_in(B));
        assert_eq!((came.len(), came[0].at, came[0].reach), (1, sent.at, sent.reach));
        assert!(came[0].beam.unwrap().to.distance(sent.beam.unwrap().to) < 1e-6);
    }

    #[test]
    fn a_project_made_of_tiles_opens_again_with_all_of_it() {
        use crate::store::{PackWriter, Project};
        let (from, to) = (Folder::new("project-from"), Folder::new("project-to"));
        let w = world(&from);
        let tiles = store_all(&w, &from);
        let mut new = World {
            level: "l".into(),
            ..Default::default()
        };
        load(&mut new, &to, &tiles, &from.blobs());
        let pack = PackWriter::create(&to.0).unwrap();
        Project::create(&to.0, "l", "l", pack, &new).unwrap();
        let (_, again) = Project::open(&to.0).unwrap();
        assert!(!w.files.is_empty());
        assert_eq!(bare(&again), bare(&w));
        assert!(crate::divide::lost(&w, &again).unwrap().is_empty());
        assert!(crate::divide::differences(&w, &again).is_empty());
    }

    #[test]
    fn a_new_version_stores_only_what_changed() {
        let f = Folder::new("again");
        let (mut w, blobs) = (world(&f), f.blobs());
        let tiles = store_all(&w, &f);
        let knowns = load(&mut w, &f, &tiles, &blobs);
        let before = read(&blobs, &tiles[1].1, A).unwrap();
        let (same, _) = write(&w, A, &f.pictures(), &[&knowns[&A]], &blobs).unwrap();
        assert_eq!(same.sha256, tiles[1].1);
        w.commit(
            "a",
            "",
            Draft {
                shapes: vec![(
                    "house.dae".into(),
                    Some(shape("house.dae", "brick", 9.0, 41)),
                )],
                ..Default::default()
            },
        );
        let (_, after) = write(&w, A, &f.pictures(), &[&knowns[&A]], &blobs).unwrap();
        assert_eq!(
            before.shapes["tree.dae"], after.shapes["tree.dae"],
            "the shared pack stays"
        );
        assert_ne!(
            before.shapes["house.dae"].blob,
            after.shapes["house.dae"].blob
        );
        assert_eq!(after.packs.len(), 2);
    }

    #[test]
    fn a_tile_replaces_only_itself_and_what_clashes_gets_another_name() {
        let (f, theirs) = (Folder::new("clash"), Folder::new("clash-theirs"));
        let (mut w, blobs) = (world(&f), theirs.blobs());
        // Somebody else changed the tree, its material and a picture in tile B, removed the shed and added a bench.
        let mut t = world(&theirs);
        fs::write(theirs.0.join("level/art/red.dds"), "other").unwrap();
        let shed = *t
            .objects
            .iter()
            .find(|o| o.1.shape.as_deref() == Some("shed.dae"))
            .unwrap()
            .0;
        let first_tree = *t.objects.keys().next().unwrap();
        t.commit(
            "b",
            "",
            Draft {
                objects: vec![
                    (shed, None),
                    (first_tree, Some(object("bench.dae", 510.0, B))),
                ],
                shapes: vec![
                    ("tree.dae".into(), Some(shape("tree.dae", "leaf", 0.0, 6))),
                    (
                        "bench.dae".into(),
                        Some(shape("bench.dae", "brick", 0.0, 3)),
                    ),
                ],
                ..Default::default()
            },
        );
        let (sha, _) = write(&t, B, &theirs.pictures(), &[], &blobs).unwrap();
        load(&mut w, &f, &[(B, sha.sha256)], &blobs);
        let of = |p: Place| w.objects.values().filter(move |o| o.tile == Some(p));
        assert_eq!(of(A).count(), 2, "tile A keeps its tree and its house");
        let tree = of(A)
            .find(|o| o.shape.as_deref() == Some("tree.dae"))
            .unwrap();
        assert_eq!(w.shape_of(tree).unwrap().triangles(), 5);
        let new: Vec<&str> = of(B).filter_map(|o| o.shape.as_deref()).collect();
        assert_eq!(new.len(), 2);
        assert!(
            new.contains(&"tree@16985-10641.dae") && new.contains(&"bench.dae"),
            "{new:?}"
        );
        assert!(
            !w.shapes.contains_key("shed.dae"),
            "nothing uses it any more"
        );
        let bench = &w.shapes["bench.dae"];
        assert_eq!(bench.materials(), ["brick@16985-10641"]);
        let m = &w.materials["brick@16985-10641"];
        assert_eq!(m.base.as_deref(), Some("/levels/l/art/red@16985-10641.png"));
        assert_eq!(
            fs::read(f.0.join("level/art/red@16985-10641.dds")).unwrap(),
            b"other"
        );
        assert_eq!(
            fs::read(f.0.join("level/art/red.dds")).unwrap(),
            "red".repeat(100).as_bytes()
        );
        let ids: BTreeSet<u64> = w.objects.keys().copied().collect();
        assert_eq!(ids.len(), 4);
    }

    #[test]
    fn a_hostile_tile_is_refused() {
        let f = Folder::new("hostile");
        let (w, blobs) = (world(&f), f.blobs());
        let (_, good) = write(&w, A, &f.pictures(), &[], &blobs).unwrap();
        let try_it = |change: &dyn Fn(&mut Manifest)| -> Result<()> {
            let mut m = good.clone();
            change(&mut m);
            let sha = blobs
                .put(&zstd::encode_all(&serde_json::to_vec(&m)?[..], 1)?)?
                .sha256;
            Loading::new(vec![read(&blobs, &sha, A)?], &f.0, &blobs).map(|_| ())
        };
        assert!(try_it(&|_| ()).is_ok());
        let picture = good.files.values().next().unwrap().clone();
        for path in [
            "../../.bashrc",
            "/etc/x.png",
            "art/../../x.dds",
            "mainLevel.lua",
            "art/.hidden.png",
            "C:\\x.png",
            "art//x.png",
        ] {
            let bad = |m: &mut Manifest| {
                m.files.insert(path.into(), picture.clone());
            };
            assert!(try_it(&bad).is_err(), "{path}");
        }
        let model = |change: &dyn Fn(&mut Model)| {
            try_it(&|m: &mut Manifest| m.shapes.values_mut().for_each(change))
        };
        assert!(model(&|m| m.at = u64::MAX).is_err());
        assert!(model(&|m| m.vertices = u32::MAX).is_err());
        assert!(model(&|m| m.parts[0].vertex_count = 1).is_err());
        assert!(model(&|m| m.parts[0].first_index = 3).is_err());
        assert!(try_it(&|m| m.tile = B).is_err());
        assert!(try_it(&|m| m.objects[0].pos[0] = 1e300).is_err());
        assert!(try_it(&|m| m.objects[0].shape = Some("none.dae".into())).is_err());
        assert!(
            try_it(&|m| {
                m.loose.insert("../x.json".into(), json!({}));
            })
            .is_err()
        );
    }
}
