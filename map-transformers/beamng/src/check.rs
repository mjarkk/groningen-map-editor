//! Looks whether a finished level is whole, fits in the game, and is hit in the same places as the map that it is made of.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use glam::{DVec3, Vec3, Vec3A};
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::cdae::{Model, Vertex};
use crate::rays::{Grid, Tree};
use crate::split::{self, Cell, Soup, What, cell_of, corner, placed};
use crate::store::{LEVEL, Map, stem};
use crate::view::{Besides, all_items, json, loaded, materials, numbers, off, weight};
use crate::{HELP, build, solid};

/// Metres between two places that are looked at.
const STEP: f32 = 0.25;
/// Metres that it may be off under a wheel, and elsewhere.
const ROAD: f32 = 0.02;
const REST: f32 = 0.06;
/// The part of all places on hard things such as roads and roofs, on natural ground, and along lanes that may be off by
/// more. It is never nothing: a ray down on the top of a fence or guard rail hits it, or misses it by a hair.
const MOST: [f64; 3] = [0.0007, 0.0005, 0.0005];

#[derive(Default)]
struct Faults(Vec<String>);

impl Faults {
    fn add(&mut self, text: String) {
        self.0.push(text);
    }
}

fn files(level: &Path, faults: &mut Faults) -> Result<()> {
    let mut items = vec![];
    all_items(&level.join("main"), &mut items)?;
    let index = json(level.join("art/map/stream.json"))?;
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let number = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
    let shape = |l: &Value| l["shapeName"].as_str().unwrap_or("").to_owned();

    // The folders are the groups of the scene.
    let mut names = HashSet::new();
    let groups: HashSet<&str> =
        items.iter().filter(|l| l["class"] == "SimGroup").filter_map(|l| l["name"].as_str()).collect();
    let mut ids = HashSet::new();
    for l in &items {
        let parent = l["__parent"].as_str().unwrap_or("");
        if l["name"] != "MissionGroup" && !groups.contains(parent) {
            faults.add(format!("an object is in the group {parent}, which is not there"));
        }
        if let Some(name) = l["name"].as_str().filter(|n| !n.is_empty())
            && !names.insert(name.to_lowercase())
        {
            faults.add(format!("two objects are called {name}"));
        }
        if let Some(id) = l["persistentId"].as_str().filter(|id| !ids.insert(id.to_owned())) {
            faults.add(format!("two objects have the id {id}"));
        }
    }

    // Everything that the script loads.
    let mut wanted: BTreeSet<String> = items.iter().filter(|l| l["class"] == "TSStatic").map(shape).collect();
    let mut units: Vec<(String, u64, Option<(u64, u64)>)> = vec![];
    for u in list(&index["near"]) {
        units.push((u["file"].as_str().unwrap_or("").into(), number(&u, "count"), Some((number(&u, "slots"), number(&u, "triangles")))));
    }
    for u in list(&index["classes"]).iter().flat_map(|c| list(&c["units"])) {
        units.push((u["file"].as_str().unwrap_or("").into(), number(&u, "count"), None));
    }
    let read: Vec<(Vec<String>, Vec<String>)> = units
        .par_iter()
        .map(|(file, count, _)| -> Result<_> {
            let text = fs::read_to_string(level.join(file)).with_context(|| file.clone())?;
            let mut wrong = vec![];
            let lines: Vec<Value> = text.lines().map(serde_json::from_str).collect::<Result<_, _>>()?;
            if lines.len() as u64 != *count {
                wrong.push(format!("{file} has {} objects, not {count}", lines.len()));
            }
            if lines.iter().any(|l| numbers(&l["position"]).len() != 3) {
                wrong.push(format!("{file} has an object without a place"));
            }
            let models = lines.iter().filter(|l| l["class"] == "TSStatic");
            Ok((models.map(shape).collect(), wrong))
        })
        .collect::<Result<_>>()?;
    let mut single: Vec<String> = vec![];
    for v in ["middle", "coarse", "pins"].iter().flat_map(|k| list(&index[*k])) {
        for o in list(&v["objects"]) {
            single.push(shape(&serde_json::from_str(o.as_str().unwrap_or(""))?));
        }
    }
    wanted.extend(single);
    for (shapes, wrong) in &read {
        wanted.extend(shapes.iter().cloned());
        faults.0.extend(wrong.iter().cloned());
    }

    let mut known = HashMap::new();
    materials(&level.join("art"), &mut known)?;
    let wanted: Vec<String> = wanted.into_iter().collect();
    let models: Vec<Result<(usize, usize, Vec<String>)>> = wanted
        .par_iter()
        .map(|name| {
            let path = level.join(name.strip_prefix(LEVEL).unwrap_or(name));
            let model = Model::read(&fs::read(&path).with_context(|| format!("{name} is not there"))?)
                .with_context(|| format!("{name} cannot be read"))?;
            for s in model.levels.iter().flat_map(|l| &l.surfaces) {
                if s.indices.iter().any(|i| *i as usize >= s.vertices.len()) {
                    bail!("{name} has a triangle with a corner that is not there");
                }
                if s.vertices.iter().any(|v| !v.pos.is_finite() || !v.normal.is_finite() || !v.uv.is_finite()) {
                    bail!("{name} has a corner that is nowhere");
                }
            }
            Ok((model.materials.len(), model.triangles(), model.materials.clone()))
        })
        .collect();
    let mut sizes: HashMap<&str, (u64, u64)> = HashMap::new();
    let mut used: BTreeSet<String> = BTreeSet::new();
    for (name, m) in wanted.iter().zip(models) {
        match m {
            Ok((slots, triangles, own)) => {
                sizes.insert(name, (slots as u64, triangles as u64));
                used.extend(own);
            }
            Err(e) => faults.add(format!("{e:#}")),
        }
    }
    for ((file, _, told), (shapes, _)) in units.iter().zip(&read) {
        // Of the repeated ones a copy is always there.
        let own = shapes.iter().filter(|s| !s.contains("/art/map/props/"));
        let own = own.filter_map(|s| sizes.get(s.as_str())).fold((0, 0), |a, s| (a.0 + s.0, a.1 + s.1));
        if told.is_some_and(|t| t != own) {
            faults.add(format!("{file} costs {own:?}, the list says {told:?}"));
        }
    }
    let there = |path: &str| {
        let own = path.strip_prefix(LEVEL).map(|p| level.join(p));
        own.is_none_or(|p| {
            let dds = PathBuf::from(format!("{}.dds", stem(&p.to_string_lossy())));
            p.is_file() || dds.is_file()
        })
    };
    for name in known.iter().filter(|(_, m)| m["class"] != "Material").map(|(name, _)| name) {
        faults.add(format!("the game ignores the material {name}: it has no class"));
    }
    for name in &used {
        let Some(m) = known.get(name) else {
            faults.add(format!("the material {name} is not there"));
            continue;
        };
        // The game takes the holes from this picture only: leaves without it are green rectangles.
        if m["alphaTest"] == true && m["Stages"][0]["opacityMap"].as_str().is_none_or(str::is_empty) {
            faults.add(format!("{name} has holes, but no opacityMap"));
        }
        for (k, v) in list(&m["Stages"]).iter().filter_map(Value::as_object).flatten() {
            if let Some(path) = v.as_str().filter(|_| k.ends_with("Map"))
                && !there(path)
            {
                faults.add(format!("{name} needs {path}, which is not there"));
            }
        }
    }
    println!("{} objects at the start, {} models, {} materials", items.len(), wanted.len(), used.len());

    // How far everything is there in full, from the middle of every square.
    let side = index["side"].as_f64().context("side")?;
    let near = list(&index["near"]);
    let besides = Besides::new(&index)?;
    let budget = weight(&index["budget"]).map(|v| v as i64);
    let mut reach: Vec<(f64, i64, i64, u64)> = near
        .par_iter()
        .map(|c| {
            let (x, y) = (c["x"].as_i64().unwrap_or(0), c["y"].as_i64().unwrap_or(0));
            let (px, py) = ((x as f64 + 0.5) * side, (y as f64 + 0.5) * side);
            let mut others: Vec<(f64, &Value)> = near
                .iter()
                .map(|u| (off(&numbers(&u["box"]), px, py), u))
                .collect();
            others.sort_by(|a, b| a.0.total_cmp(&b.0));
            let taken = besides.at(px, py);
            let mut left = [0, 1].map(|i| budget[i] - taken[i] as i64);
            let first = others.iter().find(|(_, u)| {
                let own = weight(u);
                left = [0, 1].map(|i| left[i] - own[i] as i64);
                left.iter().any(|l| *l < 0)
            });
            (first.map_or(f64::INFINITY, |f| f.0), x, y, taken[0])
        })
        .collect();
    reach.sort_by(|a, b| a.0.total_cmp(&b.0));
    if let (Some(least), Some(half)) = (reach.first(), reach.get(reach.len() / 2)) {
        println!(
            "full detail up to {:.0} m at least (square {} {}), {:.0} m in half of the squares",
            least.0, least.1, least.2, half.0
        );
        println!("at most {} places for materials taken besides the squares", reach.iter().map(|r| r.3).max().unwrap_or(0));
        if least.0 < 300.0 {
            faults.add(format!("full detail ends at {:.0} m in square {} {}", least.0, least.1, least.2));
        }
    }
    let first = numbers(&near.first().context("no squares")?["box"]);
    loaded(level, DVec3::new(first[0], first[1], 0.0), "")?;
    Ok(())
}

