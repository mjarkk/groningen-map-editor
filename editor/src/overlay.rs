//! Lines and labels drawn over the world: roads, viewpoints of agents, fresh edits, object numbers.

use std::sync::Arc;

use glam::Vec3;

use crate::labels::{Label, Place};
use crate::lights;
use crate::model::{Object, World, now};
use crate::online::{Overview, Shown, color_of};
use crate::parking;
use crate::signals;
use crate::render::{Camera, Flat, Line, Picture, View};
use crate::session::Agent;

fn line(a: Vec3, b: Vec3, color: [f32; 4], pixels: f32) -> Line {
    Line {
        a: a.into(),
        b: b.into(),
        color,
        pixels,
    }
}

/// Roads of the traffic network: blue for one direction, green for two, with arrows and node marks. With the parking places, in purple.
pub fn roads(
    world: &World,
    around: Vec3,
    radius: f32,
    lines: &mut Vec<Line>,
    flats: &mut Vec<Flat>,
) {
    for o in world.around(around.x, around.y, radius).into_iter().filter(|o| o.nodes.len() > 1) {
        let one_way = o.field("one_way").is_some_and(|v| v.as_bool() == Some(true));
        let color = if one_way {
            [0.05, 0.35, 1.0, 0.45]
        } else {
            [0.05, 0.8, 0.25, 0.45]
        };
        let edge = [color[0], color[1], color[2], 0.95];
        let p: Vec<Vec3> = o
            .nodes
            .iter()
            .map(|n| Vec3::new(n[0] as f32, n[1] as f32, n[2] as f32 + 0.12))
            .collect();
        let side = |i: usize| {
            let d = p[(i + 1).min(p.len() - 1)] - p[i.saturating_sub(1)];
            Vec3::new(d.y, -d.x, 0.0).normalize_or_zero() * o.nodes[i][3] as f32 / 2.0
        };
        let mut since_arrow = 8.0;
        for i in 0..p.len() - 1 {
            let (l0, r0, l1, r1) = (
                p[i] - side(i),
                p[i] + side(i),
                p[i + 1] - side(i + 1),
                p[i + 1] + side(i + 1),
            );
            flats.extend([l0, r0, r1, l0, r1, l1].map(|v| Flat {
                pos: v.into(),
                color,
            }));
            lines.push(line(l0, l1, edge, 1.5));
            lines.push(line(r0, r1, edge, 1.5));
            lines.push(line(l0, r0, [1.0, 1.0, 1.0, 0.8], 1.5));
            let d = p[i + 1] - p[i];
            since_arrow += d.length();
            if one_way && since_arrow > 14.0 {
                since_arrow = 0.0;
                let (tip, f) = ((p[i] + p[i + 1]) / 2.0, d.normalize_or_zero());
                let s = Vec3::new(f.y, -f.x, 0.0);
                for w in [s, -s] {
                    lines.push(line(
                        tip + f * 0.8,
                        tip - f * 0.4 + w * 0.7,
                        [1.0, 1.0, 1.0, 1.0],
                        3.0,
                    ));
                }
            }
        }
    }
    stops(world, around, radius, lines, flats);
    parked(world, around, radius, lines, flats);
}

/// Where one stops for a signal: a red bar, with a line to the signal and a stroke the way that faces.
fn stops(world: &World, around: Vec3, radius: f32, lines: &mut Vec<Line>, flats: &mut Vec<Flat>) {
    /// Tiles of others could have any number, and all of them must fit in one buffer of the card.
    const MOST: usize = 20_000;
    const RED: [f32; 4] = [1.0, 0.08, 0.05, 0.95];
    let all = world.around(around.x, around.y, radius);
    for s in all.into_iter().filter_map(|o| signals::of(o)).take(MOST) {
        lines.push(line(s.at, s.at + s.facing, RED, 3.0));
        let Some(stop) = s.stop.map(|p| p + Vec3::Z * 0.15) else {
            continue;
        };
        let across = Vec3::new(s.facing.y, -s.facing.x, 0.0).normalize_or_zero() * 1.5;
        let thick = s.facing * 0.25;
        let [a, b, c, d] = [stop - across - thick, stop + across - thick, stop + across + thick, stop - across + thick];
        flats.extend([a, b, c, a, c, d].map(|v| Flat { pos: v.into(), color: RED }));
        lines.push(line(stop, s.at, RED, 1.0));
    }
}

