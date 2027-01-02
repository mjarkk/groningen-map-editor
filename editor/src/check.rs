//! Looking for mistakes in one area: things that float, sink, stand double or stand on the road, and bumps in lanes.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use glam::Vec3;
use rayon::prelude::*;

use crate::geom::Caster;
use crate::model::{Kind, Object, World};
use crate::signals;
use crate::signs;

pub struct Finding {
    /// Higher is worse.
    pub weight: f32,
    /// How far an object stands in the ground, in metres; 0 when that is not what is wrong.
    depth: f32,
    pub text: String,
    pub object: u64,
}

pub fn area(
    world: &World,
    dir: Option<&Path>,
    x: f32,
    y: f32,
    radius: f32,
    since: Option<u64>,
) -> Vec<Finding> {
    let near = |o: &Object| {
        let (c, _) = world.sphere(o);
        (c.x - x).hypot(c.y - y) <= radius
    };
    let fresh = |o: &Object| since.is_none_or(|s| o.rev > s);
    let ground = Caster::around(world, x, y, radius + 5.0, |o| {
        world.sphere(o).1 > 20.0 || o.collides()
    });
    let mut out: Vec<Finding> = vec![];

    let props: Vec<&Arc<Object>> = world
        .objects
        .values()
        .filter(|o| world.model_of(o).is_some() && near(o) && world.sphere(o).1 < 20.0)
        .collect();
    let waters: Vec<&Arc<Object>> = world
        .objects
        .values()
        .filter(|o| o.kind == Kind::Water)
        .collect();
    let judged: Vec<(&Arc<Object>, Finding)> = props
        .par_iter()
        .filter(|o| !afloat(world, &waters, o))
        .filter_map(|o| Some((*o, standing(world, &ground, o)?)))
        .collect();
    let mut copies: HashMap<&str, Vec<f32>> = HashMap::new();
    for (o, f) in &judged {
        copies
            .entry(name_of(world, o))
            .or_default()
            .push(f.depth);
    }
    let mut placed: HashMap<&str, usize> = HashMap::new();
    for o in &props {
        *placed.entry(name_of(world, o)).or_default() += 1;
    }
    // A model made to stand in the soil (trees, hedges) does so everywhere: one line for all, and the exceptions apart.
    let mut habits: HashMap<&str, f32> = HashMap::new();
    for (name, depths) in &mut copies {
        depths.sort_by(f32::total_cmp);
        let middle = depths[depths.len() / 2];
        if depths.len() >= 3 && depths.len() * 2 > placed[name] && (0.0..1.2).contains(&middle) {
            habits.insert(name, middle);
        }
    }
    if !habits.is_empty() {
        out.push(Finding {
            weight: 0.1,
            depth: 0.0,
            text: format!(
                "left out: {} models that mostly stand in the ground here, so on purpose (trees, posts)",
                habits.len()
            ),
            object: 0,
        });
    }
    out.extend(judged.into_iter().filter_map(|(o, f)| {
        let usual = habits.get(name_of(world, o));
        (fresh(o) && usual.is_none_or(|u| (f.depth - u).abs() > 0.3)).then_some(f)
    }));

    let mut places: HashMap<(&str, [i64; 4]), &Object> = HashMap::new();
    for o in &props {
        let cell = |v: f64| (v * 20.0).round() as i64;
        // Two signs that are alike can hang back to back.
        let facing = if o.kind == Kind::Sign { (o.yaw().rem_euclid(360.0) / 45.0).round() as i64 % 8 } else { 0 };
        let key = (name_of(world, o), [cell(o.pos[0]), cell(o.pos[1]), cell(o.pos[2]), facing]);
        if let Some(twin) = places.insert(key, o)
            && (fresh(o) || fresh(twin))
        {
            out.push(Finding {
                weight: 5.0,
                depth: 0.0,
                text: match signs::of(o) {
                    Some(asked) => format!("{} and {} are the same sign in the same place ({})", twin.id, o.id, signs::title(&asked)),
                    None => format!(
                        "{} and {} are the same model in the same place ({})",
                        twin.id, o.id, key.0
                    ),
                },
                object: o.id,
            });
        }
    }
    let roads: Vec<&Arc<Object>> = world
        .objects
        .values()
        .filter(|o| o.nodes.len() > 1)
        .filter(|o| {
            let (c, r) = world.sphere(o);
            (c.x - x).hypot(c.y - y) <= radius + r
        })
        .collect();
    out.par_extend(roads.par_iter().flat_map_iter(|o| {
        drive(&ground, o)
            .into_iter()
            .filter(|f| (f.1.x - x).hypot(f.1.y - y) <= radius)
            .map(|f| f.0)
            .collect::<Vec<_>>()
    }));
    if since.is_some() {
        // A bump under an old road counts only when something near it is new; that is what the caller sees first.
        out.retain(|f| {
            f.object == 0
                || world
                    .objects
                    .get(&f.object)
                    .is_some_and(|o| fresh(o) || !o.nodes.is_empty())
        });
    }
    out.extend(references(world, dir));
    let signals = signals::faults(world).into_iter().chain(signs::faults(world)).filter(|f| world.objects.get(&f.0).is_some_and(|o| near(o) && fresh(o)));
    out.extend(signals.map(|(object, text)| Finding {
        weight: 3.0,
        depth: 0.0,
        text,
        object,
    }));
    out.sort_by(|a, b| b.weight.total_cmp(&a.weight));
    out
}

