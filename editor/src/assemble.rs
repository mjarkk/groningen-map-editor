//! Bringing finished meshes and placements from a file into the open project; the format is described in docs/build-file.md.
//!
//! [`read`] and [`Scene::shapes`] take long and know nothing of the project, [`plan`] compares with a frozen copy of the world, and only
//! [`ScenePlan::commit`] needs the world itself, for as long as it takes to put the lists in.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use glam::Vec3;
use memmap2::Mmap;
use parking_lot::Mutex;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use shared::old::{self, Translation};
use shared::tile::{Fields, KEY_FIELD, check_material, check_object};

use crate::build::{Mesh as Triangles, Triangle};
use crate::edit::{CutArea, Keep, Op, Taken, edit_but, plan_cut};
use crate::files::{Edited, MapFile};
use crate::model::{
    COLLISION_DETAIL, Draft, Kind, Material, Object, Shape, Vertex, World, bounds, key_of, pack_normal,
};
use crate::signals::OWN_FIELDS;
use crate::signs;
use crate::simplify::{detail_at, seen_until, simplify, thickness};
use crate::store::Scratch;
use crate::tile::place_of;

const FORMAT: &str = "groningen-build-2";
/// The same with the names of `shared::old`.
const BEFORE: &str = "agentic-build-1";
/// Squares that merged pieces are cut into: name behind the piece and side in metres, largest first.
const SQUARES: [(&str, f32); 4] = [
    ("_wide", 1024.0),
    ("_big", 512.0),
    ("_mid", 256.0),
    ("", 128.0),
];
/// With more triangles of one material than this, a square is divided in four: a smaller piece is left out of the picture
/// more often, but is one more thing to draw.
const FULL_SQUARE: usize = 24_000;
/// From these distances on a piece has a simpler version, that lies at most so many metres beside the fine one.
const FAR: [(f32, f32); 2] = [(200.0, 0.02), (500.0, 0.1)];
/// A version for far away is only kept when it has less than this part of the triangles.
const WORTH: f32 = 0.75;

