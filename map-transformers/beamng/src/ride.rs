//! Follows both wheel tracks of every lane and looks for bumps, over the map and over what the game loads, so that it
//! shows which of the two made them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use glam::{DVec3, Vec3A};
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::cdae::Model;
use crate::rays::Tree;
use crate::split::{self, Cell, Soup, What, cell_of, corner, placed};
use crate::store::{LEVEL, Map};
use crate::view::{all_items, numbers};
use crate::{HELP, build, solid};

/// Metres between two places along a track.
const STEP: f64 = 0.1;
/// Half the distance between the wheels of an axle, and the least width of a lane.
const TRACK: f64 = 0.75;
const LANE: f64 = 3.2;
/// A wheel rolls over what is shorter than this; metres over which the height is averaged.
const ROLL: usize = 10;
/// 100 km/h.
const SPEED: f32 = 27.8;
/// Metres a second per second up or down at that speed that count, and metres of a step.
const HARD: f32 = 5.0;
const EDGE: f32 = 0.015;
/// Higher than this at once is no bump but something that stands in the lane, or the end of the road.
const WALL: f32 = 0.25;
/// Metres along the road within which it is one bump.
const TOGETHER: f64 = 6.0;

#[derive(Clone, Copy)]
struct Seen {
    map: f32,
    level: f32,
    owner: u32,
}

const NOTHING: Seen = Seen { map: f32::NAN, level: f32::NAN, owner: u32::MAX };

struct Line {
    road: usize,
    points: Vec<DVec3>,
}

struct Bump {
    at: DVec3,
    road: usize,
    along: f64,
    /// Of the map and of the level: the hardest push, and the highest step.
    push: [f32; 2],
    edge: [f32; 2],
    hole: bool,
    wall: bool,
    owners: BTreeSet<u32>,
}

/// The road's line moved sideways as one line: moved piece by piece, a track would jump at every bend, and on a slope
/// or beside a kerb such a jump looks like a bump.
fn beside(nodes: &[DVec3], side: f64) -> Vec<DVec3> {
    let across = |a: DVec3, b: DVec3| (b - a).truncate().normalize().perp();
    (0..nodes.len())
        .map(|i| {
            let before = (i > 0).then(|| across(nodes[i - 1], nodes[i]));
            let after = (i + 1 < nodes.len()).then(|| across(nodes[i], nodes[i + 1]));
            let (before, after) = (before.or(after).unwrap(), after.or(before).unwrap());
            let middle = (before + after).normalize_or(after);
            nodes[i] + (middle * side / middle.dot(after).max(0.5)).extend(0.0)
        })
        .collect()
}

fn lines(map: &Map) -> Vec<Line> {
    let mut out = vec![];
    for (road, o) in map.objects.iter().enumerate().filter(|(_, o)| o.class == "DecalRoad" && o.nodes.len() > 1) {
        let wide = o.nodes.iter().map(|n| n[3]).fold(f64::MAX, f64::min);
        let lanes = (wide / LANE).floor().max(1.0) as usize;
        let one = wide / lanes as f64;
        let mut nodes: Vec<DVec3> = o.nodes.iter().map(|n| DVec3::new(n[0], n[1], n[2])).collect();
        nodes.dedup_by(|b, a| (*b - *a).truncate().length() < 0.01);
        if nodes.len() < 2 {
            continue;
        }
        for lane in 0..lanes {
            let middle = (lane as f64 + 0.5) * one - wide / 2.0;
            for side in [middle - TRACK, middle + TRACK] {
                let track = beside(&nodes, side);
                let mut points = vec![];
                let mut rest = 0.0;
                for n in track.windows(2) {
                    let long = (n[1] - n[0]).truncate().length();
                    if long < 1e-6 {
                        continue;
                    }
                    let along = (n[1] - n[0]) / long;
                    let mut s = rest;
                    while s < long {
                        points.push(n[0] + along * s);
                        s += STEP;
                    }
                    rest = s - long;
                }
                out.push(Line { road, points });
            }
        }
    }
    out
}

/// The push at every place of a track, after the wheel has rolled over what is short.
fn pushes(z: &[f32]) -> Vec<f32> {
    let mut sum = vec![0f64; z.len() + 1];
    z.iter().enumerate().for_each(|(i, v)| sum[i + 1] = sum[i] + f64::from(*v));
    let mean = |i: usize| ((sum[i + ROLL] - sum[i]) / ROLL as f64) as f32;
    let mut out = vec![0.0; z.len()];
    let d = ROLL as f32 * STEP as f32;
    for i in ROLL * 3 / 2..z.len().saturating_sub(ROLL * 3 / 2 + 1) {
        let m = i - ROLL / 2;
        out[i] = (mean(m + ROLL) - 2.0 * mean(m) + mean(m - ROLL)) / (d * d) * SPEED * SPEED;
    }
    out
}

