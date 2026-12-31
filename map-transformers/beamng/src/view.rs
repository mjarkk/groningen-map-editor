//! Reads a finished level the way the game does, and draws what is loaded around a camera.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use glam::{DAffine3, DMat3, DVec3, Vec3};
use rayon::prelude::*;
use serde_json::Value;

use crate::HELP;
use crate::cdae::{Model, Vertex};
use crate::looks::{Look, look};
use crate::mesh::SCREEN;
use crate::pixels::{self, Picture};
use crate::render::{Camera, Sort, Thing, draw, save};
use crate::store::{LEVEL, stem};

/// As in stream.lua.
const MOST: f64 = 520.0;
const REFINE: f64 = 700.0;
const WIDE: usize = 1720;
const HIGH: usize = 720;

pub fn json(path: PathBuf) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(&path).with_context(|| path.display().to_string())?)?)
}

pub fn numbers(v: &Value) -> Vec<f64> {
    v.as_array().into_iter().flatten().filter_map(Value::as_f64).collect()
}

/// From a place to the nearest side of a box, none inside it.
pub fn off(b: &[f64], x: f64, y: f64) -> f64 {
    (b[0] - x).max(x - b[2]).max(0.0).hypot((b[1] - y).max(y - b[3]).max(0.0))
}

/// Places for materials, and triangles.
type Weight = [u64; 2];

pub fn weight(v: &Value) -> Weight {
    ["slots", "triangles"].map(|k| v[k].as_u64().unwrap_or(0))
}

/// What is loaded besides the squares in full detail: what is always there, and the repeated models used around here.
pub struct Besides {
    fixed: Weight,
    keep: f64,
    pins: Vec<(Weight, Vec<Vec<f64>>)>,
}

impl Besides {
    pub fn new(index: &Value) -> Result<Self> {
        let all = |v: &Value| v.as_array().cloned().unwrap_or_default();
        let pins = all(&index["pins"]).iter().map(|p| (weight(p), all(&p["boxes"]).iter().map(numbers).collect())).collect();
        Ok(Self { fixed: weight(&index["fixed"]), keep: index["keep"].as_f64().context("keep")?, pins })
    }

    pub fn at(&self, x: f64, y: f64) -> Weight {
        let here = self.pins.iter().filter(|(_, boxes)| boxes.iter().any(|b| off(b, x, y) < self.keep));
        here.fold(self.fixed, |sum, (w, _)| [sum[0] + w[0], sum[1] + w[1]])
    }
}

/// All lines of the units that the script would load here.
pub fn loaded(level: &Path, eye: DVec3, what: &str) -> Result<Vec<Value>> {
    let index = json(level.join("art/map/stream.json"))?;
    let side = index["side"].as_f64().context("side")?;
    let off = |b: &[f64]| off(b, eye.x, eye.y);
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let cell = |v: &Value| (v["x"].as_i64().unwrap_or(0), v["y"].as_i64().unwrap_or(0));
    let mut lines: Vec<String> = vec![];
    let read = |u: &Value| fs::read_to_string(level.join(u["file"].as_str().unwrap_or(""))).unwrap_or_default();

    let mut near: Vec<(f64, Value)> = list(&index["near"]).into_iter().map(|u| (off(&numbers(&u["box"])), u)).collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut full = HashSet::new();
    let [mut slots, mut triangles] = Besides::new(&index)?.at(eye.x, eye.y);
    let budget = weight(&index["budget"]);
    for (far, u) in &near {
        let own = weight(u);
        slots += own[0];
        triangles += own[1];
        if slots > budget[0] || triangles > budget[1] || *far > MOST || what == "far" {
            break;
        }
        full.insert(cell(u));
        lines.push(read(u));
    }
    let group = index["group"].as_i64().unwrap_or(4);
    let mut fine = HashSet::new();
    for c in list(&index["coarse"]) {
        let (x, y) = cell(&c);
        let (x, y, wide) = (x * group, y * group, side * group as f64);
        let b = [x as f64 * side, y as f64 * side, x as f64 * side + wide, y as f64 * side + wide];
        let own = (x..x + group).flat_map(|x| (y..y + group).map(move |y| (x, y)));
        if off(&b) < REFINE || own.clone().any(|c| full.contains(&c)) {
            fine.extend(own);
        } else if what != "near" {
            lines.extend(list(&c["objects"]).iter().filter_map(|o| o.as_str().map(str::to_owned)));
        }
    }
    for m in list(&index["middle"]) {
        if what != "near" && fine.contains(&cell(&m)) && !full.contains(&cell(&m)) {
            lines.extend(list(&m["objects"]).iter().filter_map(|o| o.as_str().map(str::to_owned)));
        }
    }
    for c in list(&index["classes"]) {
        let reach = c["reach"].as_f64().unwrap_or(0.0);
        let there = list(&c["units"]).into_iter().filter(|u| off(&numbers(&u["box"])) < reach);
        lines.extend(there.map(|u| read(&u)));
    }
    let mut out = vec![];
    for text in lines {
        for line in text.lines() {
            out.push(serde_json::from_str(line)?);
        }
    }
    Ok(out)
}