#[derive(Deserialize)]
#[serde(untagged)]
enum Numbers<T> {
    /// In the data file.
    Stored {
        /// Offset in bytes.
        at: usize,
        /// Number of values.
        n: usize,
    },
    Here(Vec<T>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FarKind {
    #[default]
    Same,
    Flat,
    Thin,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mesh {
    #[serde(default)]
    name: String,
    material: String,
    p: Numbers<f32>,
    t: Numbers<u32>,
    uv: Option<Numbers<f32>>,
    n: Option<Numbers<f32>>,
    #[serde(default)]
    up: bool,
    group: Option<String>,
    #[serde(default)]
    layer: String,
    #[serde(default = "yes")]
    solid: bool,
    reach: Option<f32>,
    #[serde(default)]
    far: FarKind,
    #[serde(default)]
    fields: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Level {
    pixels: i32,
    parts: Vec<Mesh>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hull {
    p: Numbers<f32>,
    t: Numbers<u32>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Collision {
    /// "box"
    Word(String),
    Hulls(Vec<Hull>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    levels: Vec<Level>,
    #[serde(default)]
    simplify: bool,
    collision: Option<Collision>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Hits {
    Mesh,
    Simple,
    None,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Placement {
    shape: Option<String>,
    kind: Option<Kind>,
    /// Only in files of before.
    class: Option<String>,
    name: Option<String>,
    pos: [f64; 3],
    yaw: Option<f64>,
    rot: Option<[f64; 9]>,
    scale: Option<[f64; 3]>,
    collision: Option<Hits>,
    #[serde(default)]
    fields: Map<String, Value>,
    group: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Road {
    name: Option<String>,
    nodes: Vec<[f64; 4]>,
    #[serde(default)]
    fields: Map<String, Value>,
    group: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    format: String,
    name: String,
    data: Option<PathBuf>,
    #[serde(default)]
    materials: BTreeMap<String, Value>,
    #[serde(default)]
    textures: BTreeMap<String, PathBuf>,
    #[serde(default)]
    meshes: Vec<Mesh>,
    #[serde(default)]
    shapes: BTreeMap<String, Model>,
    #[serde(default)]
    objects: Vec<Placement>,
    #[serde(default)]
    roads: Vec<Road>,
}

/// Mistakes are collected, so that one try shows all of them.
#[derive(Default)]
struct Mistakes(Vec<String>);

impl Mistakes {
    fn add(&mut self, text: impl Into<String>) {
        self.0.push(text.into());
    }

    fn check(self) -> Result<()> {
        const SHOWN: usize = 60;
        if self.0.is_empty() {
            return Ok(());
        }
        let more = self.0.len().saturating_sub(SHOWN);
        let mut text = self.0[..self.0.len() - more].join("\n");
        if more > 0 {
            text += &format!("\n... and {more} more");
        }
        bail!("nothing was changed, the file has mistakes:\n{text}")
    }
}

pub struct Scene {
    file: File,
    data: Option<Mmap>,
}

/// The arrays of one mesh.
struct Arrays<'a> {
    p: &'a [f32],
    t: &'a [u32],
    uv: Option<&'a [f32]>,
    n: Option<&'a [f32]>,
    up: bool,
}

impl Arrays<'_> {
    fn count(&self) -> usize {
        self.t.len() / 3
    }

    fn corners(&self, nth: usize) -> [Vec3; 3] {
        [0, 1, 2].map(|k| Vec3::from_slice(&self.p[self.t[nth * 3 + k] as usize * 3..]))
    }

    /// None for a triangle without surface.
    fn triangle(&self, nth: usize, origin: Vec3) -> Option<Triangle> {
        let c = self.corners(nth);
        let across = (c[1] - c[0]).cross(c[2] - c[0]);
        if across.length_squared() < 1e-14 {
            return None;
        }
        let flat = match self.up {
            true => Vec3::Z,
            false => across.normalize(),
        };
        Some([0, 1, 2].map(|k| {
            let i = self.t[nth * 3 + k] as usize;
            let normal = match self.n {
                Some(n) if !self.up => Vec3::from_slice(&n[i * 3..]).normalize_or(flat),
                _ => flat,
            };
            Vertex {
                pos: (c[k] - origin).into(),
                normal: pack_normal(normal),
                uv: self.uv.map_or([0.0; 2], |uv| [uv[i * 2], uv[i * 2 + 1]]),
            }
        }))
    }
}

impl<T: bytemuck::Pod> Numbers<T> {
    fn slice<'a>(&'a self, data: Option<&'a Mmap>) -> Result<&'a [T]> {
        match self {
            Self::Here(list) => Ok(list),
            Self::Stored { at, n } => {
                let data = data.context("the file names no `data`")?;
                let bytes = n
                    .checked_mul(size_of::<T>())
                    .and_then(|len| at.checked_add(len))
                    .and_then(|end| data.get(*at..end))
                    .context("lies outside the data file")?;
                bytemuck::try_cast_slice(bytes)
                    .map_err(|_| anyhow::anyhow!("`at` is not a multiple of 4"))
            }
        }
    }
}

fn fits_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn good_path(s: &str) -> bool {
    !s.starts_with('/')
        && !s.contains('\\')
        && s.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

pub fn read(path: &Path) -> Result<Scene> {
    let text = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut file: File =
        serde_json::from_slice(&text).with_context(|| format!("in {}", path.display()))?;
    match &*file.format {
        FORMAT => {}
        BEFORE => file.translate()?,
        other => bail!("this file has format {other}, not {FORMAT}"),
    }
    let data = match &file.data {
        Some(d) => {
            let d = path.parent().unwrap_or(Path::new("")).join(d);
            let f = fs::File::open(&d).with_context(|| format!("cannot read {}", d.display()))?;
            // Whoever writes the file again must put a new one in its place; the description says so.
            Some(unsafe { Mmap::map(&f)? })
        }
        None => None,
    };
    let scene = Scene { file, data };
    scene.check()?;
    Ok(scene)
}

impl Scene {
    /// The designs that its signs name.
    pub fn designs(&self) -> impl Iterator<Item = &str> {
        self.file.objects.iter().filter_map(|o| o.fields.get("design")?.as_str())
    }
}

impl File {
    /// Of the names of before into those of now.
    fn translate(&mut self) -> Result<()> {
        let mut wrong = Mistakes::default();
        let mut to = Translation::of_any_level();
        let mut new = |class: &str, fields: &mut Fields| {
            let thing = to.object(class, "", "", std::mem::take(fields))?;
            *fields = thing.fields;
            Some(thing.kind)
        };
        let models = self.shapes.values_mut().flat_map(|s| &mut s.levels).flat_map(|l| &mut l.parts);
        for m in self.meshes.iter_mut().chain(models) {
            new(old::MODEL, &mut m.fields);
        }
        for r in &mut self.roads {
            new(old::ROAD, &mut r.fields);
        }
        for (i, o) in self.objects.iter_mut().enumerate() {
            if o.fields.values().any(Value::is_null) {
                wrong.add(format!("object {i}: a field that is null has a meaning only in format {FORMAT}"));
            }
            if o.kind.is_some() {
                wrong.add(format!("object {i}: `kind`, which is `class` in this format; or say that the format is {FORMAT}"));
            }
            let class = o.class.take();
            let kind = new(class.as_deref().unwrap_or(old::MODEL), &mut o.fields);
            o.kind = kind.filter(|_| class.is_some());
        }
        for m in self.materials.values_mut() {
            *m = to.material(m).into();
        }
        if !to.left.unknown.is_empty() {
            wrong.add(format!("not known: {}", old::listed(&to.left.unknown)));
        }
        wrong.check()
    }
}

impl Scene {
    fn arrays<'a>(&'a self, m: &'a Mesh) -> Result<Arrays<'a>> {
        let data = self.data.as_ref();
        let a = Arrays {
            p: m.p.slice(data).context("p")?,
            t: m.t.slice(data).context("t")?,
            uv: m
                .uv
                .as_ref()
                .map(|v| v.slice(data))
                .transpose()
                .context("uv")?,
            n: m.n
                .as_ref()
                .map(|v| v.slice(data))
                .transpose()
                .context("n")?,
            up: m.up,
        };
        let points = a.p.len() / 3;
        if a.p.len() % 3 != 0 || a.t.len() % 3 != 0 {
            bail!("p and t need three numbers for each point and triangle");
        }
        if a.uv.is_some_and(|v| v.len() != points * 2) || a.n.is_some_and(|v| v.len() != points * 3)
        {
            bail!("uv needs two numbers for each point, n three");
        }
        if let Some(i) = a.t.par_iter().find_any(|i| **i as usize >= points) {
            bail!("point {i} of {points}");
        }
        let numbers = [Some(a.p), a.uv, a.n];
        if numbers
            .into_iter()
            .flatten()
            .any(|l| l.par_iter().any(|v| !v.is_finite() || v.abs() > 1e5))
        {
            bail!("a number is not finite or above 100000");
        }
        Ok(a)
    }

    fn check(&self) -> Result<()> {
        let f = &self.file;
        let mut wrong = Mistakes::default();
        if !fits_name(&f.name) {
            wrong.add(format!("name {:?}: only letters, digits and _", f.name));
        }
        let models = f.shapes.iter().flat_map(|(name, s)| {
            s.levels
                .iter()
                .flat_map(|l| &l.parts)
                .map(move |m| (&**name, m))
        });
        for (at, m) in f.meshes.iter().map(|m| (&*m.name, m)).chain(models) {
            if let Err(e) = self.arrays(m) {
                wrong.add(format!("mesh {at} with {}: {e:#}", m.material));
            }
            if m.reach.is_some_and(|r| r <= 0.0 || r.is_nan()) {
                wrong.add(format!("mesh {at}: reach must be above zero"));
            }
            if !m.layer.is_empty() && !fits_name(&m.layer) {
                wrong.add(format!("mesh {at}: layer {:?}", m.layer));
            }
        }
        for (name, s) in &f.shapes {
            if !good_path(name) || !name.ends_with(".dae") {
                wrong.add(format!(
                    "shape {name}: a path in the map that ends in .dae"
                ));
            }
            if s.levels.is_empty() || s.levels.iter().any(|l| l.parts.is_empty()) {
                wrong.add(format!("shape {name}: a level without parts"));
            }
            if s.levels.windows(2).any(|l| l[0].pixels <= l[1].pixels)
                || s.levels.iter().any(|l| l.pixels < 1)
            {
                wrong.add(format!(
                    "shape {name}: `pixels` must go down from level to level"
                ));
            }
            match &s.collision {
                Some(Collision::Word(w)) if w != "box" => {
                    wrong.add(format!("shape {name}: collision {w:?}"));
                }
                Some(Collision::Hulls(list)) => {
                    for h in list {
                        if let Err(e) = self.hull(h) {
                            wrong.add(format!("shape {name}, collision: {e:#}"));
                        }
                    }
                }
                _ => {}
            }
        }
        let groups = f.meshes.iter().map(|m| &m.group);
        let groups = groups.chain(f.objects.iter().map(|o| &o.group));
        let groups: BTreeSet<&String> = groups
            .chain(f.roads.iter().map(|r| &r.group))
            .flatten()
            .collect();
        for g in groups.into_iter().filter(|g| !fits_name(g)) {
            wrong.add(format!("group {g:?}: only letters, digits and _"));
        }
        for (i, o) in f.objects.iter().enumerate() {
            if let Some(class) = &o.class {
                wrong.add(format!("object {i}: class {class:?}, which is `kind` in this format"));
            } else if o.shape.is_none() == o.kind.is_none() {
                wrong.add(format!("object {i}: give either `shape` or `kind`"));
            }
            if o.kind == Some(Kind::Model) {
                wrong.add(format!("object {i}: a model is placed with `shape`"));
            }
            let numbers = o.pos.iter().chain(o.rot.iter().flatten());
            if numbers
                .chain(o.scale.iter().flatten())
                .any(|v| !v.is_finite() || v.abs() > 1e5)
                || o.scale.is_some_and(|s| s.iter().any(|v| *v <= 0.0))
            {
                wrong.add(format!("object {i}: bad position, turn or scale"));
            }
            if o.rot.is_some_and(|r| !is_turn(&r)) {
                wrong.add(format!("object {i}: `rot` is not a pure turn"));
            }
        }
        for (i, r) in f.roads.iter().enumerate() {
            let bad =
                |n: &[f64; 4]| n.iter().any(|v| !v.is_finite() || v.abs() > 1e5) || n[3] <= 0.0;
            if r.nodes.len() < 2 || r.nodes.iter().any(bad) {
                wrong.add(format!(
                    "road {i}: two or more nodes, each with a width above zero"
                ));
            }
        }
        for (to, from) in &f.textures {
            if !good_path(to) || !from.is_absolute() || !from.is_file() {
                wrong.add(format!("texture {to}: {} is no file", from.display()));
            }
        }
        wrong.check()
    }

    fn hull(&self, h: &Hull) -> Result<Vec<Triangle>> {
        let data = self.data.as_ref();
        let (p, t) = (h.p.slice(data)?, h.t.slice(data)?);
        if p.len() % 3 != 0 || t.len() % 3 != 0 || t.iter().any(|i| *i as usize * 3 >= p.len()) {
            bail!("p and t do not fit");
        }
        let a = Arrays {
            p,
            t,
            uv: None,
            n: None,
            up: false,
        };
        Ok((0..a.count())
            .filter_map(|i| a.triangle(i, Vec3::ZERO))
            .collect())
    }

    /// Everything the scene names that neither it nor the project has. Quick, so it comes before the real work.
    pub fn missing(&self, world: &World) -> Result<()> {
        let f = &self.file;
        let mut wrong = Mistakes::default();
        let parts = f
            .shapes
            .values()
            .flat_map(|s| &s.levels)
            .flat_map(|l| &l.parts);
        let used: BTreeSet<&str> = f.meshes.iter().chain(parts).map(|m| &*m.material).collect();
        for m in used {
            if !world.materials.contains_key(m) && !f.materials.contains_key(m) {
                wrong.add(format!(
                    "material {m} is not in the project and not in the file"
                ));
            }
        }
        for (i, o) in f.objects.iter().enumerate().filter(|(_, o)| o.kind == Some(Kind::Sign)) {
            if o.shape.is_some() || o.scale.is_some() {
                wrong.add(format!("object {i}: a sign takes no `shape` or `scale`, its design says how it looks"));
            }
            if let Err(e) = signs::check(world.signs.designs(), &o.fields, false) {
                wrong.add(format!("object {i}: {e:#}"));
            }
        }
        let used: BTreeSet<&str> = f
            .objects
            .iter()
            .filter_map(|o| o.shape.as_deref())
            .collect();
        for s in used {
            if !world.shapes.contains_key(s) && !f.shapes.contains_key(s) {
                wrong.add(format!(
                    "shape {s} is not in the project and not in the file"
                ));
            }
        }
        wrong.check()
    }

    /// All shapes, on disk in `dir`: the pieces that the meshes are cut into, and the models.
    pub fn shapes(&self, dir: &Path, progress: &(dyn Fn(String) + Sync)) -> Result<Made> {
        progress("dividing into pieces".into());
        let (pieces, empty) = self.pieces()?;
        progress(format!(
            "making {} pieces",
            pieces.len() + self.file.shapes.len()
        ));
        let scratch = Mutex::new(Scratch::create(dir)?);
        let mut placed: Vec<Piece> = pieces
            .into_par_iter()
            .map(|(key, parts)| {
                let made = self.piece(key, &parts)?;
                scratch.lock().add(made.1)?;
                Ok(made.0)
            })
            .collect::<Result<_>>()?;
        placed.sort_unstable_by(|a, b| a.shape.cmp(&b.shape));
        self.file.shapes.par_iter().try_for_each(|(name, m)| {
            let shape = self.model(name, m)?;
            scratch.lock().add(shape)
        })?;
        let shapes = scratch.into_inner().finish()?;
        Ok(Made {
            shapes: shapes.into_iter().map(|s| (s.name.clone(), s)).collect(),
            pieces: placed,
            empty,
        })
    }

    /// Gives every triangle to a square: large ones where a material has few triangles, so that there are few things to draw.
    fn pieces(&self) -> Result<(BTreeMap<PieceKey, Vec<Share>>, usize)> {
        type Bundle = (String, String, bool, Option<u32>, String);
        let meshes: Vec<(usize, &Mesh, Arrays)> = self
            .file
            .meshes
            .iter()
            .enumerate()
            .map(|(i, m)| Ok((i, m, self.arrays(m)?)))
            .collect::<Result<_>>()?;
        // The finest square of every triangle; None without a surface.
        let fine = SQUARES[SQUARES.len() - 1].1;
        let squares: Vec<Vec<Option<[i32; 2]>>> = meshes
            .par_iter()
            .map(|(_, _, a)| {
                let square = |nth| {
                    let c = a.corners(nth);
                    let across = (c[1] - c[0]).cross(c[2] - c[0]);
                    (across.length_squared() >= 1e-14).then(|| {
                        let m = (c[0] + c[1] + c[2]) / 3.0 / fine;
                        [m.x.floor() as i32, m.y.floor() as i32]
                    })
                };
                (0..a.count()).into_par_iter().map(square).collect()
            })
            .collect();
        let empty = squares.iter().flatten().filter(|s| s.is_none()).count();
        // The grid starts at the corner of the scene, else a small one could lie across four large squares.
        let all = || squares.iter().flatten().flatten();
        let corner = [0, 1].map(|k| all().map(|s| s[k]).min().unwrap_or(0));
        let mut by_material: BTreeMap<(Bundle, &str), Vec<usize>> = BTreeMap::new();
        for (i, m, _) in &meshes {
            let bundle = (
                m.group.clone().unwrap_or_else(|| "static".into()),
                m.layer.clone(),
                m.solid,
                m.reach.map(|r| r.round().max(1.0) as u32),
                match m.fields.is_empty() {
                    true => String::new(),
                    false => serde_json::to_string(&m.fields)?,
                },
            );
            by_material
                .entry((bundle, &m.material))
                .or_default()
                .push(*i);
        }
        let dealt: Vec<Vec<(PieceKey, Share)>> = by_material
            .into_par_iter()
            .map(|((bundle, _), list)| {
                let at = |s: [i32; 2], size: usize| {
                    let n = (SQUARES[size].1 / fine) as i32;
                    [0, 1].map(|k| (s[k] - corner[k]).div_euclid(n))
                };
                let mut counts: Vec<HashMap<[i32; 2], usize>> = vec![HashMap::new(); SQUARES.len()];
                for s in list.iter().flat_map(|i| &squares[*i]).flatten() {
                    for (size, c) in counts.iter_mut().enumerate() {
                        *c.entry(at(*s, size)).or_default() += 1;
                    }
                }
                let mut shares: BTreeMap<(usize, [i32; 2], usize), Vec<u32>> = BTreeMap::new();
                for i in &list {
                    for (nth, s) in squares[*i].iter().enumerate() {
                        let Some(s) = s else { continue };
                        let last = SQUARES.len() - 1;
                        let size = (0..last)
                            .find(|size| counts[*size][&at(*s, *size)] <= FULL_SQUARE)
                            .unwrap_or(last);
                        let key = (size, at(*s, size), *i);
                        shares.entry(key).or_default().push(nth as u32);
                    }
                }
                let (group, layer, solid, reach, fields) = bundle;
                let shares = shares.into_iter().map(|((size, square, mesh), triangles)| {
                    let key = PieceKey {
                        group: group.clone(),
                        layer: layer.clone(),
                        solid,
                        reach,
                        fields: fields.clone(),
                        size,
                        square,
                    };
                    (key, Share { mesh, triangles })
                });
                shares.collect()
            })
            .collect();
        let mut pieces: BTreeMap<PieceKey, Vec<Share>> = BTreeMap::new();
        for (key, share) in dealt.into_iter().flatten() {
            pieces.entry(key).or_default().push(share);
        }
        // Part of the name, so it must not depend on the numbers of the scene.
        pieces.values_mut().for_each(|p| p.sort_by_key(|s| s.mesh));
        let origin = corner.map(|c| c as f32 * fine);
        let named = pieces.into_iter().map(|(mut k, v)| {
            k.square = [0, 1].map(|i| {
                ((origin[i] + k.square[i] as f32 * SQUARES[k.size].1) / fine).round() as i32
            });
            (k, v)
        });
        Ok((named.collect(), empty))
    }

    fn piece(&self, key: PieceKey, shares: &[Share]) -> Result<(Piece, Shape)> {
        let (suffix, side) = SQUARES[key.size];
        let fine = SQUARES[SQUARES.len() - 1].1;
        let origin = Vec3::new(
            key.square[0] as f32 * fine + side / 2.0,
            key.square[1] as f32 * fine + side / 2.0,
            0.0,
        );
        let mut materials: Vec<&str> = shares
            .iter()
            .map(|s| &*self.file.meshes[s.mesh].material)
            .collect();
        materials.sort_unstable();
        materials.dedup();
        let (mut same, mut flat, mut thin) = (vec![], vec![], vec![]);
        for s in shares {
            let m = &self.file.meshes[s.mesh];
            let a = self.arrays_again(m)?;
            let number = materials.binary_search(&&*m.material).unwrap_or(0);
            let list = match m.far {
                FarKind::Same => &mut same,
                FarKind::Flat => &mut flat,
                FarKind::Thin => &mut thin,
            };
            let all = s.triangles.iter();
            list.extend(all.filter_map(|t| Some((number, a.triangle(*t as usize, origin)?))));
        }
        let points = || {
            let all = same.iter().chain(&flat).chain(&thin);
            all.flat_map(|t| t.1).map(|v| Vec3::from(v.pos))
        };
        let (min, max) = bounds(points());
        let radius = (max - min).length() / 2.0;
        let count = same.len() + flat.len() + thin.len();

        let mut far: Vec<(f32, Vec<(usize, Triangle)>)> = vec![];
        if key.reach.is_none() && flat.len() + thin.len() > 0 {
            let of_part = thickness(&thin.iter().map(|t| t.1).collect::<Vec<_>>());
            let mut last = count;
            for (distance, error) in FAR {
                let mut list = same.clone();
                list.extend(simplify(&flat, error));
                let seen = thin.iter().zip(&of_part);
                let seen = seen.filter(|(_, thick)| seen_until(**thick) > distance);
                list.extend(seen.map(|(t, _)| *t));
                if (list.len() as f32) < last as f32 * WORTH {
                    last = list.len();
                    far.push((distance, list));
                }
            }
        }
        let mut ends: Vec<i32> = far.iter().map(|f| detail_at(radius, f.0)).collect();
        ends.push(key.reach.map_or(2, |r| detail_at(radius, r as f32)));
        if ends.windows(2).any(|e| e[0] <= e[1]) {
            // Too small to be on the screen from so far.
            far.clear();
            ends = vec![2];
        }
        let mut mesh = Triangles::default();
        let first = [same, flat, thin].into_iter().flatten().collect();
        let levels = std::iter::once(first).chain(far.into_iter().map(|f| f.1));
        for (detail, list) in ends.into_iter().zip(levels) {
            for (material, t) in list {
                let key = (detail, materials[material].to_owned());
                mesh.triangles.entry(key).or_default().push(t);
            }
        }
        let f = &self.file;
        let own = |b: bool, s: String| if b { s } else { String::new() };
        let mut stem = f.name.clone();
        stem += &own(key.group != "static", format!("_{}", key.group));
        stem += &own(!key.layer.is_empty(), format!("_{}", key.layer));
        stem += &own(!key.solid, "_open".into());
        stem += &key.reach.map_or(String::new(), |r| format!("_r{r}"));
        stem += &own(
            !key.fields.is_empty(),
            format!("_f{}", &key_of(&key.fields)[..6]),
        );
        let [i, j] = key.square;
        let name = format!(
            "art/generated/{}/static/{stem}_static_{i}_{j}{suffix}.dae",
            f.name
        );
        let name: Arc<str> = name.into();
        let piece = Piece {
            shape: name.clone(),
            origin,
            triangles: count,
            solid: key.solid,
            group: key.group,
            fields: key.fields,
        };
        Ok((piece, mesh.into_shape(name, None)))
    }

    /// Looked at in [`read`] already.
    fn arrays_again<'a>(&'a self, m: &'a Mesh) -> Result<Arrays<'a>> {
        let data = self.data.as_ref();
        Ok(Arrays {
            p: m.p.slice(data)?,
            t: m.t.slice(data)?,
            uv: m.uv.as_ref().map(|v| v.slice(data)).transpose()?,
            n: m.n.as_ref().map(|v| v.slice(data)).transpose()?,
            up: m.up,
        })
    }

    fn model(&self, name: &str, m: &Model) -> Result<Shape> {
        let mut mesh = Triangles::default();
        for level in &m.levels {
            for part in &level.parts {
                let a = self.arrays_again(part)?;
                let list = (0..a.count()).filter_map(|i| a.triangle(i, Vec3::ZERO));
                let key = (level.pixels, part.material.clone());
                mesh.triangles.entry(key).or_default().extend(list);
            }
        }
        let points = |l: &Vec<Triangle>| l.iter().flatten().map(|v| Vec3::from(v.pos)).collect();
        let all: Vec<Vec3> = mesh
            .triangles
            .values()
            .flat_map(|l| -> Vec<Vec3> { points(l) })
            .collect();
        let (min, max) = bounds(all.into_iter());
        if m.simplify && m.levels.len() == 1 {
            far_versions(&mut mesh, (max - min).length() / 2.0);
        }
        let material = m.levels[0].parts[0].material.clone();
        let hull = match &m.collision {
            None => vec![],
            Some(Collision::Word(_)) => box_around(min, max),
            Some(Collision::Hulls(list)) => list
                .iter()
                .map(|h| self.hull(h))
                .collect::<Result<Vec<_>>>()?
                .concat(),
        };
        if !hull.is_empty() {
            mesh.triangles.insert((COLLISION_DETAIL, material), hull);
        }
        Ok(mesh.into_shape(name.into(), None))
    }
}

/// Down to 250 pixels the model itself, then versions that differ by about a pixel at the size where they begin.
fn far_versions(mesh: &mut Triangles, radius: f32) {
    let Some(old) = mesh.triangles.keys().map(|k| k.0).max() else {
        return;
    };
    let fine = std::mem::take(&mut mesh.triangles);
    let names: Vec<String> = fine.keys().map(|k| k.1.clone()).collect();
    let list: Vec<(usize, Triangle)> = fine
        .into_values()
        .enumerate()
        .flat_map(|(i, l)| l.into_iter().map(move |t| (i, t)))
        .collect();
    let mut levels = vec![(old, list)];
    for pixels in [250, 80] {
        let last = &levels[levels.len() - 1].1;
        if last.len() < 400 {
            break;
        }
        let less = simplify(&levels[0].1, radius / pixels as f32);
        if (less.len() as f32) < last.len() as f32 * WORTH {
            let end = levels.len() - 1;
            levels[end].0 = pixels;
            levels.push((old, less));
        }
    }
    for (detail, list) in levels {
        for (i, t) in list {
            let key = (detail, names[i].clone());
            mesh.triangles.entry(key).or_default().push(t);
        }
    }
}

fn box_around(min: Vec3, max: Vec3) -> Vec<Triangle> {
    let corner = |i: usize| {
        let pick = |bit: usize, a: f32, b: f32| if i & bit == 0 { a } else { b };
        Vec3::new(
            pick(1, min.x, max.x),
            pick(2, min.y, max.y),
            pick(4, min.z, max.z),
        )
    };
    let faces = [
        [0, 2, 3, 1],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 4, 6, 2],
        [1, 3, 7, 5],
    ];
    let triangles = faces
        .iter()
        .flat_map(|f| [[f[0], f[1], f[2]], [f[0], f[2], f[3]]]);
    triangles
        .map(|t| {
            let c = t.map(corner);
            let normal = pack_normal((c[1] - c[0]).cross(c[2] - c[0]).normalize_or(Vec3::Z));
            c.map(|p| Vertex {
                pos: p.into(),
                normal,
                uv: [0.0; 2],
            })
        })
        .collect()
}

fn is_turn(r: &[f64; 9]) -> bool {
    let row = |i: usize| glam::DVec3::from_slice(&r[i * 3..]);
    let (a, b, c) = (row(0), row(1), row(2));
    let near = |v: f64, to: f64| (v - to).abs() < 1e-3;
    near(a.length(), 1.0)
        && near(b.length(), 1.0)
        && near(a.dot(b), 0.0)
        && (a.cross(b) - c).length() < 1e-3
}

/// What decides which triangles share a shape.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PieceKey {
    group: String,
    layer: String,
    solid: bool,
    reach: Option<u32>,
    fields: String,
    size: usize,
    /// Corner of the square, counted in the smallest ones from the origin of the world.
    square: [i32; 2],
}

struct Share {
    mesh: usize,
    triangles: Vec<u32>,
}

struct Piece {
    shape: Arc<str>,
    origin: Vec3,
    triangles: usize,
    solid: bool,
    group: String,
    fields: String,
}

pub struct Made {
    shapes: HashMap<Arc<str>, Shape>,
    pieces: Vec<Piece>,
    empty: usize,
}

/// What a build does, or would do.
#[derive(Clone, Debug, Default)]
pub struct Assembled {
    /// Change number; 0 when only counted.
    pub rev: u64,
    pub name: String,
    pub added: BTreeMap<String, usize>,
    pub changed: usize,
    pub unchanged: usize,
    pub deleted: usize,
    /// Changed by somebody since the previous build of this scene, so left as they are.
    pub kept: Vec<String>,
    pub shapes: [usize; 3],
    pub new_materials: Vec<String>,
    /// Defined in the file too, but the project's own is used.
    pub known_materials: usize,
    pub new_files: usize,
    /// Group -> pieces, triangles close by, triangles from far away.
    pub groups: BTreeMap<String, [usize; 3]>,
    pub heaviest: Vec<(String, usize)>,
    pub empty: usize,
    pub cleared: Option<Cleared>,
    /// Changed files of the map.
    pub map_files: Vec<String>,
    pub min: Vec3,
    pub max: Vec3,
}

/// What gives way to a build.
#[derive(Clone, Debug, Default)]
pub struct Cleared {
    /// Merged pieces.
    pub cut: usize,
    /// Objects, with the pieces of which nothing is left.
    pub deleted: usize,
    pub changed: usize,
    pub lost: Vec<Lost>,
    /// What every `keep` saved.
    pub kept: BTreeMap<String, Kept>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Lost {
    /// Which call of which file.
    pub call: String,
    pub id: u64,
    /// Shape or kind.
    pub what: String,
    pub by: Arc<str>,
    pub why: Arc<str>,
    /// Its middle.
    pub at: [f32; 3],
    /// What a cut takes of it; empty when the object as a whole is deleted.
    pub parts: Vec<Taken>,
}

#[derive(Clone, Debug, Default)]
pub struct Kept {
    /// A triangle counts for every cut that would have taken it.
    pub triangles: usize,
    pub cut: BTreeSet<u64>,
    /// Not deleted.
    pub whole: BTreeSet<u64>,
}

pub struct ScenePlan {
    draft: Draft,
    copies: Vec<(PathBuf, String)>,
    /// What must still be the same when it is put in.
    objects: Vec<Arc<Object>>,
    shapes: Vec<(Arc<str>, Option<u64>)>,
    new_materials: Vec<String>,
    /// As they were, of those in the draft.
    files: Vec<(Arc<str>, Option<Arc<MapFile>>)>,
    report: Assembled,
}

impl ScenePlan {
    /// Puts changed files of the map in the same change.
    pub fn with_files(mut self, world: &World, edited: &Edited) -> Result<Self> {
        self.draft.files = edited.changes(&world.files)?;
        for (name, _) in &self.draft.files {
            self.files
                .push((name.clone(), world.files.get(name).cloned()));
            self.report.map_files.push(name.to_string());
        }
        Ok(self)
    }
}

#[derive(Deserialize)]
#[serde(tag = "tool", content = "arguments", rename_all = "lowercase")]
enum Step {
    Cut { area: CutArea },
    Edit { ops: Vec<Op> },
}

#[derive(Deserialize)]
struct Steps {
    /// Goes for the calls of all files.
    #[serde(default)]
    keep: Vec<Keep>,
    #[serde(default)]
    calls: Vec<Step>,
}

/// What gives way to a build.
pub struct Clearing(Vec<(String, Steps)>);

impl Clearing {
    pub fn read(files: &[PathBuf]) -> Result<Self> {
        let read = |p: &PathBuf| {
            let text = fs::read(p).with_context(|| format!("cannot read {}", p.display()))?;
            let steps: Steps =
                serde_json::from_slice(&text).with_context(|| format!("in {}", p.display()))?;
            Ok((p.display().to_string(), steps))
        };
        Ok(Self(files.iter().map(read).collect::<Result<_>>()?))
    }

    /// Makes the plan on a copy of the world where the room is made already, and gives one draft of both together.
    pub fn around(
        &self,
        world: &World,
        plan: impl FnOnce(&World) -> Result<ScenePlan>,
    ) -> Result<ScenePlan> {
        if self.0.is_empty() {
            return plan(world);
        }
        let mut trial = world.frozen();
        let mut room = Cleared::default();
        for (file, steps) in &self.0 {
            let cuts = steps.calls.iter().filter_map(|s| match s {
                Step::Cut { area } => Some(&area.keep),
                _ => None,
            });
            for k in steps.keep.iter().chain(cuts.flatten()) {
                k.check(world).with_context(|| format!("in {file}"))?;
                room.kept.entry(k.label()).or_default();
            }
        }
        let keep: Vec<Keep> = self.0.iter().flat_map(|f| f.1.keep.clone()).collect();
        for (file, steps) in &self.0 {
            for (i, step) in steps.calls.iter().enumerate() {
                let call = format!("call {} of {file}", i + 1);
                room.make(&mut trial, step, &keep, &call)
                    .with_context(|| call.clone())?;
            }
        }
        let changes = difference(&world.objects, &trial.objects);
        room.deleted = changes.iter().filter(|c| c.2.is_none()).count();
        let other = |c: &&Difference<u64, Object>| match (&c.1, &c.2) {
            (Some(old), Some(new)) => !same_place(old, new),
            (None, Some(_)) => true,
            _ => false,
        };
        room.changed = changes.iter().filter(other).count();
        let mut plan = plan(&trial)?;
        trial.commit("", "", std::mem::take(&mut plan.draft));
        plan.report.cleared = Some(room);

        let mut watched: BTreeMap<u64, Arc<Object>> = BTreeMap::new();
        for o in plan.objects.iter().filter_map(|o| world.objects.get(&o.id)) {
            watched.insert(o.id, o.clone());
        }
        for (id, before, after) in difference(&world.objects, &trial.objects) {
            watched.extend(before.map(|o| (id, o)));
            plan.draft.objects.push((id, after.map(|o| (*o).clone())));
        }
        plan.objects = watched.into_values().collect();
        for (name, _, after) in difference(&world.shapes, &trial.shapes) {
            plan.shapes.push((name.clone(), None));
            plan.draft.shapes.push((name, after.map(|s| again(&s))));
        }
        for (name, hash) in &mut plan.shapes {
            *hash = world.shapes.get(name).map(|s| s.hash);
        }
        for (name, _, after) in difference(&world.materials, &trial.materials) {
            plan.draft
                .materials
                .push((name, after.map(|m| (*m).clone())));
        }
        Ok(plan)
    }
}

impl Cleared {
    /// Does one step on the trial world, and notes what goes and what stays.
    fn make(&mut self, trial: &mut World, step: &Step, keep: &[Keep], call: &str) -> Result<()> {
        let lost = |world: &World, o: &Object, parts| Lost {
            call: call.to_owned(),
            id: o.id,
            what: o.shape.as_deref().unwrap_or(o.kind.as_str()).to_owned(),
            by: o.by.clone(),
            why: o.why.clone(),
            at: world.sphere(o).0.into(),
            parts,
        };
        match step {
            Step::Cut { area } => {
                let mut area = area.clone();
                area.keep.extend_from_slice(keep);
                let plan = plan_cut(trial, &area, "room", true, None)?;
                for s in &plan.spared {
                    let kept = self.kept.entry(area.keep[s.keep].label()).or_default();
                    kept.triangles += s.triangles;
                    kept.cut.insert(s.object);
                }
                self.lost
                    .extend(plan.takes().map(|(o, parts)| lost(trial, o, parts)));
                if !plan.is_empty() {
                    let done = plan.commit(trial, "", "")?.context("cut")?;
                    self.cut += done.pieces.len();
                }
            }
            Step::Edit { ops } => {
                let before = trial.frozen();
                let done = edit_but(trial, "", "", ops, keep)?;
                for (k, id) in done.spared {
                    let kept = self.kept.entry(keep[k].label()).or_default();
                    kept.whole.insert(id);
                }
                for (_, old, new) in difference(&before.objects, &trial.objects) {
                    if let (Some(o), None) = (old, new) {
                        self.lost.push(lost(&before, &o, vec![]));
                    }
                }
            }
        }
        Ok(())
    }
}

type Difference<K, V> = (K, Option<Arc<V>>, Option<Arc<V>>);

/// Every key with another value in `after`, or without one, in order.
fn difference<'a, K: Clone + Ord + 'a, V: 'a>(
    before: impl IntoIterator<Item = (&'a K, &'a Arc<V>)>,
    after: impl IntoIterator<Item = (&'a K, &'a Arc<V>)>,
) -> Vec<Difference<K, V>> {
    let mut both: BTreeMap<&K, [Option<&Arc<V>>; 2]> = BTreeMap::new();
    for (k, v) in before {
        both.entry(k).or_default()[0] = Some(v);
    }
    for (k, v) in after {
        both.entry(k).or_default()[1] = Some(v);
    }
    let same = |v: &[Option<&Arc<V>>; 2]| matches!(v, [Some(a), Some(b)] if Arc::ptr_eq(a, b));
    let other = both.into_iter().filter(|(_, v)| !same(v));
    other
        .map(|(k, [a, b])| (k.clone(), a.cloned(), b.cloned()))
        .collect()
}

/// The fields most copies of these shapes have in the project.
fn usual_fields(world: &World, shapes: &HashSet<&str>) -> HashMap<String, Map<String, Value>> {
    let mut counts: HashMap<&str, HashMap<String, usize>> = HashMap::new();
    for o in world.objects.values() {
        let Some(s) = o.shape.as_deref().filter(|s| shapes.contains(s)) else {
            continue;
        };
        let mut f = o.fields();
        for own in OWN_FIELDS {
            f.remove(own);
        }
        let text = Value::Object(f).to_string();
        *counts.entry(s).or_default().entry(text).or_default() += 1;
    }
    let most = |c: HashMap<String, usize>| {
        let best = c.into_iter().max_by(|a, b| (a.1, &b.0).cmp(&(b.1, &a.0)))?;
        serde_json::from_str(&best.0).ok()
    };
    counts
        .into_iter()
        .filter_map(|(s, c)| Some((s.to_owned(), most(c)?)))
        .collect()
}

fn hit_by(fields: &mut Map<String, Value>, hits: Hits) {
    let collision = match hits {
        Hits::Mesh => "mesh",
        Hits::Simple => "simple",
        Hits::None => "none",
    };
    fields.insert("collision".into(), collision.into());
}

fn same_place(a: &Object, b: &Object) -> bool {
    a.kind == b.kind
        && a.group == b.group
        && a.name == b.name
        && a.pos == b.pos
        && a.rot == b.rot
        && a.scale == b.scale
        && a.shape == b.shape
        && a.nodes == b.nodes
        && a.extra == b.extra
}

/// Decides what is new, what changes and what goes. `replace`: also what others changed since.
pub fn plan(
    world: &World,
    dir: &Path,
    scene: &Scene,
    made: &Made,
    replace: bool,
) -> Result<ScenePlan> {
    scene.missing(world)?;
    let f = &scene.file;
    let mut wrong = Mistakes::default();
    let why = reason(&f.name);
    let mut report = Assembled {
        name: f.name.clone(),
        empty: made.empty,
        ..Default::default()
    };
    let objects = objects(world, scene, made, &mut wrong)?;

    // What an earlier build put in the same groups, by key.
    let groups: HashSet<Arc<str>> = objects.iter().map(|(_, o)| o.group.clone()).collect();
    let mut earlier: HashMap<String, Arc<Object>> = HashMap::new();
    let mut kept: HashSet<String> = HashSet::new();
    let mut kept_shapes: HashSet<&Arc<str>> = HashSet::new();
    for o in world.objects.values().filter(|o| groups.contains(&o.group)) {
        let id = match o.field(KEY_FIELD) {
            Some(Value::String(id)) => id,
            _ => format!("object {}", o.id),
        };
        // Somebody made another model under a name of this file. A script with a model that the file only places says nothing.
        let own = o.shape.as_ref().filter(|s| made.shapes.contains_key(*s));
        let scripted = own.is_some() && world.shape_of(o).is_some_and(|s| s.script.is_some());
        if !replace && (*o.why != *why || scripted) {
            let what = o.shape.as_deref().unwrap_or(o.kind.as_str());
            report
                .kept
                .push(format!("{} {what} ({}: {})", o.id, o.by, o.why));
            kept.insert(id);
            kept_shapes.extend(&o.shape);
        } else {
            earlier.insert(id, o.clone());
        }
    }

    let mut names: HashSet<&str> = world
        .objects
        .values()
        .filter(|o| !o.name.is_empty() && !groups.contains(&o.group))
        .map(|o| o.name.as_str())
        .collect();
    let mut draft = Draft::default();
    let mut watched = vec![];
    let mut next = world.next_id;
    let mut points = vec![];
    let mut now_used: HashSet<Arc<str>> = HashSet::new();
    for (id, o) in &objects {
        if !o.name.is_empty() && !names.insert(&o.name) {
            wrong.add(format!("the name {} is taken", o.name));
        }
        if kept.contains(id) {
            continue;
        }
        now_used.extend(o.shape.clone());
        points.push(o.position());
        match earlier.remove(id) {
            Some(old) if same_place(&old, o) => {
                report.unchanged += 1;
                watched.push(old);
            }
            Some(old) => {
                report.changed += 1;
                draft.objects.push((old.id, Some(o.clone())));
                watched.push(old);
            }
            None => {
                next += 1;
                *report.added.entry(o.kind.to_string()).or_default() += 1;
                draft.objects.push((next, Some(o.clone())));
            }
        }
    }
    (report.min, report.max) = bounds(points.into_iter());
    report.deleted = earlier.len();
    let mut left_over: BTreeSet<Arc<str>> = BTreeSet::new();
    for o in earlier.into_values() {
        draft.objects.push((o.id, None));
        left_over.extend(o.shape.clone());
        watched.push(o);
    }
    draft.objects.sort_unstable_by_key(|o| o.0);
    watched.sort_unstable_by_key(|o| o.id);

    // Who else stands on a shape, now and afterwards.
    let ours: HashSet<u64> = watched.iter().map(|o| o.id).collect();
    let mut foreign: HashSet<&Arc<str>> = HashSet::new();
    for o in world.objects.values().filter(|o| !ours.contains(&o.id)) {
        if let Some(s) = &o.shape {
            if *o.why != *why {
                foreign.insert(s);
            }
            now_used.insert(s.clone());
        }
    }
    let mut shapes = vec![];
    let mut order: Vec<&Arc<str>> = made.shapes.keys().collect();
    order.sort_unstable();
    for name in order {
        let new = &made.shapes[name];
        if kept_shapes.contains(name) {
            continue;
        }
        match world.shapes.get(name) {
            Some(old) if old.same_content(new) => {
                report.shapes[2] += 1;
                shapes.push((name.clone(), Some(old.hash)));
            }
            Some(_) if foreign.contains(name) => {
                wrong.add(format!(
                    "shape {name} exists, looks different and is in use elsewhere"
                ));
            }
            old => {
                report.shapes[old.is_some() as usize] += 1;
                shapes.push((name.clone(), old.map(|s| s.hash)));
                draft.shapes.push((name.clone(), Some(again(new))));
            }
        }
    }
    let own_folder = format!("art/generated/{}/", f.name);
    for name in left_over {
        if name.starts_with(&own_folder) && !now_used.contains(&name) {
            shapes.push((name.clone(), world.shapes.get(&name).map(|s| s.hash)));
            draft.shapes.push((name, None));
        }
    }
    for name in &now_used {
        if !made.shapes.contains_key(name)
            && objects.iter().any(|o| o.1.shape.as_ref() == Some(name))
        {
            shapes.push((name.clone(), world.shapes.get(name).map(|s| s.hash)));
        }
    }

    for p in &made.pieces {
        let g = report.groups.entry(p.group.clone()).or_default();
        let shape = &made.shapes[&p.shape];
        g[0] += 1;
        g[1] += p.triangles;
        let last = shape.parts.iter().map(|p| p.detail).min();
        let far = shape.parts.iter().filter(|q| Some(q.detail) == last);
        g[2] += far.map(|q| q.index_count as usize / 3).sum::<usize>();
        report.heaviest.push((p.shape.to_string(), p.triangles));
    }
    report.heaviest.sort_by_key(|p| std::cmp::Reverse(p.1));
    report.heaviest.truncate(5);

    let mut new_materials = vec![];
    for (name, m) in &f.materials {
        if world.materials.contains_key(name.as_str()) {
            report.known_materials += 1;
            continue;
        }
        let fields = m.as_object().cloned().unwrap_or_default();
        match Material::parse(name, m) {
            Ok(m) => draft.materials.push((name.as_str().into(), Some(m))),
            Err(e) => wrong.add(format!("material {name}: {e:#}")),
        }
        if let Err(e) = check_material(name, &fields) {
            wrong.add(e);
        }
        new_materials.push(name.clone());
    }
    let mut copies = vec![];
    for (to, from) in &f.textures {
        let there = dir.join("level").join(to);
        match there.is_file() {
            true if same_file(from, &there)? => {}
            true => wrong.add(format!(
                "texture {to}: the project has another picture there"
            )),
            false => copies.push((from.clone(), to.clone())),
        }
    }
    report.new_files = copies.len();
    report.new_materials = new_materials.clone();
    wrong.check()?;
    Ok(ScenePlan {
        draft,
        copies,
        objects: watched,
        shapes,
        new_materials,
        files: vec![],
        report,
    })
}

/// Another handle on geometry that is on disk; the plan may be made more than once.
fn again(s: &Shape) -> Shape {
    s.moved(s.geometry.again())
}

fn reason(name: &str) -> String {
    format!("build of {name}")
}

/// All objects of the scene with their keys, which are the same in every build of it.
fn objects(
    world: &World,
    scene: &Scene,
    made: &Made,
    wrong: &mut Mistakes,
) -> Result<Vec<(String, Object)>> {
    let f = &scene.file;
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut identify = |group: &str, what: &str| {
        let key = format!("build/{}/{group}/{what}", f.name);
        let nth = seen.entry(key.clone()).or_default();
        *nth += 1;
        key_of(&format!("{key}/{nth}"))
    };
    let object =
        |kind: Kind, group: &str, pos: [f64; 3], id: &str, mut fields: Map<String, Value>| {
            fields.insert(KEY_FIELD.into(), id.into());
            Object {
                id: 0,
                kind,
                group: format!("{}_{group}", f.name).into(),
                name: String::new(),
                pos,
                rot: None,
                scale: None,
                shape: None,
                nodes: vec![],
                extra: Value::Object(fields).to_string(),
                tile: None,
                rev: 0,
                by: "".into(),
                why: "".into(),
                at: 0,
            }
        };
    let model = || {
        let mut m = Map::new();
        hit_by(&mut m, Hits::Mesh);
        m
    };
    let mut out = vec![];
    for p in &made.pieces {
        let mut fields = model();
        if !p.solid {
            hit_by(&mut fields, Hits::None);
        }
        if !p.fields.is_empty() {
            fields.extend(serde_json::from_str::<Map<String, Value>>(&p.fields)?);
        }
        let id = identify(&p.group, &p.shape);
        let pos = p.origin.as_dvec3().to_array();
        let mut o = object(Kind::Model, &p.group, pos, &id, fields);
        o.shape = Some(p.shape.clone());
        out.push((id, o));
    }
    let wanted: HashSet<&str> = f
        .objects
        .iter()
        .filter_map(|o| o.shape.as_deref())
        .collect();
    let usual = usual_fields(world, &wanted);
    for (i, p) in f.objects.iter().enumerate() {
        let group = p.group.as_deref().unwrap_or("props");
        // As earlier builds called it, so that this one finds what they made.
        let class = p.kind.map(|k| if k == Kind::Sign { k.as_str() } else { old::class_of(k) });
        let what = p.shape.as_deref().or(class).unwrap_or("");
        let mut fields = match &p.shape {
            Some(s) => usual.get(s).cloned().unwrap_or_else(|| {
                let mut m = model();
                if f.shapes.get(s).is_some_and(|m| m.collision.is_some()) {
                    hit_by(&mut m, Hits::Simple);
                }
                m
            }),
            None => Map::new(),
        };
        if let (Some(hits), Some(s)) = (p.collision, &p.shape) {
            let shape = made.shapes.get(s.as_str());
            let shape = shape.or_else(|| world.shapes.get(s.as_str()).map(|s| &**s));
            let simple = |s: &Shape| s.parts.iter().any(|p| p.detail == COLLISION_DETAIL);
            if matches!(hits, Hits::Simple) && !shape.is_some_and(simple) {
                wrong.add(format!("object {i}: {s} has no simple collision shape"));
            }
            hit_by(&mut fields, hits);
        }
        for (k, v) in &p.fields {
            match v {
                Value::Null => fields.remove(k),
                v => fields.insert(k.clone(), v.clone()),
            };
        }
        let key = match &p.name {
            Some(n) => n.clone(),
            None => format!("{what}/{:.2}/{:.2}/{:.2}", p.pos[0], p.pos[1], p.pos[2]),
        };
        let id = identify(group, &key);
        let kind = p.kind.unwrap_or(Kind::Model);
        let mut o = object(kind, group, p.pos, &id, fields);
        o.name = p.name.clone().unwrap_or_default();
        o.scale = p.scale.filter(|s| *s != [1.0; 3]);
        match (p.rot, p.yaw) {
            // The file has rows, objects have the axes one after another.
            (Some(r), _) => {
                o.rot = Some([r[0], r[3], r[6], r[1], r[4], r[7], r[2], r[5], r[8]]);
            }
            (None, Some(yaw)) => o.set_yaw(yaw),
            _ => {}
        }
        o.shape = p.shape.as_deref().map(|s| {
            let own = made.shapes.get_key_value(s).map(|s| s.0.clone());
            own.unwrap_or_else(|| s.into())
        });
        out.push((id, o));
    }
    for (i, r) in f.roads.iter().enumerate() {
        let mut fields: Map<String, Value> = serde_json::from_str(ROAD)?;
        fields.extend(r.fields.clone());
        let group = r.group.as_deref().unwrap_or("ai_roads");
        let name = r.name.clone();
        let name = name.unwrap_or_else(|| format!("{}_road_{i}", f.name));
        let id = identify(group, &name);
        let n = r.nodes[0];
        let mut o = object(Kind::Road, group, [n[0], n[1], n[2]], &id, fields);
        o.name = name;
        o.nodes = r.nodes.clone();
        out.push((id, o));
    }
    for (_, o) in &out {
        if let Err(e) = check_object(place_of(o), o.kind, &o.name, &o.fields()) {
            wrong.add(format!("{} {}: {e}", o.shape.as_deref().unwrap_or(o.kind.as_str()), o.name));
        }
    }
    Ok(out)
}

/// The fields of a road of which nothing more is said.
pub const ROAD: &str = r#"{"drivability":0.7}"#;

fn same_file(a: &Path, b: &Path) -> Result<bool> {
    let read = |p: &Path| fs::read(p).with_context(|| format!("cannot read {}", p.display()));
    Ok(fs::metadata(a)?.len() == fs::metadata(b)?.len() && read(a)? == read(b)?)
}

impl ScenePlan {
    pub fn count(self) -> Assembled {
        self.report
    }

    /// Puts the new pictures in the folder `dir` of the project.
    pub fn copy_files(&self, dir: &Path) -> Result<()> {
        self.copies.par_iter().try_for_each(|(from, to)| {
            let to = dir.join("level").join(to);
            fs::create_dir_all(to.parent().context("no folder")?)?;
            fs::copy(from, &to).with_context(|| format!("cannot copy {}", from.display()))?;
            Ok(())
        })
    }

    pub fn why(&self) -> String {
        reason(&self.report.name)
    }

    /// None, changing nothing, when somebody changed what the plan counts on; then make a new plan.
    pub fn commit(mut self, world: &mut World, by: &str, why: &str) -> Result<Option<Assembled>> {
        let still = self
            .objects
            .iter()
            .all(|o| world.objects.get(&o.id) == Some(o))
            && self
                .shapes
                .iter()
                .all(|(k, hash)| world.shapes.get(k).map(|s| s.hash) == *hash)
            && self
                .new_materials
                .iter()
                .all(|m| !world.materials.contains_key(m.as_str()))
            && self
                .files
                .iter()
                .all(|(k, was)| world.files.get(k) == was.as_ref());
        if !still {
            return Ok(None);
        }
        // Others may have added objects since; the new ones here still need their numbers.
        for (id, _) in &mut self.draft.objects {
            if self.objects.binary_search_by_key(id, |o| o.id).is_err() {
                *id = world.new_id();
            }
        }
        let rev = world.change(by, why, self.draft)?.rev;
        Ok(Some(Assembled { rev, ..self.report }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit;
    use serde_json::json;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("agentic-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(dir.join("level")).unwrap();
            Self(dir)
        }

        fn scene(&self, v: &Value) -> Result<Scene> {
            let path = self.0.join("scene.json");
            fs::write(&path, v.to_string()).unwrap();
            read(&path)
        }

        fn build(&self, world: &mut World, v: &Value, replace: bool) -> Result<Assembled> {
            let scene = self.scene(v)?;
            scene.missing(world)?;
            let made = scene.shapes(&self.0, &|_| {})?;
            let plan = plan(&world.frozen(), &self.0, &scene, &made, replace)?;
            Ok(plan.commit(world, "a", "build of tile").unwrap().unwrap())
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn world() -> World {
        let mut w = World::default();
        let m = Material::parse("stone", &json!({})).unwrap();
        let draft = Draft {
            materials: vec![("stone".into(), Some(m))],
            ..Default::default()
        };
        w.commit("import", "", draft);
        w
    }

    /// Floor of `side` x `side` squares of ten metres.
    fn floor(side: usize, material: &str) -> Value {
        let mut p = vec![];
        for i in 0..=side {
            for j in 0..=side {
                p.extend([i * 10, j * 10, 1]);
            }
        }
        let mut t = vec![];
        for i in 0..side {
            for j in 0..side {
                let at = |a, b| (i + a) * (side + 1) + j + b;
                t.extend([at(0, 0), at(1, 0), at(1, 1), at(0, 0), at(1, 1), at(0, 1)]);
            }
        }
        json!({"name": "floor", "material": material, "p": p, "t": t, "up": true, "far": "flat"})
    }

    fn file(meshes: Vec<Value>) -> Value {
        json!({
            "format": FORMAT, "name": "tile", "meshes": meshes,
            "shapes": {"art/generated/tile/post.dae": {"collision": "box", "levels": [{"pixels": 2, "parts": [
                {"material": "stone", "p": [0, 0, 0, 1, 0, 0, 0, 0, 3], "t": [0, 1, 2]}]}]}},
            "objects": [
                {"shape": "art/generated/tile/post.dae", "pos": [5, 5, 1], "rot": [0, -1, 0, 1, 0, 0, 0, 0, 1]},
                {"kind": "spot_light", "name": "tile_light", "pos": [5, 5, 4], "rot": [1, 0, 0, 0, 0, 1, 0, -1, 0], "fields": {"range": 9}, "group": "lights"}],
            "roads": [{"nodes": [[0, 0, 1, 4], [50, 0, 1, 4]], "fields": {"one_way": true}}]
        })
    }

    #[test]
    fn a_scene_comes_in_as_one_change_and_goes_with_undo() {
        let t = Temp::new("build-undo");
        let mut w = world();
        let done = t
            .build(&mut w, &file(vec![floor(20, "stone")]), false)
            .unwrap();
        assert_eq!(done.added.values().sum::<usize>(), 4);
        assert_eq!(done.shapes, [2, 0, 0]);
        let floor = &w.shapes["art/generated/tile/static/tile_static_0_0_wide.dae"];
        assert_eq!(floor.triangles(), 800);
        let far = floor.parts.iter().map(|p| p.index_count / 3).min().unwrap();
        assert!(far < 200, "{far}");
        let post = w
            .objects
            .values()
            .find(|o| &*o.group == "tile_props")
            .unwrap();
        // Its x axis points north.
        assert_eq!(&post.rot.unwrap()[..3], [0.0, 1.0, 0.0]);
        assert!(post.extra.contains("simple"));
        let light = w.objects.values().find_map(|o| crate::lights::of(o)).unwrap();
        assert_eq!(light.beam.unwrap().to, Vec3::NEG_Z, "as docs/build-file.md says");
        let top = w.shapes["art/generated/tile/post.dae"]
            .parts
            .iter()
            .map(|p| p.detail);
        assert_eq!(top.collect::<Vec<_>>(), [2, COLLISION_DETAIL]);
        w.undo(done.rev, "a").unwrap();
        assert!(w.objects.is_empty() && w.shapes.is_empty() && w.materials.len() == 1);
    }

    #[test]
    fn signs_come_in_with_a_design_that_is_known() {
        use crate::signs::tests::{learn, state};
        let t = Temp::new("build-signs");
        let mut w = world();
        learn(&mut w, vec![state("street-name", 1, "#1a3c8c")]);
        let mut all = file(vec![]);
        let sign = |fields: Value| json!([{"kind": "sign", "pos": [5, 5, 1], "yaw": 180, "fields": fields}]);
        for (wrong, why) in [
            (json!({"design": "street"}), "no design"),
            (json!({"design": "street-name", "values": {"name": "A"}}), "It takes street"),
            (json!({}), "needs a `design`"),
        ] {
            all["objects"] = sign(wrong);
            let e = t.build(&mut w, &all, false).err().unwrap();
            assert!(format!("{e:#}").contains(why), "{e:#}");
        }
        all["objects"] = sign(json!({"design": "street-name", "values": {"street": "Herestraat"}}));
        t.build(&mut w, &all, false).unwrap();
        let made = w.objects.values().find(|o| o.kind == Kind::Sign).unwrap();
        assert!(w.model_of(made).is_some() && made.facing().distance(-Vec3::Y) < 1e-5);
        let again = t.build(&mut w, &all, false).unwrap();
        assert_eq!((again.changed, again.deleted), (0, 0));
    }

    #[test]
    fn a_second_build_only_touches_what_differs_and_spares_the_work_of_others() {
        let t = Temp::new("build-again");
        let mut w = world();
        t.build(&mut w, &file(vec![floor(20, "stone")]), false)
            .unwrap();
        let again = t
            .build(&mut w, &file(vec![floor(20, "stone")]), false)
            .unwrap();
        assert_eq!((again.unchanged, again.changed, again.deleted), (4, 0, 0));
        assert_eq!(again.shapes, [0, 0, 2]);

        let post = w
            .objects
            .values()
            .find(|o| o.shape.as_deref() == Some("art/generated/tile/post.dae"));
        let post = post.unwrap().id;
        let op = serde_json::from_value(
            json!({"do": "set", "which": {"ids": [post]}, "shift": [1, 0, 0]}),
        );
        edit::edit(&mut w, "b", "move the post", &[op.unwrap()]).unwrap();
        let mut smaller = file(vec![floor(10, "stone")]);
        smaller["roads"] = json!([{"name": "other", "nodes": [[0, 0, 1, 4], [50, 0, 1, 4]]}]);
        let third = t.build(&mut w, &smaller, false).unwrap();
        assert_eq!(
            (third.kept.len(), third.shapes[1], third.deleted),
            (1, 1, 1)
        );
        assert_eq!(w.objects[&post].pos[0], 6.0);
        assert_eq!(w.objects.len(), 4);
        t.build(&mut w, &smaller, true).unwrap();
        assert_eq!(w.objects[&post].pos[0], 5.0);
    }

    #[test]
    fn a_script_only_counts_as_work_of_others_under_a_name_of_the_file() {
        let t = Temp::new("build-script");
        let mut w = world();
        let scripted = |w: &mut World, name: &str| {
            let script = "mat('stone') quad({0,0,0},{1,0,0},{1,0,2},{0,0,2})";
            let own = json!({});
            let made =
                crate::build::run_script(name.into(), script, &own, Vec3::ZERO, None, &|_| true);
            let draft = Draft {
                shapes: vec![(name.into(), Some(made.unwrap()))],
                ..Default::default()
            };
            w.commit("b", "a better one", draft);
        };
        scripted(&mut w, "lamp");
        let mut f = file(vec![]);
        f["objects"][1] = json!({"shape": "lamp", "pos": [9, 9, 1]});
        t.build(&mut w, &f, false).unwrap();
        let again = t.build(&mut w, &f, false).unwrap();
        assert_eq!((again.kept.len(), again.unchanged), (0, 3));
        scripted(&mut w, "art/generated/tile/post.dae");
        let third = t.build(&mut w, &f, false).unwrap();
        assert_eq!((third.kept.len(), third.unchanged), (1, 2));
    }

    #[test]
    fn making_room_and_building_are_one_change() {
        let t = Temp::new("build-room");
        let mut w = world();
        let mut old = file(vec![floor(20, "stone")]);
        old["name"] = "old".into();
        old["meshes"][0]["far"] = "same".into();
        old["shapes"] = json!({});
        old["objects"] = json!([{"kind": "spot_light", "pos": [5, 5, 4]}]);
        let light = t.build(&mut w, &old, false).unwrap().rev;
        let light = w
            .objects
            .values()
            .find(|o| o.rev == light && o.kind == Kind::SpotLight);
        let light = light.unwrap().id;
        let square = json!([[3, 3], [47, 3], [47, 47], [3, 47]]);
        let steps = t.0.join("room.json");
        let calls = json!({"calls": [
            {"tool": "cut", "arguments": {"why": "", "area": {"polygon": square, "exact": true}}},
            {"tool": "edit", "arguments": {"ops": [{"do": "delete", "which": {"ids": [light]}}]}}]});
        fs::write(&steps, calls.to_string()).unwrap();
        let before = (w.objects.len(), w.rev);
        let scene = t.scene(&file(vec![floor(2, "stone")])).unwrap();
        let made = scene.shapes(&t.0, &|_| {}).unwrap();
        let room = Clearing::read(&[steps]).unwrap();
        let plan = room
            .around(&w.frozen(), |w| plan(w, &t.0, &scene, &made, false))
            .unwrap();
        let done = plan.commit(&mut w, "a", "build of tile").unwrap().unwrap();
        let room = done.cleared.unwrap();
        assert_eq!(done.rev, before.1 + 1);
        assert_eq!([room.cut, room.deleted, room.changed], [1, 1, 0]);
        assert!(!w.objects.contains_key(&light));
        let rest = &w.shapes["art/generated/old/static/old_static_0_0_wide.dae"];
        let area: f32 = rest
            .finest_parts()
            .flat_map(|p| (0..p.index_count / 3).map(move |i| (p, i)))
            .map(|(p, i)| rest.triangle(p, i))
            .map(|c| (c[1] - c[0]).cross(c[2] - c[0]).length() / 2.0)
            .sum();
        assert!((area - (200.0 * 200.0 - 44.0 * 44.0)).abs() < 0.5, "{area}");
        w.undo(done.rev, "a").unwrap();
        assert_eq!(w.objects.len(), before.0);
        assert_eq!(
            w.shapes["art/generated/old/static/old_static_0_0_wide.dae"].triangles(),
            800
        );
    }

    #[test]
    fn what_must_stay_survives_the_clearing_and_the_rest_is_listed() {
        let t = Temp::new("build-keep");
        let mut w = world();
        let glass = Material::parse("tower_glass", &json!({})).unwrap();
        let materials = vec![("tower_glass".into(), Some(glass))];
        let draft = Draft {
            materials,
            ..Default::default()
        };
        w.commit("import", "", draft);
        // Paving and a glass roof in one merged piece, from 0 to 100 m.
        let mut old = file(vec![floor(10, "stone"), floor(10, "tower_glass")]);
        old["name"] = "old".into();
        old["meshes"][0]["far"] = "same".into();
        old["meshes"][1]["far"] = "same".into();
        old["shapes"] = json!({});
        old["objects"] = json!([
            {"kind": "spot_light", "name": "in", "pos": [30, 30, 4]},
            {"kind": "spot_light", "name": "out", "pos": [10, 10, 4]}]);
        t.build(&mut w, &old, false).unwrap();
        let id = |w: &World, name: &str| w.objects.values().find(|o| o.name == name).unwrap().id;
        let piece = "art/generated/old/static/old_static_0_0_wide.dae";
        let ground = w.objects.values();
        let ground = ground.filter(|o| o.shape.as_deref() == Some(piece));
        let ground = ground.map(|o| o.id).next().unwrap();
        let square = json!([[5, 5], [95, 5], [95, 95], [5, 95]]);
        let part = json!([[25, 25], [45, 25], [45, 200], [25, 200]]);
        let lights = [id(&w, "in"), id(&w, "out")];
        let steps = |keep: Value, ids: &[u64]| {
            let path = t.0.join("keep.json");
            let calls = json!({"keep": keep, "calls": [
                {"tool": "cut", "arguments": {"area": {"polygon": square, "exact": true}}},
                {"tool": "edit", "arguments": {"ops": [{"do": "delete", "which": {"ids": ids}}]}}]});
            fs::write(&path, calls.to_string()).unwrap();
            Clearing::read(&[path])
        };
        let scene = t.scene(&file(vec![floor(1, "stone")])).unwrap();
        let made = scene.shapes(&t.0, &|_| {}).unwrap();
        let build = |w: &World, room: Clearing| {
            room.around(&w.frozen(), |w| plan(w, &t.0, &scene, &made, false))
        };
        let area = |w: &World, material: &str| -> f32 {
            let s = &w.shapes[piece];
            let parts = s.finest_parts().filter(|p| p.material == material);
            parts
                .flat_map(|p| (0..p.index_count / 3).map(move |i| s.triangle(p, i)))
                .map(|c| (c[1] - c[0]).cross(c[2] - c[0]).length() / 2.0)
                .sum()
        };
        let keep = json!([
            {"why": "tower", "materials": ["tower_*"], "polygon": part},
            {"why": "lamps", "polygon": part},
            {"why": "elsewhere", "materials": ["stone"], "polygon": [[500, 0], [501, 0], [501, 1]]}]);
        // The lamps' outline would save the paving too; here only the glass is asked for.
        let glass_only = json!([keep[0], {"why": "lamps", "ids": [lights[0]]}, keep[2]]);
        let plan = build(&w, steps(glass_only, &lights).unwrap()).unwrap();
        let room = plan.report.cleared.clone().unwrap();
        assert_eq!([room.cut, room.deleted], [1, 1]);
        assert!(room.kept["tower"].triangles > 0 && room.kept["tower"].cut.contains(&ground));
        assert_eq!(room.kept["lamps"].whole, BTreeSet::from([lights[0]]));
        assert!(room.kept["elsewhere"].cut.is_empty() && room.kept["elsewhere"].whole.is_empty());
        let taken = |m: &str| -> f32 {
            let parts = room.lost.iter().flat_map(|l| &l.parts);
            parts.filter(|p| p.material == m).map(|p| p.m2).sum()
        };
        assert!((taken("stone") - 8100.0).abs() < 1.0);
        assert!((taken("tower_glass") - (8100.0 - 1400.0)).abs() < 1.0);
        let gone: Vec<u64> = room.lost.iter().map(|l| l.id).collect();
        assert_eq!(gone, [ground, lights[1]]);
        assert!(area(&w, "stone") > 9999.0, "a plan changes nothing");
        let rev = plan
            .commit(&mut w, "a", "build of tile")
            .unwrap()
            .unwrap()
            .rev;
        assert!((area(&w, "stone") - 1900.0).abs() < 1.0);
        assert!((area(&w, "tower_glass") - 3300.0).abs() < 1.0);
        assert!(w.objects.contains_key(&lights[0]) && !w.objects.contains_key(&lights[1]));
        w.undo(rev, "a").unwrap();

        // By place alone everything there stays, and a merged piece is not deleted as a whole.
        let plan = build(&w, steps(keep, &[ground, lights[0]]).unwrap()).unwrap();
        let room = plan.report.cleared.clone().unwrap();
        assert_eq!(room.kept["tower"].whole, BTreeSet::from([ground]));
        assert_eq!(
            room.kept["lamps"].whole,
            BTreeSet::from([ground, lights[0]])
        );
        plan.commit(&mut w, "a", "build of tile").unwrap().unwrap();
        assert!((area(&w, "stone") - 3300.0).abs() < 1.0);

        for wrong in [
            json!([{"why": "nothing said"}]),
            json!([{"materials": ["towr_*"]}]),
            json!([{"ids": [999_999]}]),
            json!([{"polygon": [[0, 0], [1, 1]]}]),
        ] {
            assert!(build(&w, steps(wrong, &lights).unwrap()).is_err());
        }
        assert!(steps(json!([{"material": "stone"}]), &lights).is_err());
    }

    #[test]
    fn a_file_of_before_builds_the_same() {
        let t = Temp::new("build-before");
        let mut w = world();
        let water = json!({"pos": [0, 0, 0], "scale": [4, 4, 1], "group": "water"});
        let mut new = file(vec![floor(20, "stone")]);
        new["materials"] = json!({"wet": {"color": [0.5, 0.5, 0.5, 1.0], "roughness": 0.25}});
        let mut thing = water.clone();
        (thing["kind"], thing["fields"]) = ("water".into(), json!({"color": [1.0, 0.0, 0.0], "waves": 0.5}));
        new["objects"].as_array_mut().unwrap().push(thing);
        t.build(&mut w, &new, false).unwrap();

        let mut old = new.clone();
        old["format"] = BEFORE.into();
        old["materials"] = json!({"wet": {"class": "Material", "Stages": [{"baseColorFactor": [0.5, 0.5, 0.5, 1.0], "roughnessFactor": 0.25}]}});
        old["roads"][0]["fields"] = json!({"oneWay": true});
        for (i, class, fields) in [
            (1, "SpotLight", json!({"range": 9})),
            (2, "WaterBlock", json!({"baseColor": "255 0 0 255", "overallWaveMagnitude": 0.5, "gridSize": 5})),
        ] {
            let o = old["objects"][i].as_object_mut().unwrap();
            o.remove("kind");
            o.insert("class".into(), class.into());
            o.insert("fields".into(), fields);
        }
        let again = t.build(&mut w, &old, false).unwrap();
        assert_eq!((again.unchanged, again.changed, again.deleted, again.added.len()), (5, 0, 0, 0));
        assert_eq!(again.shapes, [0, 0, 2]);

        let with = |value: Value| {
            let mut wrong = old.clone();
            wrong["objects"][2]["fields"] = value;
            format!("{:#}", t.scene(&wrong).err().unwrap())
        };
        assert!(with(json!({"swell": 3})).contains("swell"));
        assert!(with(json!({"baseColor": null})).contains("null"));
        old["objects"][2]["kind"] = "water".into();
        assert!(t.scene(&old).is_err(), "names of both formats");
    }

    #[test]
    fn a_wrong_file_says_everything_at_once() {
        let t = Temp::new("build-wrong");
        let mut w = world();
        let mut v = file(vec![floor(2, "glass"), floor(2, "gold")]);
        v["objects"][0]["shape"] = "art/none.dae".into();
        let e = format!("{:#}", t.build(&mut w, &v, false).err().unwrap());
        assert!(
            ["glass", "gold", "art/none.dae"]
                .iter()
                .all(|m| e.contains(m)),
            "{e}"
        );
        let mut v = file(vec![floor(2, "stone")]);
        v["meshes"][0]["t"][0] = 99.into();
        assert!(t.scene(&v).is_err());
        let mut v = file(vec![floor(2, "stone")]);
        v["meshes"][0]["p"] = json!({"at": 0, "n": 27});
        assert!(t.scene(&v).is_err(), "there is no data file");
    }

    #[test]
    fn many_triangles_are_divided_and_none_gets_lost() {
        let t = Temp::new("build-cells");
        let mut w = world();
        let done = t
            .build(
                &mut w,
                &file(vec![floor(120, "stone"), floor(120, "stone")]),
                false,
            )
            .unwrap();
        let pieces: Vec<_> = w
            .shapes
            .values()
            .filter(|s| s.name.contains("_static_"))
            .collect();
        assert!(pieces.len() > 4);
        let total: u32 = pieces.iter().map(|s| s.triangles()).sum();
        assert_eq!((total, done.groups["static"][1]), (57_600, 57_600));
    }
}
