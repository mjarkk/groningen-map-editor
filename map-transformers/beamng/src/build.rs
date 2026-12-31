//! Makes all files of the level that hold geometry, square by square. What came from the same input is not made again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use glam::{DVec3, Vec3};
use rayon::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::cdae::{Level, Model, Surface, Vertex};
use crate::far::{self, Far};
use crate::looks::Looks;
use crate::pixels::{self, Kind};
use crate::seen::{Original, Views};
use crate::split::{Bounds, CELL, Cell, Placed, Soup, Split, What, corner, placed, tint};
use crate::store::{COLLISION, Map, Mesh};
use crate::util::hash;
use crate::{mesh, near, solid, split, trees};

pub const FOLDER: &str = "art/map";
/// Names all files of the level, in the folder with what is remembered.
const LIST: &str = "files.json";
/// Squares on a side of a large one.
pub const GROUP: i32 = 4;
/// Bytes of geometry that are unpacked at once.
const ROOM: usize = 4_000_000_000;

/// The code that makes a file is part of what it is made from.
macro_rules! code {
    ($($f:literal),*) => { concat!($(include_str!($f)),*) };
}
const NEAR: &str = code!("near.rs", "mesh.rs", "cdae.rs", "split.rs");
const FAR: &str = code!("far.rs", "seen.rs", "looks.rs", "pixels.rs", "rays.rs", "mesh.rs", "cdae.rs", "split.rs");
const SOLID: &str = code!("solid.rs", "rays.rs", "mesh.rs", "cdae.rs", "split.rs");
const PROP: &str = code!("trees.rs", "cdae.rs", "pixels.rs", "looks.rs", "build.rs");

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Piece {
    pub file: String,
    pub tint: String,
    pub low: [f32; 3],
    pub high: [f32; 3],
    pub slots: u32,
    pub triangles: u32,
}

/// A far view: its material has the name of the model without its ending.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub name: String,
    pub glow: bool,
    pub triangles: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Solid {
    pub file: String,
    pub triangles: u32,
    /// A point on top of it, from its corner.
    pub probe: Option<[f32; 3]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Prop {
    pub file: String,
    pub slots: u32,
    pub triangles: u32,
    /// Below this many pixels nothing of it is drawn.
    pub least: i32,
    /// Its coarsest level is boards with the shared picture.
    pub board: bool,
}

/// All trees of a square as boards, in one model.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Forest {
    pub file: String,
    pub triangles: u32,
}

/// Which files a thing consists of.
trait Files {
    fn files(&self) -> Vec<String>;
}

impl Files for Vec<Piece> {
    fn files(&self) -> Vec<String> {
        self.iter().map(|p| p.file.clone()).collect()
    }
}

impl View {
    pub fn colour(&self) -> String {
        format!("{}.color.dds", self.name)
    }
    pub fn rough(&self) -> String {
        format!("{}_r.data.dds", self.name)
    }
    pub fn glow(&self) -> String {
        format!("{}_g.color.dds", self.name)
    }
    pub fn model(&self) -> String {
        format!("{}.cdae", self.name)
    }
    pub fn material(&self) -> String {
        format!("grn_far_{}", self.name.rsplit('/').next().unwrap_or(""))
    }
}

impl Files for Option<View> {
    fn files(&self) -> Vec<String> {
        let own = self.iter().flat_map(|v| {
            let glow = v.glow.then(|| v.glow());
            [v.model(), v.colour(), v.rough()].into_iter().chain(glow)
        });
        own.collect()
    }
}

impl Files for Option<Solid> {
    fn files(&self) -> Vec<String> {
        self.iter().map(|s| s.file.clone()).collect()
    }
}

impl Files for Prop {
    fn files(&self) -> Vec<String> {
        vec![self.file.clone()]
    }
}

impl Files for Forest {
    fn files(&self) -> Vec<String> {
        vec![self.file.clone()]
    }
}

/// Where the level is written, and what is known of earlier times.
pub struct Work {
    pub out: PathBuf,
    pub state: PathBuf,
}

