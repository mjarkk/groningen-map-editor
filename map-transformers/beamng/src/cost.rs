//! Counts what the game has to draw in one frame at a place, in the picture itself and in the four shadow maps.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use glam::DVec3;
use rayon::prelude::*;
use serde_json::Value;

use crate::HELP;
use crate::cdae::Model;
use crate::mesh::SCREEN;
use crate::store::LEVEL;
use crate::view::{all_items, loaded, numbers};

struct Size {
    middle: DVec3,
    half: DVec3,
    /// Pixels, triangles, draws.
    levels: Vec<(i32, usize, usize)>,
}

#[derive(Default, Clone)]
struct Sum {
    objects: usize,
    seen: usize,
    draws: usize,
    triangles: usize,
    shadow_draws: usize,
    shadow_triangles: [usize; 4],
}

fn kind(shape: &str) -> &'static str {
    ["near", "far", "props", "solid"].into_iter().find(|k| shape.contains(&format!("/map/{k}/"))).unwrap_or("other")
}

pub fn count(mut args: impl Iterator<Item = String>) -> Result<()> {
    let mut next = || args.next().context(HELP);
    let level = PathBuf::from(next()?);
    let place = |text: String| -> Result<DVec3> {
        let all: Vec<f64> = text.split(',').map(str::parse).collect::<Result<_, _>>()?;
        Ok(DVec3::from(<[f64; 3]>::try_from(all).ok().context(HELP)?))
    };
    let (eye, at) = (place(next()?)?, place(next()?)?);
    let mut lines = vec![];
    all_items(&level.join("main"), &mut lines)?;
    let shadows = lines.iter().find_map(|l| l["shadowDistance"].as_f64()).unwrap_or(400.0);
    lines.retain(|l| l["__parent"] != "map_stream");
    lines.extend(loaded(&level, eye, "")?);
    println!("{} bodies of water", lines.iter().filter(|l| l["class"] == "WaterBlock").count());
    lines.retain(|l| l["class"] == "TSStatic");
    let name = |l: &Value| l["shapeName"].as_str().unwrap_or("").to_owned();
    let names: HashSet<String> = lines.iter().map(name).collect();
    let sizes: HashMap<String, Size> = names
        .into_par_iter()
        .map(|n| {
            let path = level.join(n.strip_prefix(LEVEL).unwrap_or(&n));
            let model = Model::read(&fs::read(&path).with_context(|| n.clone())?)?;
            let all = || model.levels.iter().flat_map(|l| &l.surfaces).flat_map(|s| &s.vertices).map(|v| v.pos.as_dvec3());
            let (low, high) = all().fold((DVec3::MAX, DVec3::MIN), |(a, b), p| (a.min(p), b.max(p)));
            let drawn = model.levels.iter().filter(|l| l.size >= 0);
            let levels = drawn.map(|l| (l.size, l.surfaces.iter().map(|s| s.indices.len() / 3).sum(), l.surfaces.len()));
            Ok((n, Size { middle: (low + high) / 2.0, half: (high - low) / 2.0, levels: levels.collect() }))
        })
        .collect::<Result<_>>()?;

    let ahead = (at - eye).normalize();
    let right = ahead.cross(DVec3::Z).normalize();
    let up = right.cross(ahead);
    let (wide, high) = (32.5f64.to_radians().tan(), 32.5f64.to_radians().tan() * 1440.0 / 3440.0);
    let inside = |p: DVec3, r: f64| {
        let q = p - eye;
        let (x, y, z) = (q.dot(right).abs(), q.dot(up).abs(), q.dot(ahead));
        z > -r && x * wide.atan().cos() - z * wide.atan().sin() < r && y * high.atan().cos() - z * high.atan().sin() < r
    };
    // As the engine divides the distance: mostly by ratio, a bit evenly.
    let split = |i: f64| 0.91 * 0.1 * (shadows / 0.1).powf(i / 4.0) + 0.09 * shadows * i / 4.0;
    let sun = DVec3::new(0.35, -0.6, 0.72).normalize();
    let slices = [0.0, 1.0, 2.0, 3.0].map(|i| {
        let (from, to) = (if i == 0.0 { 0.1 } else { split(i) }, split(i + 1.0));
        let middle = eye + ahead * (from + to) / 2.0;
        (middle, ((to - from) / 2.0).hypot(to * wide.hypot(high)))
    });
    let mut sums: BTreeMap<String, Sum> = BTreeMap::new();
    for l in &lines {
        let shape = name(l);
        let size = &sizes[&shape];
        let p = numbers(&l["position"]);
        let scale = numbers(&l["scale"]).into_iter().fold(0.0, f64::max);
        let scale = if scale == 0.0 { 1.0 } else { scale };
        let radius = size.half.length() * scale;
        let flat = l["rotationMatrix"].is_null();
        let middle = DVec3::new(p[0], p[1], p[2]) + if flat { size.middle * scale } else { DVec3::Z * size.middle.z * scale };
        let far = ((middle - eye).abs() - size.half * scale).max(DVec3::ZERO).length().max(0.1);
        let pixels = f64::from(SCREEN) * radius / far;
        let own = size.levels.iter().find(|q| f64::from(q.0) <= pixels);
        for key in [kind(&shape).to_owned(), "all".to_owned()] {
            let s = sums.entry(key).or_default();
            s.objects += 1;
            let Some((_, triangles, draws)) = own else { continue };
            if inside(middle, radius) {
                s.seen += 1;
                s.draws += draws;
                s.triangles += triangles;
            }
            for (i, (c, r)) in slices.iter().enumerate() {
                let q = middle - *c;
                if (q - sun * q.dot(sun)).length() < r + radius {
                    s.shadow_draws += draws;
                    s.shadow_triangles[i] += triangles;
                }
            }
        }
    }
    println!("{:6} {:>8} {:>8} {:>8} {:>10} {:>9} {:>32}", "", "objects", "in view", "draws", "triangles", "shadows", "triangles in the 4 shadow maps");
    for (k, s) in &sums {
        let m = |n: usize| n as f64 / 1e6;
        let [a, b, c, d] = s.shadow_triangles.map(m);
        println!("{k:6} {:8} {:8} {:8} {:8.2} M {:9} {a:7.2}{b:7.2}{c:7.2}{d:7.2} M", s.objects, s.seen, s.draws, m(s.triangles), s.shadow_draws);
    }
    let mut heavy: HashMap<String, (usize, usize)> = HashMap::new();
    if std::env::var_os("LIST").is_some() {
        for l in lines.iter().filter(|l| kind(&name(l)) == "props") {
            let own = heavy.entry(name(l)).or_default();
            own.0 += 1;
        }
        let mut list: Vec<_> = heavy.into_iter().collect();
        list.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
        list.iter().take(25).for_each(|(n, (c, _))| println!("{c:7} {:?} {}", sizes[n].levels, n.rsplit('/').next().unwrap_or("")));
    }
    Ok(())
}