fn parked(world: &World, around: Vec3, radius: f32, lines: &mut Vec<Line>, flats: &mut Vec<Flat>) {
    /// Tiles of others could have any number, and all of them must fit in one buffer of the card.
    const MOST: usize = 100_000;
    let near = |o: &&parking::Outline| (o[0] - around).truncate().length() < radius;
    for corners in parking::outlines(world).iter().filter(near).take(MOST) {
        let [a, b, c, d] = corners.map(|p| p + Vec3::Z * 0.12);
        flats.extend([a, b, c, a, c, d].map(|v| Flat {
            pos: v.into(),
            color: [0.65, 0.1, 1.0, 0.4],
        }));
        for (from, to) in [(a, b), (b, c), (c, d), (d, a)] {
            lines.push(line(from, to, [0.65, 0.1, 1.0, 0.95], 1.5));
        }
    }
}

/// Lights in yellow: a cone in the direction and as wide as it shines, with the brightest part inside it, or a globe for what shines all
/// around. Those that reach further are larger, but none is as large as its light: those of one street would cover each other.
pub fn lights(
    world: &World,
    around: Vec3,
    radius: f32,
    lines: &mut Vec<Line>,
    flats: &mut Vec<Flat>,
) {
    /// Tiles of others could have any number, and all of them must fit in one buffer of the card.
    const MOST: usize = 20_000;
    const CORNERS: usize = 16;
    const COLOR: [f32; 3] = [1.0, 0.8, 0.05];
    let colored = |alpha| [COLOR[0], COLOR[1], COLOR[2], alpha];
    let edge = colored(0.95);
    let ring = |middle: Vec3, a: Vec3, b: Vec3| -> [Vec3; CORNERS + 1] {
        std::array::from_fn(|i| {
            let (s, c) = (i as f32 / CORNERS as f32 * std::f32::consts::TAU).sin_cos();
            middle + a * c + b * s
        })
    };
    let near = |o: &&Arc<Object>| (o.position() - around).truncate().length() < radius;
    let all = world.around(around.x, around.y, radius);
    let all = all.into_iter().filter(near).filter_map(|o| lights::of(o));
    for light in all.take(MOST) {
        let (at, long) = (light.at, (light.reach / 8.0).clamp(0.5, 5.0));
        let Some(beam) = light.beam else {
            let [x, y, z] = [Vec3::X, Vec3::Y, Vec3::Z].map(|v| v * long / 2.0);
            for (a, b) in [(x, y), (y, z), (z, x)] {
                for w in ring(at, a, b).windows(2) {
                    lines.push(line(w[0], w[1], edge, 1.5));
                    flats.extend([at, w[0], w[1]].map(|v| Flat { pos: v.into(), color: colored(0.25) }));
                }
            }
            continue;
        };
        let (a, b) = beam.to.any_orthonormal_pair();
        for (degrees, alpha, spokes) in [(beam.outer, 0.15, 4), (beam.inner, 0.3, 0)] {
            let (s, c) = (degrees.to_radians() / 2.0).sin_cos();
            let rim = ring(at + beam.to * long * c, a * long * s, b * long * s);
            lines.extend(rim.iter().step_by(CORNERS / 4).take(spokes).map(|p| line(at, *p, edge, 1.5)));
            for w in rim.windows(2) {
                lines.push(line(w[0], w[1], edge, 1.5));
                flats.extend([at, w[0], w[1]].map(|v| Flat { pos: v.into(), color: colored(alpha) }));
            }
        }
        lines.push(line(at, at + beam.to * long, edge, 3.0));
    }
}