impl Work {
    /// The files of the level as the last run left it.
    fn written(&self) -> Result<Vec<String>> {
        match fs::read(self.state.join(LIST)) {
            Ok(list) => Ok(serde_json::from_slice(&list)?),
            Err(_) => Ok(vec![]),
        }
    }

    /// Whether the folder is empty or a level that this program made: anything else is not overwritten.
    pub fn is_ours(&self) -> Result<()> {
        let empty = fs::read_dir(&self.out).map_or(true, |mut l| l.next().is_none());
        if !empty && !self.out.join(FOLDER).is_dir() {
            bail!("{} holds something else than a level of this program", self.out.display());
        }
        Ok(())
    }

    fn known<T: DeserializeOwned + Files>(&self, kind: &str, key: u64) -> Option<T> {
        let text = fs::read(self.state.join(kind).join(format!("{key:016x}.json"))).ok()?;
        let own: T = serde_json::from_slice(&text).ok()?;
        own.files().iter().all(|f| self.out.join(f).is_file()).then_some(own)
    }

    fn remember(&self, kind: &str, key: u64, what: &impl Serialize) -> Result<()> {
        let folder = self.state.join(kind);
        fs::create_dir_all(&folder)?;
        // Whole or not at all, also when the program is stopped here.
        let (file, part) = (folder.join(format!("{key:016x}.json")), folder.join(format!("{key:016x}.part")));
        fs::write(&part, serde_json::to_vec(what)?)?;
        Ok(fs::rename(part, file)?)
    }

    pub fn write(&self, file: &str, bytes: &[u8]) -> Result<()> {
        let path = self.out.join(file);
        fs::create_dir_all(path.parent().context("a file lies in a folder")?)?;
        let part = path.with_extension("part");
        fs::write(&part, bytes)?;
        Ok(fs::rename(part, path)?)
    }
}

/// Everything that was made.
#[derive(Default)]
pub struct Built {
    pub near: BTreeMap<Cell, Vec<Piece>>,
    pub middle: BTreeMap<Cell, Option<View>>,
    pub coarse: BTreeMap<Cell, Option<View>>,
    pub solids: BTreeMap<Cell, Option<Solid>>,
    /// Per shape, and whether it is one that keeps its collision.
    pub props: HashMap<(usize, bool), Prop>,
    pub boards: Option<String>,
    /// Per square, and per large one.
    pub forests: BTreeMap<(bool, Cell), Forest>,
    pub fresh: usize,
}

impl Built {
    pub fn files(&self) -> BTreeSet<String> {
        let near = self.near.values().flat_map(Files::files);
        let far = self.middle.values().chain(self.coarse.values()).flat_map(Files::files);
        let other = self.solids.values().flat_map(Files::files).chain(self.props.values().flat_map(Files::files));
        let forests = self.forests.values().map(|f| f.file.clone());
        near.chain(far).chain(other).chain(forests).chain(self.boards.iter().flat_map(|b| [b.clone(), trees::holes(b)])).collect()
    }
}

fn save_view(work: &Work, name: String, far: Far) -> Result<View> {
    let view = View { name, glow: far.glow.is_some(), triangles: (far.surface.indices.len() / 3) as u32 };
    let model = Model {
        materials: vec![view.material()],
        levels: vec![Level { size: 2, surfaces: vec![far.surface] }],
    };
    work.write(&view.model(), &model.write())?;
    work.write(&view.colour(), &pixels::write(&far.colour.mips(), Kind::Colour))?;
    work.write(&view.rough(), &pixels::write(&far.rough.mips()[1..], Kind::Value))?;
    if let Some(glow) = far.glow {
        work.write(&view.glow(), &pixels::write(&glow.mips()[1..], Kind::Colour))?;
    }
    Ok(view)
}