/// Of the model. That of a sign has one too, though it is not in the map.
fn name_of<'a>(world: &'a World, o: &Object) -> &'a str {
    world.model_of(o).map_or("", |s| &s.name)
}

/// For a line about it.
fn called(o: &Object) -> String {
    signs::of(o).map_or_else(|| o.shape.as_deref().unwrap_or("").to_owned(), |a| signs::title(&a))
}

fn afloat(world: &World, waters: &[&Arc<Object>], o: &Object) -> bool {
    let Some(shape) = world.model_of(o) else {
        return false;
    };
    let xf = o.transform();
    let (low, high) = (
        xf.transform_point3(shape.min).z,
        xf.transform_point3(shape.max).z,
    );
    let (c, _) = world.sphere(o);
    waters.iter().any(|w| {
        let level = w.position().z;
        let p = w.transform().inverse().transform_point3(c);
        p.x.abs() <= 0.5 && p.y.abs() <= 0.5 && low < level + 0.3 && high > level
    })
}

fn standing(world: &World, ground: &Caster, o: &Object) -> Option<Finding> {
    let shape = world.model_of(o)?;
    let xf = o.transform();
    let c = shape.center();
    let foot = xf.transform_point3(Vec3::new(c.x, c.y, shape.min.z));
    let top = xf.transform_point3(Vec3::new(c.x, c.y, shape.max.z));
    let origin = o.position();
    let not_me = |b: &Object| b.id != o.id;
    let gap = |p: Vec3| {
        ground
            .below(p.x, p.y, p.z + 0.6, not_me)
            .map(|h| p.z - h.pos.z)
    };
    // Trees and lamps lean over: their foot is at the origin, not under the middle.
    let gaps: Vec<f32> = [foot, Vec3::new(origin.x, origin.y, foot.z)]
        .into_iter()
        .filter_map(gap)
        .collect();
    let name = called(o);
    let at = format!("at ({:.1}, {:.1}, {:.2})", foot.x, foot.y, foot.z);
    if let Some(g) = gaps
        .iter()
        .copied()
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
    {
        if g <= 0.15 {
            return (g < -0.35).then(|| Finding {
                weight: 1.0 - g,
                depth: -g,
                text: format!("{} {name} is {:.2} m in the ground {at}", o.id, -g),
                object: o.id,
            });
        }
        let reach = world.sphere(o).1.min(3.0) + 0.4;
        let middle = (foot + top) / 2.0;
        let held = (0..16).any(|k| {
            let a = k as f32 / 8.0 * std::f32::consts::PI;
            let from = if k % 2 == 0 {
                middle
            } else {
                origin + Vec3::Z * 0.05
            };
            ground
                .cast(from, Vec3::new(a.cos(), a.sin(), 0.0), reach, not_me)
                .is_some()
        }) || ground
            .cast(middle, Vec3::Z, (top.z - middle.z) + 0.4, not_me)
            .is_some()
            // A sign hangs on what is behind its back, also on a thin post.
            || o.kind == Kind::Sign && ground.cast(middle, xf.transform_vector3(-Vec3::Y), 0.6, not_me).is_some();
        return (!held).then(|| Finding {
            weight: 2.0 + g.min(10.0),
            depth: 0.0,
            text: format!("{} {name} floats {g:.2} m above the ground {at}", o.id),
            object: o.id,
        });
    }
    let under = ground.cast(foot, Vec3::Z, 30.0, not_me);
    let depth = under.as_ref().map_or(0.0, |h| h.distance);
    Some(Finding {
        weight: 6.0,
        depth,
        text: match under {
            Some(h) => format!(
                "{} {name} lies {:.2} m under the ground {at}",
                o.id, h.distance
            ),
            None => format!("{} {name} has no ground below it {at}", o.id),
        },
        object: o.id,
    })
}