/// A camera outline for every agent, so that you can see what each one is looking at.
pub fn viewpoints(agents: &[Agent], lines: &mut Vec<Line>) {
    for a in agents {
        let fade = 1.0 - (a.last.elapsed().as_secs_f32() / 600.0).min(1.0) * 0.7;
        let color = [a.color[0], a.color[1], a.color[2], fade];
        if let Some(s) = &a.seen {
            let (right, up, forward) = s.camera.axes();
            let (corners, eye) = match s.camera.flat {
                Some(h) => {
                    let (w, h) = (right * h * s.aspect / 2.0, up * h / 2.0);
                    let c = s.camera.at + Vec3::Z * 1.0;
                    ([c - w - h, c + w - h, c + w + h, c - w + h], None)
                }
                None => {
                    let far = 7.0;
                    let t = (s.camera.fov.to_radians() / 2.0).tan() * far;
                    let c = s.camera.eye + forward * far;
                    let (w, h) = (right * t * s.aspect, up * t);
                    (
                        [c - w - h, c + w - h, c + w + h, c - w + h],
                        Some(s.camera.eye),
                    )
                }
            };
            for i in 0..4 {
                lines.push(line(corners[i], corners[(i + 1) % 4], color, 3.0));
                if let Some(eye) = eye {
                    lines.push(line(eye, corners[i], color, 2.0));
                }
            }
        }
        if let Some(f) = a.focus {
            // Seen from far away, where the outline is only a dot.
            lines.push(line(
                f,
                f + Vec3::Z * 60.0,
                [color[0], color[1], color[2], fade * 0.6],
                3.0,
            ));
        }
    }
}

/// Boxes around what was edited in the last `seconds`.
pub fn fresh_edits(world: &World, agents: &[Agent], seconds: u64, lines: &mut Vec<Line>) {
    let since = now().saturating_sub(seconds);
    let mut left = 400;
    for c in world.history.iter().rev().take_while(|c| c.at >= since) {
        let Some(color) = agents.iter().find(|a| *a.name == *c.by).map(|a| a.color) else {
            continue;
        };
        let age = now().saturating_sub(c.at) as f32 / seconds as f32;
        let color = [color[0], color[1], color[2], 1.0 - age * 0.8];
        for o in c
            .objects
            .iter()
            .filter_map(|(_, before, after)| after.as_ref().or(before.as_ref()))
        {
            left -= 1;
            if left == 0 {
                return;
            }
            let (min, max) = match world.model_of(o) {
                Some(s) => (s.min - 0.05, s.max + 0.05),
                None => (Vec3::splat(-0.5), Vec3::splat(0.5)),
            };
            let xf = o.transform();
            let corner = |i: usize| {
                let pick = |bit: usize, a: f32, b: f32| if i & bit == 0 { a } else { b };
                xf.transform_point3(Vec3::new(
                    pick(1, min.x, max.x),
                    pick(2, min.y, max.y),
                    pick(4, min.z, max.z),
                ))
            };
            for i in 0..8 {
                for bit in [1, 2, 4] {
                    if i & bit == 0 {
                        lines.push(line(corner(i), corner(i | bit), color, 2.0));
                    }
                }
            }
        }
    }
}

/// Of tiles that nobody claimed.
const FREE: [f32; 3] = [0.75, 0.78, 0.82];

/// Borders of the tiles, in the colour of who claimed them.
pub fn tiles(all: &Overview, camera: &Camera, lines: &mut Vec<Line>) {
    /// The ground of the city lies between these, so that a border shows on hills and in front of houses too.
    const HEIGHTS: [f32; 2] = [2.0, 15.0];
    const FAR: f32 = 1500.0;
    let from_above = camera.flat.is_some();
    let mut order: Vec<_> = all.tiles.iter().filter_map(|(p, t)| Some((p.tile()?, t))).collect();
    // The borders of claimed tiles go over those of their neighbours.
    order.sort_by_key(|(_, t)| t.claim.as_ref().map(|c| all.is_mine(c)));
    for (tile, t) in order {
        let corners = tile.outline().map(|[x, y]| Vec3::new(x as f32, y as f32, 0.0));
        let away = (corners[0] + corners[2]) / 2.0 - camera.eye.with_z(0.0);
        if !from_above && away.length() > FAR {
            continue;
        }
        let ([r, g, b], alpha, pixels) = match &t.claim {
            Some(c) => (color_of(&c.by), 1.0, if all.is_mine(c) { 5.0 } else { 4.0 }),
            None => (FREE, 0.45, 1.5),
        };
        let color = [r, g, b, alpha];
        for i in 0..4 {
            let (a, b) = (corners[i], corners[(i + 1) % 4]);
            for z in HEIGHTS.into_iter().take(if from_above { 1 } else { 2 }) {
                lines.push(line(a.with_z(z), b.with_z(z), color, pixels));
            }
            if !from_above {
                lines.push(line(a.with_z(HEIGHTS[0]), a.with_z(HEIGHTS[1]), color, pixels));
            }
        }
    }
}