pub fn all_items(folder: &Path, out: &mut Vec<Value>) -> Result<()> {
    for f in fs::read_dir(folder)? {
        let path = f?.path();
        if path.is_dir() {
            all_items(&path, out)?;
        } else if path.ends_with("items.level.json") {
            for line in fs::read_to_string(&path)?.lines().filter(|l| !l.is_empty()) {
                out.push(serde_json::from_str(line)?);
            }
        }
    }
    Ok(())
}

pub fn materials(folder: &Path, out: &mut HashMap<String, Value>) -> Result<()> {
    for f in fs::read_dir(folder)? {
        let path = f?.path();
        if path.is_dir() {
            materials(&path, out)?;
        } else if path.to_string_lossy().ends_with("materials.json") {
            let Value::Object(all) = json(path)? else { continue };
            out.extend(all);
        }
    }
    Ok(())
}

fn picture(level: &Path, path: &str) -> Option<Vec<Picture>> {
    let own = level.join(stem(path.strip_prefix(LEVEL)?));
    let ends = ["dds", "png", "jpg"].map(|e| PathBuf::from(format!("{}.{e}", own.display())));
    pixels::read(&fs::read(ends.iter().find(|p| p.is_file())?).ok()?, 2048).ok()
}

pub fn make(mut args: impl Iterator<Item = String>) -> Result<()> {
    let mut next = || args.next().context(HELP);
    let (level, file) = (PathBuf::from(next()?), PathBuf::from(next()?));
    let place = |text: String| -> Result<DVec3> {
        let all: Vec<f64> = text.split(',').map(str::parse).collect::<Result<_, _>>()?;
        Ok(DVec3::from(<[f64; 3]>::try_from(all).ok().context(HELP)?))
    };
    let (eye, at) = (place(next()?)?, place(next()?)?);
    let what = args.next().unwrap_or_default();

    let mut lines = vec![];
    all_items(&level.join("main"), &mut lines)?;
    lines.retain(|l| (l["collisionType"] == "Collision Mesh" && l["__parent"] == "map_stream") == (what == "solid"));
    if what != "solid" {
        lines.extend(loaded(&level, eye, &what)?);
    }
    lines.retain(|l| l["class"] == "TSStatic");
    let name = |l: &Value| l["shapeName"].as_str().unwrap_or("").to_owned();
    let names: HashSet<String> = lines.iter().map(name).collect();
    let models: HashMap<String, Arc<Model>> = names
        .into_par_iter()
        .map(|n| {
            let path = level.join(n.strip_prefix(LEVEL).unwrap_or(&n));
            let model = Model::read(&fs::read(&path).with_context(|| n.clone())?).with_context(|| n.clone())?;
            Ok((n, Arc::new(model)))
        })
        .collect::<Result<_>>()?;

    let mut known = HashMap::new();
    materials(&level.join("art"), &mut known)?;
    let used: BTreeMap<&str, usize> = models
        .values()
        .flat_map(|m| &m.materials)
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .enumerate()
        .map(|(i, m)| (m, i))
        .collect();
    let looks: Vec<Look> = used
        .par_iter()
        .map(|(name, _)| {
            let own = known.get(*name).and_then(Value::as_object).with_context(|| format!("no material {name}"))?;
            Ok(look(own, &|p| picture(&level, p)))
        })
        .collect::<Result<_>>()?;

    let ahead = (at - eye).normalize();
    let things: Vec<Thing> = lines
        .par_iter()
        .filter_map(|l| {
            let model = &models[&name(l)];
            let pos = numbers(&l["position"]);
            let r = numbers(&l["rotationMatrix"]);
            let turn = <[f64; 9]>::try_from(r).map_or(DMat3::IDENTITY, |r| DMat3::from_cols_array(&r));
            let scale = <[f64; 3]>::try_from(numbers(&l["scale"])).map_or(DVec3::ONE, DVec3::from);
            let corner = DVec3::new(pos[0], pos[1], pos[2]);
            let place = DAffine3::from_mat3(turn * DMat3::from_diagonal(scale)).as_affine3a();
            let (mut low, mut high) = (Vec3::MAX, Vec3::MIN);
            for v in model.levels.iter().flat_map(|l| &l.surfaces).flat_map(|s| &s.vertices) {
                (low, high) = (low.min(v.pos), high.max(v.pos));
            }
            let radius = ((high - low).length() / 2.0) as f64 * scale.max_element();
            let middle = corner + place.transform_point3((low + high) / 2.0).as_dvec3();
            if (middle - eye).dot(ahead) < -radius {
                return None;
            }
            // The distance counts from the box, as in the game.
            let far = ((middle - eye).abs() - (high - low).as_dvec3() / 2.0).max(DVec3::ZERO).length().max(0.1);
            let pixels = f64::from(SCREEN) * radius / far;
            let solid = what == "solid";
            let mut levels = model.levels.iter().filter(|l| (l.size < 0) == solid);
            let own = levels.clone().find(|l| f64::from(l.size) <= pixels).or(levels.next_back())?;
            let normal = place.matrix3.inverse().transpose();
            let triangles = own.surfaces.iter().flat_map(|s| {
                let paint = used[model.materials[s.material].as_str()];
                s.indices.chunks_exact(3).map(move |t| {
                    let side = |i: usize| s.vertices[t[i] as usize].pos - s.vertices[t[0] as usize].pos;
                    let flat = side(1).cross(side(2));
                    let corners = [0, 1, 2].map(|i| {
                        let v = s.vertices[t[i] as usize];
                        let normal = (normal * if solid { flat } else { v.normal }).normalize_or_zero();
                        Vertex { pos: place.transform_point3(v.pos), normal, uv: v.uv }
                    });
                    (corners, paint)
                })
            });
            Some(Thing { corner, triangles: triangles.collect() })
        })
        .collect();
    let count: usize = things.iter().map(|t| t.triangles.len()).sum();
    println!("{} objects, {} models, {} looks, {count} triangles", things.len(), models.len(), looks.len());
    if std::env::var_os("LIST").is_some() {
        let mut near: BTreeMap<usize, usize> = BTreeMap::new();
        for t in &things {
            for (v, m) in &t.triangles {
                if (t.corner + v[0].pos.as_dvec3() - eye).length() < 25.0 {
                    *near.entry(*m).or_default() += 1;
                }
            }
        }
        used.iter().filter_map(|(n, i)| Some((n, near.get(i)?))).for_each(|(n, c)| println!("{c:7} {n}"));
    }
    let camera = Camera { eye, at, wide: 90.0 };
    let paint = |m: usize, uv, size| {
        let l = &looks[m];
        (l.clear || l.is_there(uv)).then(|| {
            let [r, g, b] = l.at(uv, size).colour.to_array();
            [r, g, b, if l.clear { l.density(uv, size) } else { 1.0 }]
        })
    };
    let sorts: Vec<Sort> = looks.iter().map(|l| Sort { both_sides: l.both_sides, over: l.clear }).collect();
    let mips = draw(&things, &sorts, &paint, &camera, (2 * WIDE, 2 * HIGH)).mips();
    save(&mips[1], &file)
}