fn coarse(work: &Work, at: Cell, views: &[(Cell, View)], name: String) -> Result<Option<View>> {
    let mut all = Views::default();
    for (cell, v) in views {
        let shift = (corner(*cell, CELL) - corner(at, CELL * f64::from(GROUP))).as_vec3();
        let model = Model::read(&fs::read(work.out.join(v.model()))?)?;
        for s in model.levels.iter().flat_map(|l| &l.surfaces) {
            for t in s.indices.chunks_exact(3) {
                let t = [0, 1, 2].map(|i| {
                    let own = s.vertices[t[i] as usize];
                    Vertex { pos: own.pos + shift, ..own }
                });
                all.soup.push(t, all.pictures.len() as u32, 0);
            }
        }
        let read = |file: String| -> Result<_> {
            let bytes = fs::read(work.out.join(file))?;
            let own = pixels::read(&bytes, 1024)?;
            let skipped = (pixels::width(&bytes) / own[0].wide).ilog2() as usize;
            Ok((own, skipped))
        };
        let glow = if v.glow { read(v.glow())? } else { (vec![], 0) };
        all.pictures.push([read(v.colour())?, read(v.rough())?, glow]);
    }
    far::build(&all, &far::COARSE).map(|f| save_view(work, name, f)).transpose()
}

/// A repeated model as the game wants it. Without its collision, unless it is told to keep it.
fn prop(map: &Map, shape: usize, mesh: &Mesh, keep: bool, board: Option<usize>) -> Model {
    let own = &map.shapes[shape];
    let mut sizes: Vec<i32> = own.parts.iter().map(|p| p.detail).filter(|d| keep || *d != COLLISION).collect();
    sizes.sort_by_key(|d| std::cmp::Reverse(*d));
    sizes.dedup();
    let mut names: Vec<String> = vec![];
    let mut number = |name: &str| {
        let at = names.iter().position(|n| n == name).unwrap_or(names.len());
        if at == names.len() {
            names.push(name.to_owned());
        }
        at
    };
    let mut levels = vec![];
    for size in sizes {
        let mut lists: BTreeMap<usize, Vec<Vertex>> = BTreeMap::new();
        for p in own.parts.iter().filter(|p| p.detail == size) {
            let material = &map.materials[p.material];
            // What cars hit needs its own kind of ground.
            let name = if size == COLLISION { &material.name } else { &material.shown };
            let list = lists.entry(number(name)).or_default();
            let vertex = |i: usize| {
                let v = &mesh.vertices[i];
                Vertex { pos: v.pos.into(), normal: v.normal(), uv: v.uv.into() }
            };
            list.extend(mesh.triangles(p).flatten().map(vertex));
        }
        let surfaces: Vec<Surface> =
            lists.into_iter().map(|(m, list)| mesh::tidy(&mesh::index(m, list.into_iter()))).collect();
        levels.push(Level { size, surfaces });
    }
    if let Some(n) = board
        && let Some(fine) = levels.iter().find(|l| l.size != COLLISION)
    {
        let corners: Vec<Vertex> = fine.surfaces.iter().flat_map(|s| s.vertices.clone()).collect();
        let boards = trees::boards(&corners, n, number(BOARDS));
        // The board takes over where the coarsest level ended.
        let at = levels.iter().position(|l| l.size == COLLISION).unwrap_or(levels.len());
        if let Some(last) = levels[..at].last_mut() {
            last.size = last.size.max(20);
        }
        levels.insert(at, Level { size: 2, surfaces: vec![boards] });
    }
    Model { materials: names, levels }
}

pub const BOARDS: &str = "grn_far_trees";

/// The file name of a shape without its folders and ending.
fn short(name: &str) -> &str {
    crate::store::stem(name.rsplit('/').next().unwrap_or(name))
}