/// What there is to say about a tile: who claimed it, and how the copy here differs from the version of everybody.
fn status(all: &Overview, t: &Shown, coming: bool) -> Vec<String> {
    let mut said = vec![];
    match &t.claim {
        Some(c) if all.is_mine(c) => said.push("claimed by you".to_owned()),
        Some(c) => said.push(format!("claimed by {}", c.by)),
        None if t.version == 0 => said.push("empty".to_owned()),
        None if t.lock.is_some() => {}
        None => said.push("free".to_owned()),
    }
    if t.touched {
        said.push("changed here, not published".to_owned());
    }
    said.extend(t.lock.as_ref().map(|l| l.short().to_owned()));
    match t.here {
        _ if coming => said.push("downloading".to_owned()),
        None if t.version > 0 => said.push("not on this computer".to_owned()),
        Some(here) if here < t.version => said.push("older version here".to_owned()),
        _ => {}
    }
    said
}

/// The widest text about a tile.
pub const TILE_NAME: f32 = 420.0;

/// Names of the tiles with their status, as (text, colour, x, y). From above at the top left of what is in view of each; otherwise only
/// the tile around the camera, in the corner.
pub fn tile_names(
    all: &Overview,
    coming: &[shared::grid::Place],
    camera: &Camera,
    (width, height): (f32, f32),
) -> Vec<(String, [f32; 3], f32, f32)> {
    let long = |text: &str| text.chars().count() as f32 * 7.0 + 24.0;
    if camera.flat.is_none() {
        let tile = shared::grid::Tile::at([camera.eye.x.into(), camera.eye.y.into()]);
        let place = shared::grid::Place::At(tile);
        let Some(t) = all.tiles.get(&place) else {
            return vec![];
        };
        let color = t.claim.as_ref().map_or(FREE, |c| color_of(&c.by));
        let said = status(all, t, coming.contains(&place)).join(" · ");
        // The id only where it does not push the status out.
        let full = Some(format!("{} · {said}", place.full())).filter(|t| long(t) < TILE_NAME);
        let text = full.unwrap_or_else(|| format!("{} · {said}", place.short()));
        return vec![(text, color, 8.0, 8.0)];
    }
    let named = all.tiles.iter().filter_map(|(p, t)| {
        let tile = p.tile()?;
        let name = tile.short();
        let [_, se, _, nw] = tile.outline();
        let on = |p: [f64; 2]| camera.project(Vec3::new(p[0] as f32, p[1] as f32, 0.0), width, height);
        let ((left, top, _), (right, bottom, _)) = (on(nw)?, on(se)?);
        let (left, top) = (left.max(0.0) + 8.0, top.max(0.0) + 8.0);
        // Only what fits. Names of free tiles need more room, or from far away there is nothing but names.
        let room = right.min(width) - left - if t.claim.is_none() { 60.0 } else { 0.0 };
        if bottom.min(height) - top < 30.0 {
            return None;
        }
        let by = t.claim.as_ref().map(|c| c.by.as_str());
        let mut texts = match by {
            Some(by) => vec![format!("{name} · {by}"), by.to_owned()],
            None => vec![name.clone()],
        };
        if t.lock.is_some() {
            texts.insert(0, format!("{name} · locked"));
        }
        if coming.contains(p) {
            texts.insert(0, format!("{name} · downloading"));
        }
        // That a tile is free shows by its border: the word on every one of them would be too much.
        let said = status(all, t, coming.contains(p));
        if said != ["free"] {
            texts.insert(0, format!("{name} · {}", said.join(" · ")));
        }
        let text = texts.into_iter().find(|t| long(t) < room.min(TILE_NAME))?;
        Some((text, by.map_or(FREE, color_of), left, top))
    });
    named.collect()
}

pub const LABEL: [f32; 3] = [1.0, 0.55, 0.05];

/// Outlines of the labelled streets, areas and spots.
pub fn labelled(labels: &[Label], lines: &mut Vec<Line>) {
    let color = [LABEL[0], LABEL[1], LABEL[2], 0.95];
    let up = |p: [f32; 3]| Vec3::from(p) + Vec3::Z * 0.3;
    for l in labels {
        match &l.place {
            Place::Street { lines: along, .. } => {
                for s in along.iter().flat_map(|a| a.windows(2)) {
                    lines.push(line(up(s[0]), up(s[1]), color, 4.0));
                }
            }
            Place::Area { around } => {
                let next = around.iter().cycle().skip(1);
                for (a, b) in around.iter().zip(next) {
                    lines.push(line(up(*a), up(*b), color, 3.0));
                }
            }
            Place::Spot { at, radius } => {
                let on = |i: usize| {
                    let (s, c) = (i as f32 / 24.0 * std::f32::consts::TAU).sin_cos();
                    up(*at) + Vec3::new(c, s, 0.0) * *radius
                };
                for i in 0..24 {
                    lines.push(line(on(i), on(i + 1), color, 2.0));
                }
            }
        }
    }
}

