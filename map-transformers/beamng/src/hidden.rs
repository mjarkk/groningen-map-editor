//! Looks for what a car would bump into without seeing anything there. It reads only the files of the level, in the way
//! the game does, so that a mistake in how the map is read shows here.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use glam::{DVec3, Mat3A, Vec3, Vec3A};
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::HELP;
use crate::cdae::Model;
use crate::rays::Tree;
use crate::solid::{SIDE, spread};
use crate::split::{Cell, bounds, cell_of, placed};
use crate::store::{COLLISION, LEVEL, Map, Object};
use crate::util::FastMap;
use crate::view::{all_items, json as read_json, numbers};

/// Metres from what a car hits within which there must be something to see.
const NEAR: f32 = 0.25;
/// A car is no higher than this.
const HIGH: f32 = 2.2;
/// Metres between the places that are looked at: on walls, and on what is level.
const WALL: f32 = 0.4;
const FLAT: f32 = 1.0;
const BLOCK: f32 = 16.0;
/// Places closer together than this are one fault.
const TOGETHER: f32 = 1.5;
/// Fewer places than this are a splinter.
const LEAST: usize = 3;
/// How many may be left, of which the largest are named. With 109 tiles 55 were left, all looked at: lids just above a roof,
/// walls inside houses at the edge of a square, tree trunks and posts.
const MOST: usize = 60;

/// From a room no way goes on for so many metres.
const ROOM: f32 = 60.0;
const WAYS: u32 = 16;
/// The deck of a bridge is hollow, but not so high.
const DECK: f32 = 2.0;

/// Whether no car can come here, though there is a floor: with a roof above, and walls to all sides. The ground may go on
/// below houses, and between those are walls that nobody sees.
fn is_room(solid: &Tree, seen: &Tree, p: Vec3A) -> bool {
    let wall = |along: Vec3A, far: f32| [solid, seen].iter().any(|t| t.cast(p, along, far, |_| true).is_some());
    if !wall(Vec3A::Z, ROOM) {
        return false;
    }
    let mut walls = 0;
    for i in 0..WAYS {
        let (y, x) = (std::f32::consts::TAU * (i as f32 + 0.3) / WAYS as f32).sin_cos();
        // What lies in the next square is not known here.
        let end = p + Vec3A::new(x, y, 0.0) * ROOM;
        let is_out = [end.x, end.y].iter().any(|v| *v < 0.0 || *v > SIDE as f32);
        match wall(Vec3A::new(x, y, 0.0), ROOM) {
            true => walls += 1,
            false if is_out => {}
            false => return false,
        }
    }
    walls >= WAYS / 2
}

struct Shape {
    tree: Tree,
    min: Vec3A,
    max: Vec3A,
}

/// A placed model that repeats.
struct Copy {
    shape: usize,
    /// From the world to the model, before its size.
    back: Mat3A,
    at: DVec3,
    scale: Vec3A,
}

fn finest(level: &Path, name: &str) -> Result<Vec<Vec3A>> {
    let path = level.join(name.strip_prefix(LEVEL).unwrap_or(name));
    let model = Model::read(&fs::read(&path).with_context(|| name.to_owned())?).with_context(|| name.to_owned())?;
    let own = model.levels.iter().find(|l| l.size >= 0);
    let surfaces = own.into_iter().flat_map(|l| &l.surfaces);
    Ok(surfaces.flat_map(|s| s.indices.iter().map(|i| s.vertices[*i as usize].pos.into())).collect())
}

fn lines(level: &Path) -> Result<Vec<Value>> {
    let index = read_json(level.join("art/map/stream.json"))?;
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut units = list(&index["near"]);
    units.extend(list(&index["classes"]).iter().flat_map(|c| list(&c["units"])));
    let files: Vec<PathBuf> = units.iter().filter_map(|u| Some(level.join(u["file"].as_str()?))).collect();
    let read = files.par_iter().map(|f| -> Result<Vec<Value>> {
        let text = fs::read_to_string(f).with_context(|| f.display().to_string())?;
        Ok(text.lines().map(serde_json::from_str).collect::<Result<_, _>>()?)
    });
    let mut all: Vec<Value> = read.collect::<Result<Vec<_>>>()?.into_iter().flatten().collect();
    all_items(&level.join("main"), &mut all)?;
    all.retain(|l| l["class"] == "TSStatic");
    Ok(all)
}