fn props(map: &Map, split: &Split, looks: &Looks, work: &Work, built: &mut Built) -> Result<()> {
    let mut wanted: BTreeSet<(usize, bool)> = split.props.iter().map(|p| (p.shape, false)).collect();
    wanted.extend(split.fixed.iter().filter(|o| o.class == "TSStatic").filter_map(|o| Some((o.shape?, true))));
    let mut kinds: Vec<usize> =
        wanted.iter().filter(|(s, k)| !k && map.shapes[*s].plant).map(|(s, _)| *s).collect();
    // In an order that does not depend on the other tiles.
    kinds.sort_by_key(|s| map.shapes[*s].hash);
    kinds.truncate(trees::MOST);
    let all: Vec<String> = kinds.iter().map(|s| format!("{:x}", map.shapes[*s].hash)).collect();
    let forest = hash(format!("{PROP}{}", all.join(" ")).as_bytes());
    let board = |s: usize| kinds.iter().position(|k| *k == s);
    let key = |(s, keep): (usize, bool)| {
        let of = board(s).filter(|_| !keep).map(|n| (n, forest));
        hash(format!("{PROP}{:x} {keep} {of:?}", map.shapes[s].hash).as_bytes())
    };
    let picture = format!("{FOLDER}/props/trees_{forest:016x}.color.dds");
    let missing: Vec<(usize, bool)> =
        wanted.iter().copied().filter(|w| work.known::<Prop>("prop", key(*w)).is_none()).collect();
    let paint = !kinds.is_empty() && [&picture, &trees::holes(&picture)].into_iter().any(|p| !work.out.join(p).is_file());
    let mut load: BTreeSet<usize> = missing.iter().map(|w| w.0).collect();
    if paint {
        load.extend(&kinds);
    }
    let meshes = map.meshes(&load)?;
    missing.par_iter().try_for_each(|&(s, keep)| -> Result<()> {
        let model = prop(map, s, &meshes[&s], keep, board(s).filter(|_| !keep));
        let key = key((s, keep));
        let file = format!("{FOLDER}/props/{}_{:08x}.cdae", short(&map.shapes[s].name), key as u32);
        work.write(&file, &model.write())?;
        let own = Prop {
            file,
            slots: model.materials.len() as u32,
            triangles: model.triangles() as u32,
            least: model.levels.iter().map(|l| l.size).filter(|s| *s >= 0).min().unwrap_or(0),
            board: model.materials.iter().any(|m| m == BOARDS),
        };
        work.remember("prop", key, &own)
    })?;
    if paint {
        let list: Vec<trees::Kind> = kinds
            .iter()
            .map(|s| {
                let (shape, mesh) = (&map.shapes[*s], &meshes[s]);
                let mut kind = trees::Kind { corners: vec![], looks: vec![] };
                for p in shape.finest() {
                    let look = looks.get(map.materials[p.material].look, 0.0);
                    for t in mesh.triangles(p) {
                        kind.looks.push(look);
                        kind.corners.extend(t.map(|i| {
                            let v = &mesh.vertices[i];
                            Vertex { pos: v.pos.into(), normal: v.normal(), uv: v.uv.into() }
                        }));
                    }
                }
                kind
            })
            .collect();
        let mut mips = trees::picture(&list);
        work.write(&picture, &pixels::write(&mips, Kind::Colour))?;
        mips.iter_mut().flat_map(|p| &mut p.pixels).for_each(|p| p[0] = p[3]);
        work.write(&trees::holes(&picture), &pixels::write(&mips, Kind::Value))?;
    }
    built.fresh += missing.len() + usize::from(paint);
    built.boards = (!kinds.is_empty()).then_some(picture);
    for w in wanted {
        built.props.insert(w, work.known("prop", key(w)).context("a model that was just made is gone")?);
    }
    Ok(())
}