/// Where to write the names of the labels that are in view, as (name, x, y): the nearest first, none over another.
pub fn names(
    labels: &[Label],
    camera: &Camera,
    (width, height): (f32, f32),
    most: usize,
) -> Vec<(String, f32, f32)> {
    let mut found: Vec<(f32, &str, f32, f32)> = labels
        .iter()
        .filter_map(|l| {
            let (x, y, depth) = camera.project(l.middle() + Vec3::Z * 2.0, width, height)?;
            let seen = x > 0.0 && y > 0.0 && x < width && y < height;
            (seen && (depth < 800.0 || camera.flat.is_some())).then_some((
                depth,
                l.name.as_str(),
                x,
                y,
            ))
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(String, f32, f32)> = vec![];
    for (_, name, x, y) in found {
        if out.len() == most {
            break;
        }
        let long = name.chars().count();
        if out.iter().all(|(other, a, b)| {
            let apart = (long + other.chars().count()) as f32 * 4.0 + 8.0;
            (a - x).abs() > apart || (b - y).abs() > 18.0
        }) {
            out.push((name.to_owned(), x, y));
        }
    }
    out
}

/// Numbers of the nearest objects, as (text, x, y).
pub fn numbers(world: &World, view: &View, most: usize) -> Vec<(String, f32, f32)> {
    let (w, h) = (view.width as f32, view.height as f32);
    let mut found: Vec<(f32, String, f32, f32)> = world
        .objects
        .values()
        .filter(|o| world.model_of(o).is_some())
        .filter_map(|o| {
            let (c, r) = world.sphere(o);
            // Large pieces of ground and buildings have their middle nowhere near what you see of them.
            if r > 25.0 {
                return None;
            }
            let (x, y, depth) = view.camera.project(c, w, h)?;
            (x > 0.0 && y > 0.0 && x < w && y < h && (depth < 120.0 || view.camera.flat.is_some()))
                .then(|| (depth, o.id.to_string(), x, y))
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(String, f32, f32)> = vec![];
    for (_, text, x, y) in found {
        if out.len() == most {
            break;
        }
        if out
            .iter()
            .all(|(_, a, b)| (a - x).abs() > 56.0 || (b - y).abs() > 16.0)
        {
            out.push((text, x, y));
        }
    }
    out
}

/// Writes small text into a picture, on a dark ground.
pub fn write(picture: &mut Picture, text: &str, x: f32, y: f32, color: [u8; 3]) {
    use font8x8::UnicodeFonts;
    let (w, h) = (picture.width as i32, picture.height as i32);
    let width = text.chars().count() as i32 * 8;
    let (left, top) = (x as i32 - width / 2, y as i32 - 4);
    let mut put = |x: i32, y: i32, c: [u8; 3], keep: u32| {
        if x >= 0 && y >= 0 && x < w && y < h {
            let at = ((y * w + x) * 4) as usize;
            for (k, c) in [c[2], c[1], c[0]].into_iter().enumerate() {
                let old = picture.pixels[at + k] as u32;
                picture.pixels[at + k] = ((old * keep + c as u32 * (256 - keep)) >> 8) as u8;
            }
        }
    };
    for y in top - 2..top + 10 {
        for x in left - 3..left + width + 3 {
            put(x, y, [0, 0, 0], 90);
        }
    }
    for (i, ch) in text.chars().enumerate() {
        let rows = font8x8::BASIC_FONTS.get(ch);
        let Some(rows) = rows.or_else(|| font8x8::LATIN_FONTS.get(ch)) else {
            continue;
        };
        for (r, bits) in rows.iter().enumerate() {
            for b in (0..8).filter(|b| bits >> b & 1 == 1) {
                put(left + i as i32 * 8 + b, top + r as i32, color, 0);
            }
        }
    }
}

/// Where the roads around a camera matter.
pub fn center_of(camera: &Camera) -> (Vec3, f32) {
    match camera.flat {
        Some(h) => (camera.at, h),
        None => (camera.eye, 500.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::Lock;
    use crate::model::Kind;
    use shared::api::Claim;
    use shared::grid::Tile;

    #[test]
    fn a_light_is_drawn_to_the_side_it_shines() {
        let mut w = World::default();
        let light = |kind: Kind, x: f64, rot| Object {
            id: 0,
            kind,
            group: "g".into(),
            name: String::new(),
            pos: [x, 0.0, 6.0],
            rot,
            scale: None,
            shape: None,
            nodes: vec![],
            extra: lights::LAMP.into(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        };
        let heights = |w: &World| {
            let (mut lines, mut flats) = (vec![], vec![]);
            lights(w, Vec3::ZERO, 100.0, &mut lines, &mut flats);
            let ends = lines.iter().flat_map(|l| [l.a[2], l.b[2]]);
            assert_eq!(lines.is_empty(), flats.is_empty());
            ends.fold(None, |m: Option<(f32, f32)>, z| Some(m.map_or((z, z), |(a, b)| (a.min(z), b.max(z)))))
        };
        let mut put = |o: Object| {
            w.commit("a", "", crate::model::Draft { objects: vec![(1, Some(o))], ..Default::default() });
            heights(&w)
        };
        assert_eq!(put(light(Kind::SpotLight, 0.0, Some(lights::DOWN))), Some((3.0, 6.0)));
        let (low, high) = put(light(Kind::PointLight, 0.0, None)).unwrap();
        assert!((low + high - 12.0).abs() < 1e-4 && low < 6.0, "as far up as down");
        assert_eq!(put(light(Kind::SpotLight, 500.0, Some(lights::DOWN))), None, "too far away");
        assert_eq!(put(light(Kind::Model, 0.0, None)), None);
    }

    #[test]
    fn a_tile_says_how_it_is_where_there_is_room() {
        let [mine, theirs, free, locked] = [[0.0, 0.0], [800.0, 0.0], [0.0, 800.0], [800.0, 800.0]].map(Tile::at);
        let claim = |by: &str| Some(Claim { tile: shared::grid::Place::Base, by: by.into(), since: 0, until: 0, note: None });
        let known = Shown { version: 2, here: Some(2), ..Default::default() };
        let all = Overview {
            me: "kim".into(),
            tiles: [
                (mine, Shown { claim: claim("kim"), touched: true, ..known.clone() }),
                (theirs, Shown { claim: claim("sam"), here: Some(1), ..known.clone() }),
                (free, known.clone()),
                (locked, Shown { lock: Some(Lock::Unconverted(None)), ..known }),
            ]
            .map(|(t, s)| (shared::grid::Place::At(t), s))
            .into(),
            ..Default::default()
        };
        let middle = |t: Tile| {
            let [a, _, c, _] = t.outline();
            Vec3::new((a[0] + c[0]) as f32 / 2.0, (a[1] + c[1]) as f32 / 2.0, 2.0)
        };
        let texts = |camera: &Camera| -> Vec<String> {
            tile_names(&all, &[], camera, (1600.0, 900.0)).into_iter().map(|n| n.0).collect()
        };
        let full = |t| shared::grid::Place::At(t).full();
        let inside = |t| texts(&Camera { eye: middle(t), at: middle(t) + Vec3::Y, fov: 60.0, flat: None });
        assert_eq!(inside(mine), [format!("{} · claimed by you · changed here, not published", mine.short())], "no room for the id");
        assert_eq!(inside(theirs), [format!("{} · claimed by sam · older version here", full(theirs))]);
        assert_eq!(inside(free), [format!("{} · free", full(free))]);
        assert_eq!(inside(locked), [format!("{} · locked until the server converted it", locked.short())]);
        assert!(inside(Tile::at([9000.0, 9000.0])).is_empty(), "nothing is known about it");

        let above = |t, high| {
            let m = middle(t);
            texts(&Camera::above(m.x, m.y, 0.0, high))
        };
        assert_eq!(above(theirs, 400.0), [format!("{} · claimed by sam · older version here", theirs.short())]);
        assert_eq!(above(free, 400.0), [free.short()], "no word about what is nothing special");
        assert!(above(locked, 2500.0).contains(&format!("{} · locked", locked.short())));
        assert!(above(theirs, 8000.0).contains(&"sam".to_owned()), "far away only who claimed it");
    }
}