/// Places in one square where the level is not hit as the map is.
#[derive(Default)]
struct Compared {
    /// On roads, on other ground and along lanes: places, and those that are too far off.
    places: [usize; 3],
    off: [usize; 3],
    walls: (usize, usize),
    worst: Vec<(f32, [f64; 3], &'static str, u32)>,
}

struct Lane {
    from: DVec3,
    to: DVec3,
    wide: f64,
}

fn compare(map: &Map, original: &Soup, own: &Tree, at: DVec3, lanes: &[Lane]) -> Compared {
    let tree = original.tree();
    let mut out = Compared::default();
    let wide = (solid::SIDE as f32 / STEP) as usize;
    let mut note = |kind: usize, off: f32, place: Vec3A, most: f32, text, triangle| {
        out.places[kind] += 1;
        if off > most {
            out.off[kind] += 1;
            out.worst.push((off, (at + Vec3::from(place).as_dvec3()).to_array(), text, original.owner[triangle as usize]));
        }
    };
    let ground = |i: u32| map.materials[original.materials[i as usize] as usize].ground.as_str();
    let up = |i: u32| {
        let t = original.triangle(i as usize).map(|v| v.pos);
        (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero().z
    };
    for n in 0..wide / 64 {
        let from = Vec3A::new(0.5 * STEP, (n as f32 * 64.0 + 0.5) * STEP, 500.0);
        let g = Grid { from, right: Vec3A::X * STEP, down: Vec3A::Y * STEP, along: Vec3A::NEG_Z, far: 700.0, wide, high: 64 };
        let (a, b) = (tree.grid(&g, |_| true), own.grid(&g, |_| true));
        for (i, (a, b)) in a.iter().zip(&b).enumerate() {
            let place = from + g.right * (i % wide) as f32 + g.down * (i / wide) as f32;
            let Some(a) = a else { continue };
            if up(a.triangle) < 0.8 {
                continue;
            }
            let soft = solid::NATURAL.contains(&ground(a.triangle));
            // Beside an edge a hair decides which side is hit.
            let off = b.as_ref().map_or(99.0, |b| (b.far - a.far).abs());
            let place = place - Vec3A::Z * a.far;
            match soft {
                false => note(0, off, place, ROAD, "road", a.triangle),
                true => note(1, off, place, REST, "ground", a.triangle),
            }
        }
    }
    for l in lanes {
        let along = l.to - l.from;
        let long = along.truncate().length();
        let across = DVec3::new(-along.y, along.x, 0.0) / long.max(1e-6);
        for i in 0..(long / 0.5) as usize {
            for side in [-0.4, -0.2, 0.0, 0.2, 0.4] {
                let p = l.from + along * (i as f64 * 0.5 / long) + across * (side * l.wide) + DVec3::Z;
                let p = (p - at).as_vec3a();
                if p.x < 0.0 || p.y < 0.0 || p.x > solid::SIDE as f32 || p.y > solid::SIDE as f32 {
                    continue;
                }
                let down = |t: &Tree| t.cast(p, Vec3A::NEG_Z, 3.0, |_| true);
                if let Some(a) = down(&tree) {
                    let off = down(own).map_or(99.0, |b| (b.far - a.far).abs());
                    note(2, off, p - Vec3A::Z * a.far, ROAD, "lane", a.triangle);
                }
            }
        }
    }
    // Whether a car still bumps into walls.
    for i in (0..original.len()).step_by(7) {
        let t = original.triangle(i).map(|v| v.pos);
        let out_ = (t[1] - t[0]).cross(t[2] - t[0]);
        let n = out_.normalize_or_zero();
        if out_.length() < 1.0 || n.z.abs() > 0.3 {
            continue;
        }
        let from = (t[0] + t[1] + t[2]) / 3.0 + n * 0.5;
        out.walls.0 += 1;
        if own.cast(from.into(), (-n).into(), 0.8, |_| true).is_none() {
            out.walls.1 += 1;
            out.worst.push((0.0, (at + from.as_dvec3()).to_array(), "wall", original.owner[i]));
        }
    }
    out
}

/// Square metres that a square may have without a collision of its own.
const SPLINTER: f32 = 5.0;

fn hits(level: &Path, map: &Map, faults: &mut Faults) -> Result<()> {
    let mut solids = vec![];
    all_items(&level.join("main/MissionGroup/map_stream"), &mut solids)?;
    let mut state = level.as_os_str().to_owned();
    state.push(".state");
    let work = build::Work { out: level.to_owned(), state: PathBuf::from(state) };
    let bounds = build::bounds(map, &work)?;
    let split = split::split(map, &bounds);
    let mut squares: BTreeMap<Cell, Vec<&split::Placed>> = BTreeMap::new();
    for p in split.once.iter().chain(&split.props) {
        if p.object.text("collisionType") == Some("None") {
            continue;
        }
        let [x0, y0, x1, y1] = placed(&bounds[p.shape], &p.at);
        let (low, high) = (cell_of(x0, y0, solid::SIDE), cell_of(x1, y1, solid::SIDE));
        for c in (low.0..=high.0).flat_map(|x| (low.1..=high.1).map(move |y| (x, y))) {
            squares.entry(c).or_default().push(p);
        }
    }
    let shapes: BTreeSet<usize> = squares.values().flatten().map(|p| p.shape).collect();
    let meshes = map.meshes(&shapes)?;
    let mut lanes: HashMap<Cell, Vec<Lane>> = HashMap::new();
    for o in map.objects.iter().filter(|o| o.class == "DecalRoad") {
        for n in o.nodes.windows(2) {
            let place = |n: &[f64; 4]| DVec3::new(n[0], n[1], n[2]);
            let (from, to) = (place(&n[0]), place(&n[1]));
            let ends = [cell_of(from.x, from.y, solid::SIDE), cell_of(to.x, to.y, solid::SIDE)];
            for c in ends.into_iter().collect::<BTreeSet<_>>() {
                lanes.entry(c).or_default().push(Lane { from, to, wide: n[0][3].min(n[1][3]) });
            }
        }
    }
    let own: HashMap<Cell, String> = solids
        .iter()
        .filter(|l| l["class"] == "TSStatic")
        .filter_map(|l| {
            let p = numbers(&l["position"]);
            Some((cell_of(p[0] + 1.0, p[1] + 1.0, solid::SIDE), l["shapeName"].as_str()?.strip_prefix(LEVEL)?.to_owned()))
        })
        .collect();
    let all: Vec<Compared> = squares
        .par_iter()
        .map(|(cell, list)| -> Result<Compared> {
            let at = corner(*cell, solid::SIDE);
            let mut soup = Soup::default();
            for p in list {
                soup.add(map, p, p.shape as u32, &meshes[&p.shape], (at, solid::SIDE), What::Hit);
            }
            if soup.len() == 0 {
                return Ok(Compared::default());
            }
            let Some(file) = own.get(cell) else {
                // Splinters of what belongs to the square beside it.
                let area = |i: usize| {
                    let t = soup.triangle(i).map(|v| v.pos);
                    (t[1] - t[0]).cross(t[2] - t[0]).length() / 2.0
                };
                let all: f32 = (0..soup.len()).map(area).sum();
                if all < SPLINTER {
                    return Ok(Compared::default());
                }
                bail!("nothing to hit in {cell:?}, where there are {all:.1} m2");
            };
            let model = Model::read(&fs::read(level.join(file))?)?;
            let surfaces = model.levels.iter().filter(|l| l.size < 0).flat_map(|l| &l.surfaces);
            let corner_ = |s: &crate::cdae::Surface, i: &u32| -> Vertex { s.vertices[*i as usize] };
            let corners: Vec<Vec3A> =
                surfaces.flat_map(|s| s.indices.iter().map(move |i| corner_(s, i).pos.into())).collect();
            let none = vec![];
            let lanes = lanes.get(cell).unwrap_or(&none);
            Ok(compare(map, &soup, &Tree::new(corners.into_iter()), at, lanes))
        })
        .collect::<Result<_>>()?;
    let mut worst: Vec<_> = all.iter().flat_map(|c| &c.worst).collect();
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (i, (name, most)) in ["on roads and roofs", "on natural ground", "along lanes"].iter().zip(MOST).enumerate() {
        let sum = |f: &dyn Fn(&Compared) -> usize| all.iter().map(f).sum::<usize>();
        let (places, off) = (sum(&|c| c.places[i]), sum(&|c| c.off[i]));
        let part = off as f64 / places.max(1) as f64;
        println!("collision {name}: {places} places, {off} ({:.4} %) off by more than {} cm", part * 100.0, [ROAD, REST, ROAD][i] * 100.0);
        if part > most {
            faults.add(format!("too much of the collision {name} is off: {:.4} %", part * 100.0));
        }
    }
    let walls = all.iter().fold((0, 0), |a, c| (a.0 + c.walls.0, a.1 + c.walls.1));
    println!("walls: {} places, {} ({:.3} %) are no longer hit", walls.0, walls.1, 100.0 * walls.1 as f64 / walls.0.max(1) as f64);
    let list: Vec<Value> = worst.iter().map(|(off, at, kind, shape)| json!({"off": off, "at": at, "kind": kind, "model": map.shapes[*shape as usize].name})).collect();
    fs::create_dir_all(&work.state)?;
    fs::write(work.state.join("collision.json"), serde_json::to_vec(&list)?)?;
    Ok(())
}

pub fn make(mut args: impl Iterator<Item = String>) -> Result<()> {
    let level = PathBuf::from(args.next().context(HELP)?);
    let mut faults = Faults::default();
    files(&level, &mut faults)?;
    if let Some(map) = args.next() {
        hits(&level, &Map::read(map.as_ref())?, &mut faults)?;
    }
    faults.0.iter().take(40).for_each(|f| println!("ERROR {f}"));
    println!("{} errors", faults.0.len());
    if faults.0.is_empty() { Ok(()) } else { bail!("the level is not good") }
}