/// Boxes around all shapes. They are kept, because finding them takes all geometry of the map.
pub fn bounds(map: &Map, work: &Work) -> Result<Vec<Bounds>> {
    let file = work.state.join("bounds.json");
    let known: HashMap<String, [f32; 6]> =
        fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let name = |i: usize| format!("{:016x}", map.shapes[i].hash);
    let mut all: Vec<Option<[f32; 6]>> = (0..map.shapes.len()).map(|i| known.get(&name(i)).copied()).collect();
    let mut missing: Vec<usize> = (0..all.len()).filter(|i| all[*i].is_none()).collect();
    let changed = !missing.is_empty() || known.len() != all.len();
    while !missing.is_empty() {
        let mut size = 0;
        let some = missing.iter().take_while(|i| {
            size += map.shapes[**i].size();
            size < ROOM
        });
        let part: Vec<usize> = missing.drain(..some.count().max(1)).collect();
        let meshes = map.meshes(&part.iter().copied().collect())?;
        let found: Vec<_> = part.par_iter().map(|i| (*i, split::bounds(&meshes[i], &map.shapes[*i]))).collect();
        for (i, b) in found {
            all[i] = Some([b.min.x, b.min.y, b.min.z, b.max.x, b.max.y, b.max.z]);
        }
    }
    let all: Vec<[f32; 6]> = all.into_iter().map(|b| b.expect("found above")).collect();
    if changed {
        // Numbers that JSON does not have stand for an empty shape.
        let sound = |b: &[f32; 6]| b.iter().all(|v| v.is_finite());
        let list: HashMap<String, &[f32; 6]> =
            all.iter().enumerate().filter(|(_, b)| sound(b)).map(|(i, b)| (name(i), b)).collect();
        fs::create_dir_all(&work.state)?;
        fs::write(file, serde_json::to_vec(&list)?)?;
    }
    let bounds = |b: [f32; 6]| Bounds { min: Vec3::new(b[0], b[1], b[2]), max: Vec3::new(b[3], b[4], b[5]) };
    Ok(all.into_iter().map(bounds).collect())
}

/// The trees that are too far away to be worth an object each.
fn forests(map: &Map, split: &Split, work: &Work, built: &mut Built) -> Result<()> {
    let mut boards: HashMap<usize, Surface> = HashMap::new();
    for ((shape, _), p) in built.props.iter().filter(|((_, keep), p)| !keep && p.board) {
        let model = Model::read(&fs::read(work.out.join(&p.file))?)?;
        let last = model.levels.into_iter().rfind(|l| l.size >= 0).context("a tree without boards")?;
        boards.insert(*shape, last.surfaces.into_iter().next().context("a tree without boards")?);
    }
    let mut squares: BTreeMap<(bool, Cell), Vec<&Placed>> = BTreeMap::new();
    for p in split.props.iter().filter(|p| boards.contains_key(&p.shape)) {
        for large in [false, true] {
            let side = if large { CELL * f64::from(GROUP) } else { CELL };
            squares.entry((large, split::cell_of(p.at.translation.x, p.at.translation.y, side))).or_default().push(p);
        }
    }
    let picture = built.boards.clone().unwrap_or_default();
    let made = squares.into_par_iter().map(|((large, cell), trees)| -> Result<_> {
        let mut prints: Vec<u64> = trees.iter().map(|p| print(map, p)).collect();
        prints.sort_unstable();
        let key = hash(format!("{PROP}{picture} {large} {cell:?} {prints:x?}").as_bytes());
        if let Some(known) = work.known::<Forest>("forest", key) {
            return Ok(((large, cell), known));
        }
        let at = corner(cell, if large { CELL * f64::from(GROUP) } else { CELL });
        let mut all = Surface::default();
        for p in &trees {
            let (own, first) = (&boards[&p.shape], all.vertices.len() as u32);
            all.vertices.extend(own.vertices.iter().map(|v| Vertex {
                pos: (p.at.transform_point3(v.pos.as_dvec3()) - at).as_vec3(),
                normal: p.at.transform_vector3(v.normal.as_dvec3()).normalize_or_zero().as_vec3(),
                uv: v.uv,
            }));
            all.indices.extend(own.indices.iter().map(|i| first + i));
        }
        let name = if large { "w" } else { "t" };
        let file = format!("{FOLDER}/far/{name}_{}_{}_{:08x}.cdae", cell.0, cell.1, key as u32);
        let own = Forest { file, triangles: (all.indices.len() / 3) as u32 };
        let model = Model { materials: vec![BOARDS.into()], levels: vec![Level { size: 2, surfaces: vec![all] }] };
        work.write(&own.file, &model.write())?;
        work.remember("forest", key, &own)?;
        Ok(((large, cell), own))
    });
    built.forests = made.collect::<Result<_>>()?;
    Ok(())
}