fn place(l: &Value) -> DVec3 {
    <[f64; 3]>::try_from(numbers(&l["position"])).map_or(DVec3::ZERO, DVec3::from)
}

struct Fault {
    /// One of the places.
    first: DVec3,
    at: DVec3,
    count: usize,
    size: Vec3,
    above: f32,
}

/// Places that belong together.
fn faults(found: &[(DVec3, f32)]) -> Vec<Fault> {
    let key = |p: DVec3| (p / f64::from(TOGETHER)).floor().as_ivec3().to_array();
    let mut blocks: BTreeMap<[i32; 3], Vec<usize>> = BTreeMap::new();
    for (i, (p, _)) in found.iter().enumerate() {
        blocks.entry(key(*p)).or_default().push(i);
    }
    let mut out = vec![];
    while let Some((first, own)) = blocks.pop_first() {
        let (mut todo, mut all) = (vec![first], own);
        while let Some([x, y, z]) = todo.pop() {
            for n in 0..27 {
                let next = [x + n % 3 - 1, y + n / 3 % 3 - 1, z + n / 9 - 1];
                if let Some(more) = blocks.remove(&next) {
                    all.extend(more);
                    todo.push(next);
                }
            }
        }
        let (mut low, mut high, mut above) = (DVec3::MAX, DVec3::MIN, f32::MAX);
        for i in &all {
            (low, high, above) = (low.min(found[*i].0), high.max(found[*i].0), above.min(found[*i].1));
        }
        out.push(Fault { first: found[all[0]].0, at: (low + high) / 2.0, count: all.len(), size: (high - low).as_vec3(), above });
    }
    out.retain(|f| f.count >= LEAST);
    out.sort_by_key(|f| std::cmp::Reverse(f.count));
    out
}

/// The model of the map that each fault comes from.
fn owners(map: &Path, faults: &[Fault]) -> Result<Vec<String>> {
    let map = Map::read(map)?;
    let hit = |o: &&Object| o.class == "TSStatic" && o.text("collisionType") != Some("None");
    let own: Vec<&Object> = map.objects.iter().filter(hit).filter(|o| o.shape.is_some()).collect();
    let shapes: BTreeSet<usize> = own.iter().filter_map(|o| o.shape).collect();
    let mut all = vec![(f32::MAX, String::new()); faults.len()];
    // In parts, or it does not fit in memory.
    for part in shapes.iter().copied().collect::<Vec<_>>().chunks(1500) {
        let meshes = map.meshes(&part.iter().copied().collect())?;
        let near = own.par_iter().filter(|o| meshes.contains_key(&o.shape.unwrap_or(0))).map(|o| {
            let (shape, at) = (o.shape.unwrap_or(0), o.transform());
            let mesh = &meshes[&shape];
            let [x0, y0, x1, y1] = placed(&bounds(mesh, &map.shapes[shape]), &at);
            let inside = |f: &Fault| f.first.x > x0 - 1.0 && f.first.y > y0 - 1.0 && f.first.x < x1 + 1.0 && f.first.y < y1 + 1.0;
            let there: Vec<usize> = (0..faults.len()).filter(|i| inside(&faults[*i])).collect();
            if there.is_empty() {
                return vec![];
            }
            let from = at.translation;
            let of = &map.shapes[shape];
            let as_seen = o.text("collisionType").is_some_and(|t| t.starts_with("Visible"));
            let parts: Vec<_> =
                if as_seen { of.finest().collect() } else { of.parts.iter().filter(|p| p.detail == COLLISION).collect() };
            let corners: Vec<Vec3A> = parts
                .into_iter()
                .flat_map(|p| mesh.triangles(p).flatten())
                .map(|i| (at.transform_point3(Vec3::from(mesh.vertices[i].pos).as_dvec3()) - from).as_vec3a())
                .collect();
            let tree = Tree::new(corners.into_iter());
            there
                .into_iter()
                .filter_map(|i| {
                    let p = (faults[i].first - from).as_vec3a();
                    let far = [0.06, 0.12, 0.25, 0.5, 1.0, 2.0].into_iter().find(|r| tree.closer(p, Vec3A::ONE, *r))?;
                    Some((i, far, of.name.clone()))
                })
                .collect()
        });
        for (i, far, name) in near.collect::<Vec<_>>().into_iter().flatten() {
            if far < all[i].0 {
                all[i] = (far, name);
            }
        }
    }
    let text = |(far, n): (f32, String)| match n.rsplit('/').next() {
        // The hidden shape of the map is not there: it moved when it was made simpler.
        Some(n) if far > 0.12 && far < 9.0 => format!("{n}, moved"),
        n => n.unwrap_or("").to_owned(),
    };
    Ok(all.into_iter().map(text).collect())
}