fn bumps(line: &Line, seen: &[Seen], out: &mut Vec<Bump>) {
    // In stretches where the road is there.
    let mut from = 0;
    while from < seen.len() {
        let there = |s: &Seen| s.map.is_finite() && s.level.is_finite();
        let mut long = seen[from..].iter().take_while(|s| there(s)).count();
        let jump = |i: &usize| [seen[from + i].map - seen[from + i - 1].map, seen[from + i].level - seen[from + i - 1].level].iter().any(|d| d.abs() > WALL);
        let wall = (1..long).find(jump);
        long = wall.unwrap_or(long);
        let own = &seen[from..from + long];
        let mut note = |i: usize, push: [f32; 2], edge: [f32; 2], hole: bool, wall: bool| {
            let owners = seen[(from + i).saturating_sub(4)..(from + i + 5).min(seen.len())].iter().map(|s| s.owner).collect();
            out.push(Bump { at: line.points[(from + i).min(line.points.len() - 1)], road: line.road, along: (from + i) as f64 * STEP, push, edge, hole, wall, owners });
        };
        let z = [own.iter().map(|s| s.map).collect::<Vec<f32>>(), own.iter().map(|s| s.level).collect()];
        let push = [pushes(&z[0]), pushes(&z[1])];
        for i in 0..long {
            let p = [push[0][i].abs(), push[1][i].abs()];
            let edge = [0, 1].map(|n| {
                if i < 5 || i + 7 > long {
                    return 0.0;
                }
                let slope = (z[n][i - 1] - z[n][i - 5] + z[n][i + 6] - z[n][i + 2]) / 8.0;
                (z[n][i + 2] - z[n][i] - 2.0 * slope).abs()
            });
            if p[0].max(p[1]) > HARD || edge[0].max(edge[1]) > EDGE {
                note(i, p, edge, false, false);
            }
        }
        if from + long < seen.len() && long > 0 {
            note(long - 1, [0.0; 2], [0.0; 2], wall.is_none(), wall.is_some());
        }
        from += long + usize::from(wall.is_none());
    }
}