/// Follows a road with both wheel tracks.
fn drive(ground: &Caster, o: &Object) -> Vec<(Finding, Vec3)> {
    let mut out: Vec<(Finding, Vec3)> = vec![];
    let mut last: [Option<f32>; 2] = [None; 2];
    let mut quiet_until = 0.0;
    let mut along = 0.0;
    for w in o.nodes.windows(2) {
        let p = |n: &[f64; 4]| Vec3::new(n[0] as f32, n[1] as f32, n[2] as f32);
        let (a, b) = (p(&w[0]), p(&w[1]));
        let length = (b - a).length();
        let f = (b - a).normalize_or(Vec3::X);
        let side = Vec3::new(f.y, -f.x, 0.0).normalize_or_zero() * 0.75;
        let steps = (length / 0.25).ceil().max(1.0) as usize;
        for i in 0..steps {
            let t = i as f32 / steps as f32;
            let at = a + (b - a) * t;
            along += length / steps as f32;
            let mut report = |weight: f32, text: String| {
                if along >= quiet_until {
                    let text = format!(
                        "road {} {text} at ({:.1}, {:.1}, {:.2})",
                        o.id, at.x, at.y, at.z
                    );
                    out.push((
                        Finding {
                            weight,
                            depth: 0.0,
                            text,
                            object: o.id,
                        },
                        at,
                    ));
                    quiet_until = along + 4.0;
                }
            };
            for (k, s) in [side, -side].into_iter().enumerate() {
                let q = at + s;
                match ground.below(q.x, q.y, q.z + 0.8, |_| true) {
                    None => {
                        report(8.0, "has a hole in the ground".into());
                        last[k] = None;
                    }
                    Some(h) => {
                        let z = h.pos.z;
                        if (z - at.z).abs() > 0.6 {
                            report(4.0, format!("runs {:.2} m off the surface", at.z - z));
                        } else if let Some(before) = last[k] {
                            let step = z - before - f.z * 0.25;
                            if step.abs() > 0.07 {
                                report(
                                    3.0 + step.abs() * 10.0,
                                    format!("has a step of {:.0} cm", step.abs() * 100.0),
                                );
                            }
                        }
                        last[k] = Some(z);
                    }
                }
            }
            if i % 4 == 0 {
                let ahead =
                    ground.cast(at + Vec3::Z * 0.6, f, (length * (1.0 - t)).min(1.0), |_| {
                        true
                    });
                if let Some(h) = ahead.filter(|h| h.normal.z.abs() < 0.5) {
                    report(
                        7.0,
                        format!("is blocked by object {} ({})", h.object, h.material),
                    );
                }
            }
        }
    }
    out
}

/// Things that are missing, over the whole map.
fn references(world: &World, dir: Option<&Path>) -> Vec<Finding> {
    let mut out = vec![];
    let mut lost: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    for o in world.objects.values() {
        let Some(name) = &o.shape else { continue };
        match world.shapes.get(name) {
            None => {
                let e = lost
                    .entry(format!("shape {name} does not exist"))
                    .or_insert((0, o.id));
                e.0 += 1;
            }
            Some(s) => {
                for m in s.materials() {
                    if !world.materials.contains_key(m) && m != "collision" {
                        let e = lost
                            .entry(format!("material {m} does not exist"))
                            .or_insert((0, o.id));
                        e.0 += 1;
                    }
                }
            }
        }
    }
    if let Some(dir) = dir {
        for m in world.materials.values() {
            for t in [
                &m.base,
                &m.normal,
                &m.roughness_map,
                &m.opacity,
                &m.metallic_map,
                &m.coat_map,
            ]
            .into_iter()
            .chain(&m.details)
            .flatten()
            {
                if !dir.join("level").join(t).is_file()
                {
                    let e = lost
                        .entry(format!(
                            "texture {t} of material {} does not exist",
                            m.name
                        ))
                        .or_insert((0, 0));
                    e.0 += 1;
                }
            }
        }
    }
    out.extend(lost.into_iter().map(|(text, (n, object))| Finding {
        weight: 10.0,
        depth: 0.0,
        text: format!("{text} (used {n} times)"),
        object,
    }));
    out
}