/// What a placed object is, for as far as it shows or is hit.
fn print(map: &Map, p: &Placed) -> u64 {
    let at: Vec<u8> = p.at.to_cols_array().iter().flat_map(|v| v.to_le_bytes()).collect();
    let kind = p.object.text("collisionType").unwrap_or("");
    hash(&[&map.shapes[p.shape].hash.to_le_bytes()[..], &at, kind.as_bytes(), tint(p.object).as_bytes()].concat())
}

struct Todo {
    cell: Cell,
    list: Vec<usize>,
    water: Vec<usize>,
    near: Option<u64>,
    middle: Option<u64>,
}

struct Hit {
    cell: Cell,
    key: u64,
    once: Vec<usize>,
    props: Vec<usize>,
}

pub fn build(map: &Map, split: &Split, bounds: &[Bounds], work: &Work, say: &(dyn Fn(String) + Sync)) -> Result<Built> {
    let mut built = Built::default();
    let looks = Looks::new(map);
    props(map, split, &looks, work, &mut built)?;
    forests(map, split, work, &mut built)?;
    say(format!("{} repeated models, {} new", built.props.len(), built.fresh));

    let prints: Vec<u64> = split.once.par_iter().map(|p| print(map, p)).collect();
    let key = |code: &str, cell: Cell, all: &mut dyn Iterator<Item = u64>| {
        let mut list: Vec<u64> = all.collect();
        list.sort_unstable();
        let list: Vec<u8> = list.iter().flat_map(|v| v.to_le_bytes()).collect();
        hash(&[&hash(code.as_bytes()).to_le_bytes()[..], format!("{cell:?}").as_bytes(), &list].concat())
    };
    let mut wet: BTreeMap<Cell, Vec<usize>> = BTreeMap::new();
    for (i, w) in split.water.iter().enumerate() {
        let [x0, y0, x1, y1] = split::wet(w);
        let (low, high) = (split::cell_of(x0, y0, CELL), split::cell_of(x1, y1, CELL));
        for cell in (low.0..=high.0).flat_map(|x| (low.1..=high.1).map(move |y| (x, y))) {
            wet.entry(cell).or_default().push(i);
        }
    }
    let water_print = |i: &usize| {
        let at = split.water[*i].transform().to_cols_array();
        hash(&at.iter().flat_map(|v| v.to_le_bytes()).chain(map.materials[map.materials.len() - 1].hash.to_le_bytes()).collect::<Vec<u8>>())
    };
    let mut blocks: BTreeMap<Cell, (Vec<Todo>, Vec<Hit>)> = BTreeMap::new();
    let mut middle_keys: BTreeMap<Cell, u64> = BTreeMap::new();
    for (&cell, list) in &split.joined {
        let water = wet.remove(&cell).unwrap_or_default();
        let near = key(NEAR, cell, &mut list.iter().map(|i| prints[*i]));
        let middle = key(FAR, cell, &mut list.iter().map(|i| prints[*i]).chain(water.iter().map(water_print)));
        middle_keys.insert(cell, middle);
        let known = (work.known::<Vec<Piece>>("near", near), work.known::<Option<View>>("far", middle));
        let todo = Todo {
            cell,
            list: list.clone(),
            water,
            near: known.0.is_none().then_some(near),
            middle: known.1.is_none().then_some(middle),
        };
        if let Some(own) = known.0 {
            built.near.insert(cell, own);
        }
        if let Some(own) = known.1 {
            built.middle.insert(cell, own);
        }
        let block = blocks.entry((cell.0.div_euclid(GROUP), cell.1.div_euclid(GROUP))).or_default();
        if todo.near.is_some() || todo.middle.is_some() {
            block.0.push(todo);
        }
    }

    // What cars hit, of everything.
    let mut squares: BTreeMap<Cell, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    let all = split.once.iter().enumerate().map(|(i, p)| (false, i, p));
    for (is_prop, i, p) in all.chain(split.props.iter().enumerate().map(|(i, p)| (true, i, p))) {
        if p.object.text("collisionType") == Some("None") {
            continue;
        }
        let [x0, y0, x1, y1] = placed(&bounds[p.shape], &p.at);
        let (low, high) = (split::cell_of(x0, y0, solid::SIDE), split::cell_of(x1, y1, solid::SIDE));
        for cell in (low.0..=high.0).flat_map(|x| (low.1..=high.1).map(move |y| (x, y))) {
            let s = squares.entry(cell).or_default();
            if is_prop { s.1.push(i) } else { s.0.push(i) }
        }
    }
    let step = GROUP / (solid::SIDE / CELL) as i32;
    for (cell, (once, props)) in squares {
        let more = props.iter().map(|i| print(map, &split.props[*i]));
        let own = key(SOLID, cell, &mut once.iter().map(|i| prints[*i]).chain(more));
        match work.known::<Option<Solid>>("solid", own) {
            Some(known) => _ = built.solids.insert(cell, known),
            None => {
                let block = blocks.entry((cell.0.div_euclid(step), cell.1.div_euclid(step))).or_default();
                block.1.push(Hit { cell, key: own, once, props });
            }
        }
    }

    let mut order: Vec<(Cell, (Vec<Todo>, Vec<Hit>))> = blocks.into_iter().collect();
    let total: usize = order.iter().map(|(_, (a, b))| a.len() + b.len()).sum();
    built.fresh += total;
    let mut done = 0;
    let mut meshes: HashMap<usize, Arc<Mesh>> = HashMap::new();
    while !order.is_empty() {
        // As many large squares at once as fit in memory.
        let mut wanted: BTreeSet<usize> = BTreeSet::new();
        let (mut size, mut count) = (0, 0);
        for (_, (todo, hits)) in &order {
            let more = todo.iter().flat_map(|t| &t.list).chain(hits.iter().flat_map(|h| &h.once));
            let more = more.map(|i| split.once[*i].shape);
            let more = more.chain(hits.iter().flat_map(|h| &h.props).map(|i| split.props[*i].shape));
            for s in more {
                if wanted.insert(s) {
                    size += map.shapes[s].size();
                }
            }
            if size > ROOM && count > 0 {
                break;
            }
            count += 1;
        }
        let part: Vec<_> = order.drain(..count).collect();
        meshes.retain(|s, _| wanted.contains(s));
        wanted.retain(|s| !meshes.contains_key(s));
        meshes.extend(map.meshes(&wanted)?);
        let gather = |list: &mut dyn Iterator<Item = (u32, &Placed)>, square: (DVec3, f64), what: What| {
            let mut soup = Soup::default();
            for (i, p) in list {
                soup.add(map, p, i, &meshes[&p.shape], square, what);
            }
            soup
        };

        // The heaviest first, or everything waits for one at the end.
        let mut todo: Vec<&Todo> = part.iter().flat_map(|(_, (t, _))| t).collect();
        let weigh = |t: &Todo| t.list.iter().map(|i| map.shapes[split.once[*i].shape].size()).sum::<usize>();
        todo.sort_by_cached_key(|t| std::cmp::Reverse(weigh(t)));
        let draw = |t: &&Todo| -> Result<_> {
            let square = (corner(t.cell, CELL), CELL);
            let mut all = t.list.iter().map(|i| (*i as u32, &split.once[*i]));
            let soup = gather(&mut all, square, What::Drawn);
            let (x, y) = t.cell;
            let near = t.near.map(|key| -> Result<_> {
                let pieces = near::pieces(map, split, &soup);
                let own = pieces.into_par_iter().enumerate().map(|(i, p)| {
                    let file = format!("{FOLDER}/near/{x}_{y}_{:08x}_{i}.cdae", key as u32);
                    work.write(&file, &p.model.write())?;
                    let slots = p.model.materials.len() as u32;
                    let triangles = p.model.triangles() as u32;
                    let (low, high) = (p.bounds.min.to_array(), p.bounds.max.to_array());
                    Ok(Piece { file, tint: p.tint, low, high, slots, triangles })
                });
                let own: Vec<Piece> = own.collect::<Result<_>>()?;
                work.remember("near", key, &own)?;
                Ok(own)
            });
            let near = near.transpose()?;
            let middle = t.middle.map(|key| -> Result<_> {
                let mut soup = soup;
                for i in &t.water {
                    soup.add_water(split.water[*i], map.materials.len() as u32 - 1, square);
                }
                let far = far::build(&Original::new(map, split, &looks, soup), &far::MIDDLE);
                let name = format!("{FOLDER}/far/m_{x}_{y}_{:08x}", key as u32);
                let own = far.map(|f| save_view(work, name, f)).transpose()?;
                work.remember("far", key, &own)?;
                Ok(own)
            });
            Ok((t.cell, near, middle.transpose()?))
        };

        let hits: Vec<&Hit> = part.iter().flat_map(|(_, (_, h))| h).collect();
        let solid = |h: &&Hit| -> Result<_> {
            let once = h.once.iter().map(|i| (*i as u32, &split.once[*i]));
            let props = h.props.iter().map(|i| ((split.once.len() + i) as u32, &split.props[*i]));
            let soup = gather(&mut once.chain(props), (corner(h.cell, solid::SIDE), solid::SIDE), What::Hit);
            let probe = solid::probe(&soup);
            let own = solid::model(map, soup).map(|m| -> Result<_> {
                let file = format!("{FOLDER}/solid/{}_{}_{:08x}.cdae", h.cell.0, h.cell.1, h.key as u32);
                work.write(&file, &m.write())?;
                Ok(Solid { file, triangles: m.triangles() as u32, probe })
            });
            let own = own.transpose()?;
            work.remember("solid", h.key, &own)?;
            Ok((h.cell, own))
        };
        let (drawn, solids) = rayon::join(
            || todo.par_iter().with_max_len(1).map(draw).collect::<Result<Vec<_>>>(),
            || hits.par_iter().with_max_len(1).map(solid).collect::<Result<Vec<_>>>(),
        );
        for (cell, near, middle) in drawn? {
            if let Some(own) = near {
                built.near.insert(cell, own);
            }
            if let Some(own) = middle {
                built.middle.insert(cell, own);
            }
        }
        built.solids.extend(solids?);
        done += todo.len() + hits.len();
        if total > 0 {
            say(format!("{done} of {total} squares"));
        }
    }

    say("the view from far away".into());
    // Made of what was made above.
    let mut groups: BTreeMap<Cell, Vec<(Cell, View)>> = BTreeMap::new();
    for (c, v) in &built.middle {
        if let Some(v) = v {
            groups.entry((c.0.div_euclid(GROUP), c.1.div_euclid(GROUP))).or_default().push((*c, v.clone()));
        }
    }
    let made = groups.into_par_iter().map(|(at, views)| -> Result<_> {
        let key = key(FAR, at, &mut views.iter().map(|(c, _)| middle_keys[c]));
        if let Some(known) = work.known::<Option<View>>("coarse", key) {
            return Ok((at, known));
        }
        let own = coarse(work, at, &views, format!("{FOLDER}/far/c_{}_{}_{:08x}", at.0, at.1, key as u32))?;
        work.remember("coarse", key, &own)?;
        Ok((at, own))
    });
    built.coarse = made.collect::<Result<_>>()?;
    Ok(built)
}

/// Deletes what this program wrote earlier and nothing uses any more, and remembers what it wrote now. Other files stay.
pub fn clean(work: &Work, used: &BTreeSet<String>) -> Result<usize> {
    let mut old: BTreeSet<String> = work.written()?.into_iter().collect();
    // An earlier run that was stopped did not get to its list.
    for folder in ["near", "far", "solid", "props", "units"] {
        let Ok(list) = fs::read_dir(work.out.join(FOLDER).join(folder)) else { continue };
        for f in list {
            old.insert(format!("{FOLDER}/{folder}/{}", f?.file_name().to_string_lossy()));
        }
    }
    let gone: Vec<&String> = old.difference(used).filter(|f| work.out.join(f).is_file()).collect();
    for f in &gone {
        fs::remove_file(work.out.join(f))?;
        for above in Path::new(f).ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()) {
            // Refused for a folder that still holds something.
            if fs::remove_dir(work.out.join(above)).is_err() {
                break;
            }
        }
    }
    fs::write(work.state.join(LIST), serde_json::to_vec_pretty(used)?)?;
    Ok(gone.len())
}