pub fn make(mut args: impl Iterator<Item = String>) -> Result<()> {
    let (level, map) = (PathBuf::from(args.next().context(HELP)?), args.next().context(HELP)?);
    let list = args.next().context(HELP)?;
    let map = Map::read(Path::new(&map))?;
    let mut state = level.as_os_str().to_owned();
    state.push(".state");
    let work = build::Work { out: level.clone(), state: PathBuf::from(state) };
    let bounds = build::bounds(&map, &work)?;
    let split = split::split(&map, &bounds);

    let lines = lines(&map);
    let mut wanted: BTreeMap<Cell, Vec<(u32, u32)>> = BTreeMap::new();
    for (l, line) in lines.iter().enumerate() {
        for (i, p) in line.points.iter().enumerate() {
            wanted.entry(cell_of(p.x, p.y, solid::SIDE)).or_default().push((l as u32, i as u32));
        }
    }
    let mut squares: BTreeMap<Cell, Vec<&split::Placed>> = BTreeMap::new();
    for p in split.once.iter().chain(&split.props) {
        if p.object.text("collisionType") == Some("None") {
            continue;
        }
        let [x0, y0, x1, y1] = placed(&bounds[p.shape], &p.at);
        let (low, high) = (cell_of(x0, y0, solid::SIDE), cell_of(x1, y1, solid::SIDE));
        for c in (low.0..=high.0).flat_map(|x| (low.1..=high.1).map(move |y| (x, y))).filter(|c| wanted.contains_key(c)) {
            squares.entry(c).or_default().push(p);
        }
    }
    let mut solids = vec![];
    all_items(&level.join("main/MissionGroup/map_stream"), &mut solids)?;
    let files: HashMap<Cell, String> = solids
        .iter()
        .filter(|l| l["class"] == "TSStatic")
        .filter_map(|l| {
            let p = numbers(&l["position"]);
            Some((cell_of(p[0] + 1.0, p[1] + 1.0, solid::SIDE), l["shapeName"].as_str()?.strip_prefix(LEVEL)?.to_owned()))
        })
        .collect();

    let cells: Vec<(&Cell, &Vec<&split::Placed>)> = squares.iter().collect();
    let mut seen: Vec<Vec<Seen>> = lines.iter().map(|l| vec![NOTHING; l.points.len()]).collect();
    // In parts, or the models do not fit in memory.
    for part in cells.chunks(24) {
        let shapes: BTreeSet<usize> = part.iter().flat_map(|(_, l)| l.iter()).map(|p| p.shape).collect();
        let meshes = map.meshes(&shapes)?;
        let found = part.par_iter().map(|(cell, list)| -> Result<Vec<Seen>> {
            let at = corner(**cell, solid::SIDE);
            let mut soup = Soup::default();
            for p in *list {
                soup.add(&map, p, p.shape as u32, &meshes[&p.shape], (at, solid::SIDE), What::Hit);
            }
            let tree = soup.tree();
            let corners: Vec<Vec3A> = match files.get(cell) {
                Some(f) => {
                    let model = Model::read(&fs::read(level.join(f))?)?;
                    let own = model.levels.iter().filter(|l| l.size < 0).flat_map(|l| &l.surfaces);
                    own.flat_map(|s| s.indices.iter().map(|i| s.vertices[*i as usize].pos.into())).collect()
                }
                None => vec![],
            };
            let own = Tree::new(corners.into_iter());
            Ok(wanted[cell]
                .par_iter()
                .map(|(l, i)| {
                    let world = lines[*l as usize].points[*i as usize] + DVec3::Z;
                    let p = (world - at).as_vec3a();
                    let down = |t: &Tree| t.cast(p, Vec3A::NEG_Z, 3.0, |_| true);
                    let (a, b) = (down(&tree), down(&own));
                    let z = |far: f32| world.z as f32 - far;
                    Seen {
                        map: a.as_ref().map_or(f32::NAN, |h| z(h.far)),
                        level: b.map_or(f32::NAN, |h| z(h.far)),
                        owner: a.map_or(u32::MAX, |h| soup.owner[h.triangle as usize]),
                    }
                })
                .collect())
        });
        for ((cell, _), found) in part.iter().zip(found.collect::<Vec<_>>()) {
            for ((l, i), s) in wanted[cell].iter().zip(found?) {
                seen[*l as usize][*i as usize] = s;
            }
        }
    }

    let mut all: Vec<Bump> = lines
        .par_iter()
        .zip(&seen)
        .flat_map_iter(|(line, seen)| {
            let mut out = vec![];
            bumps(line, seen, &mut out);
            out
        })
        .collect();
    all.sort_by(|a, b| (a.road, a.along).partial_cmp(&(b.road, b.along)).unwrap_or(std::cmp::Ordering::Equal));
    let mut together: Vec<(Bump, f64)> = vec![];
    for b in all {
        match together.last_mut() {
            Some((own, last)) if own.road == b.road && b.along - *last < TOGETHER => {
                *last = b.along;
                let hardness = |b: &Bump| b.push[1].max(b.edge[1] * 300.0);
                if hardness(&b) > hardness(own) {
                    own.at = b.at;
                }
                for n in 0..2 {
                    own.push[n] = own.push[n].max(b.push[n]);
                    own.edge[n] = own.edge[n].max(b.edge[n]);
                }
                own.hole |= b.hole;
                own.wall |= b.wall;
                own.owners.extend(b.owners);
            }
            _ => {
                let last = b.along;
                together.push((b, last));
            }
        }
    }
    let round = |v: f32, n: f32| (v * n).round() / n;
    let mut out: Vec<Value> = together
        .iter()
        .map(|(b, last)| {
            let o = &map.objects[b.road];
            let names: Vec<&str> = b.owners.iter().filter_map(|o| Some(map.shapes.get(*o as usize)?.name.rsplit('/').next().unwrap_or(""))).collect();
            json!({
                "at": b.at.to_array().map(|v| (v * 10.0).round() / 10.0), "long": ((last - b.along) * 10.0).round() / 10.0,
                "push_map": round(b.push[0], 10.0), "push_level": round(b.push[1], 10.0),
                "step_map": round(b.edge[0], 1000.0), "step_level": round(b.edge[1], 1000.0),
                "hole": b.hole, "wall": b.wall, "models": names, "road": o.name, "one_way": o.fields.get("oneWay"),
                "wide": o.nodes.iter().map(|n| n[3]).fold(f64::MAX, f64::min),
            })
        })
        .collect();
    let worst = |v: &Value| v["push_level"].as_f64().unwrap_or(0.0).max(v["step_level"].as_f64().unwrap_or(0.0) * 300.0);
    out.sort_by(|a, b| worst(b).total_cmp(&worst(a)));
    let long: usize = lines.iter().map(|l| l.points.len()).sum();
    println!("{:.0} km of wheel tracks, {} bumps", long as f64 * STEP / 1000.0, out.len());
    fs::write(list, serde_json::to_vec(&out)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_does_not_jump_at_a_bend() {
        let nodes = [DVec3::ZERO, DVec3::new(20.0, 0.0, 0.5), DVec3::new(38.0, 9.0, 1.0)];
        let track = beside(&nodes, 1.5);
        for (n, t) in nodes.windows(2).zip(track.windows(2)) {
            let along = (n[1] - n[0]).truncate().normalize();
            for (n, t) in n.iter().zip(t) {
                assert!(((*t - *n).truncate().dot(along.perp()) - 1.5).abs() < 1e-9);
            }
        }
    }
}