pub fn make(mut args: impl Iterator<Item = String>) -> Result<()> {
    let level = PathBuf::from(args.next().context(HELP)?);
    let all = lines(&level)?;
    let name = |l: &Value| l["shapeName"].as_str().unwrap_or("").to_owned();
    let mut solids: BTreeMap<Cell, String> = BTreeMap::new();
    let mut near: BTreeMap<Cell, Vec<(DVec3, String)>> = BTreeMap::new();
    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    let mut copies: Vec<(Copy, String)> = vec![];
    for l in &all {
        let (own, at) = (name(l), place(l));
        let cell = cell_of(at.x + 1.0, at.y + 1.0, SIDE);
        if own.contains("/map/solid/") {
            solids.insert(cell, own);
        } else if own.contains("/map/near/") {
            near.entry(cell).or_default().push((at, own));
        } else {
            let next = names.len();
            let shape = *names.entry(own.clone()).or_insert(next);
            let turn = <[f64; 9]>::try_from(numbers(&l["rotationMatrix"]))
                .map_or(Mat3A::IDENTITY, |r| Mat3A::from_cols_array(&r.map(|v| v as f32)));
            let scale = <[f64; 3]>::try_from(numbers(&l["scale"]))
                .map_or(Vec3A::ONE, |s| Vec3A::from_array(s.map(|v| v as f32)));
            copies.push((Copy { shape, back: turn.transpose(), at, scale }, own));
        }
    }
    let mut order: Vec<(&String, usize)> = names.iter().map(|(n, i)| (n, *i)).collect();
    order.sort_by_key(|(_, i)| *i);
    let shapes: Vec<Shape> = order
        .par_iter()
        .map(|(n, _)| {
            let corners = finest(&level, n)?;
            let none = (Vec3A::INFINITY, Vec3A::NEG_INFINITY);
            let (min, max) = corners.iter().fold(none, |a, p| (a.0.min(*p), a.1.max(*p)));
            Ok(Shape { tree: Tree::new(corners.into_iter()), min, max })
        })
        .collect::<Result<_>>()?;
    let mut blocks: FastMap<[i32; 2], Vec<u32>> = FastMap::default();
    for (i, (c, _)) in copies.iter().enumerate() {
        let s = &shapes[c.shape];
        let (mut low, mut high) = (DVec3::MAX, DVec3::MIN);
        for n in 0..8 {
            let pick = |bit: i32, axis: usize| if n & bit == 0 { s.min[axis] } else { s.max[axis] };
            let p = c.back.transpose() * (Vec3A::new(pick(1, 0), pick(2, 1), pick(4, 2)) * c.scale);
            let p = c.at + Vec3::from(p).as_dvec3();
            (low, high) = (low.min(p), high.max(p));
        }
        let cell = |p: DVec3| (p / f64::from(BLOCK)).floor().as_ivec3();
        let r = DVec3::splat(f64::from(NEAR));
        let (low, high) = (cell(low - r), cell(high + r));
        for x in low.x..=high.x {
            for y in low.y..=high.y {
                blocks.entry([x, y]).or_default().push(i as u32);
            }
        }
    }

    let found: Vec<(usize, Vec<(DVec3, f32)>)> = solids
        .par_iter()
        .map(|(cell, solid)| -> Result<_> {
            let from = DVec3::new(f64::from(cell.0) * SIDE, f64::from(cell.1) * SIDE, 0.0);
            let mut seen = vec![];
            for (at, n) in near.get(cell).into_iter().flatten() {
                let off = (*at - from).as_vec3a();
                seen.extend(finest(&level, n)?.into_iter().map(|p| p + off));
            }
            let up: Vec<bool> = seen
                .chunks_exact(3)
                .map(|t| (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero().z > 0.5)
                .collect();
            let seen = Tree::new(seen.into_iter());
            let path = level.join(solid.strip_prefix(LEVEL).unwrap_or(solid));
            let model = Model::read(&fs::read(path)?)?;
            let own = model.levels.iter().filter(|l| l.size < 0).flat_map(|l| &l.surfaces);
            let own: Vec<Vec3A> = own.flat_map(|s| s.indices.iter().map(|i| s.vertices[*i as usize].pos.into())).collect();
            let firm = Tree::new(own.into_iter());
            let mut points = vec![];
            for s in model.levels.iter().filter(|l| l.size < 0).flat_map(|l| &l.surfaces) {
                for t in s.indices.chunks_exact(3) {
                    spread([0, 1, 2].map(|i| s.vertices[t[i] as usize].pos.into()), WALL, FLAT, &mut points);
                }
            }
            let bad = points.par_iter().filter_map(|(p, n)| {
                if seen.closer(*p, Vec3A::ONE, NEAR) {
                    return None;
                }
                // Only where a car can come: above something that is there to stand on.
                let floor = |p: Vec3A| {
                    seen.cast(p, Vec3A::NEG_Z, HIGH, |h| up[h.triangle as usize]).map(|h| h.far)
                };
                let sides = [*p + *n * 0.15, *p - *n * 0.15];
                // What lies just above a roof is out of reach too. What stands up counts: a bridge can also have a room below.
                let is_lid = n.z.abs() > 0.7;
                let is_free = |p: Vec3A, far: f32| {
                    !is_room(&firm, &seen, p) && !(is_lid && is_room(&firm, &seen, p + Vec3A::NEG_Z * (far + DECK)))
                };
                let above = sides.into_iter().find_map(|p| floor(p).filter(|far| is_free(p, *far)))?;
                let world = from + Vec3::from(*p).as_dvec3();
                let block = (world / f64::from(BLOCK)).floor().as_ivec3();
                let there = blocks.get(&[block.x, block.y]).into_iter().flatten().any(|i| {
                    let c = &copies[*i as usize].0;
                    let own = c.back * (world - c.at).as_vec3a() / c.scale;
                    shapes[c.shape].tree.closer(own, c.scale, NEAR)
                });
                (!there).then_some((world, above))
            });
            Ok((points.len(), bad.collect()))
        })
        .collect::<Result<_>>()?;
    let places: usize = found.iter().map(|f| f.0).sum();
    let found: Vec<(DVec3, f32)> = found.into_iter().flat_map(|f| f.1).collect();
    let list = faults(&found);
    println!("{places} places that a car can hit, {} with nothing to see there, in {} spots", found.len(), list.len());
    let list_file = args.next();
    let owners = args.next().map(|map| owners(map.as_ref(), &list)).transpose()?;
    // Which repeated model is there, for whoever repairs it.
    let beside = |p: DVec3| {
        let block = (p / f64::from(BLOCK)).floor().as_ivec3();
        let own = blocks.get(&[block.x, block.y]).into_iter().flatten().map(|i| &copies[*i as usize]);
        let off = |c: &&(Copy, String)| (c.0.at - p).length();
        own.min_by(|a, b| off(a).total_cmp(&off(b))).map_or(String::new(), |c| {
            format!("{} at {:.1} m", c.1.rsplit('/').next().unwrap_or(""), off(&c))
        })
    };
    let mut kinds: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let all: Vec<Value> = list
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let of = owners.as_ref().map_or("", |o| &o[i]);
            let kind = kinds.entry(of).or_default();
            *kind = (kind.0 + 1, kind.1 + f.count);
            let at = f.at.to_array().map(|v| (v * 10.0).round() / 10.0);
            json!({"at": at, "places": f.count, "size": f.size.to_array().map(|v| (v * 10.0).round() / 10.0), "above": f.above, "model": of, "beside": beside(f.at)})
        })
        .collect();
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|(_, k)| std::cmp::Reverse(k.1));
    kinds.iter().take(MOST).for_each(|(n, k)| println!("  {} places in {} spots: {n}", k.1, k.0));
    if let Some(file) = list_file {
        fs::write(file, serde_json::to_vec(&all)?)?;
    }
    all.iter().take(MOST / 4).for_each(|f| println!("  {f}"));
    if list.len() > MOST { bail!("cars bump into things that are not there") } else { Ok(()) }
}
