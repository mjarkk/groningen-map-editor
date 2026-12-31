//! Draws models on the processor, to look at the result without the game.

use glam::{DVec3, Mat3, Vec3};
use rayon::prelude::*;

use crate::cdae::Vertex;
use crate::pixels::Picture;

pub struct Camera {
    pub eye: DVec3,
    pub at: DVec3,
    /// Degrees across.
    pub wide: f32,
}

/// Gets the number of the paint, the place in its picture, and how much of the picture a pixel of the screen covers.
/// Gives colour and opacity.
pub type Paint<'a> = dyn Fn(usize, glam::Vec2, f32) -> Option<[f32; 4]> + Sync + 'a;

pub struct Sort {
    pub both_sides: bool,
    /// Drawn over the rest, as glass and tyre marks are.
    pub over: bool,
}

const FRONT: f32 = 0.1;

/// Triangles with the number of their paint; `corner` is where they are counted from.
pub struct Thing {
    pub corner: DVec3,
    pub triangles: Vec<([Vertex; 3], usize)>,
}

pub fn draw(things: &[Thing], sorts: &[Sort], paint: &Paint, camera: &Camera, size: (usize, usize)) -> Picture {
    let (wide, high) = size;
    let ahead = (camera.at - camera.eye).normalize().as_vec3();
    let right = ahead.cross(Vec3::Z).normalize();
    let turn = Mat3::from_cols(right, right.cross(ahead), ahead).transpose();
    let focus = wide as f32 / 2.0 / (camera.wide.to_radians() / 2.0).tan();
    let sun = Vec3::new(-0.4, -0.55, 0.73).normalize();
    let edge = (wide as f32 / 2.0 / focus, high as f32 / 2.0 / focus);
    // Every thing in camera space, cut at the front, then rows are drawn next to each other.
    type Corner = (Vec3, Vertex);
    let front = |c: &[Corner; 3]| -> Vec<Corner> {
        let mut all = vec![];
        for (i, a) in c.iter().enumerate() {
            let b = &c[(i + 1) % 3];
            if a.0.z >= FRONT {
                all.push(*a);
            }
            if (a.0.z >= FRONT) != (b.0.z >= FRONT) {
                let t = (FRONT - a.0.z) / (b.0.z - a.0.z);
                let v = Vertex {
                    pos: a.1.pos.lerp(b.1.pos, t),
                    normal: a.1.normal.lerp(b.1.normal, t),
                    uv: a.1.uv.lerp(b.1.uv, t),
                };
                all.push((a.0.lerp(b.0, t), v));
            }
        }
        all
    };
    let front = &front;
    let mut list: Vec<([Corner; 3], usize)> = things
        .par_iter()
        .flat_map_iter(|t| {
            let shift = (t.corner - camera.eye).as_vec3();
            t.triangles.iter().flat_map(move |(v, m)| {
                let c = v.map(|v| (turn * (v.pos + shift), v));
                let side = |f: &dyn Fn(Vec3) -> bool| c.iter().all(|c| f(c.0));
                let out = side(&|p| p.x > p.z * edge.0) || side(&|p| p.x < -p.z * edge.0);
                let out = out || side(&|p| p.y > p.z * edge.1) || side(&|p| p.y < -p.z * edge.1);
                let cut = if out { vec![] } else { front(&c) };
                let fan = 1..cut.len().max(2) - 1;
                fan.map(|i| ([cut[0], cut[i], cut[i + 1]], *m)).collect::<Vec<_>>()
            })
        })
        .collect();
    let far = |c: &[Corner; 3]| c[0].0.z + c[1].0.z + c[2].0.z;
    list.par_sort_by(|a, b| {
        let over = (sorts[a.1].over, sorts[b.1].over);
        over.0.cmp(&over.1).then(if over.0 { far(&b.0).total_cmp(&far(&a.0)) } else { std::cmp::Ordering::Equal })
    });
    let screen = |p: Vec3| (p.x / p.z * focus + wide as f32 / 2.0, high as f32 / 2.0 - p.y / p.z * focus);
    let band = 16;
    let mut bands: Vec<Vec<u32>> = vec![vec![]; high.div_ceil(band)];
    for (i, (c, _)) in list.iter().enumerate() {
        let y = c.map(|c| screen(c.0).1);
        let (a, b) = (y[0].min(y[1]).min(y[2]), y[0].max(y[1]).max(y[2]));
        if b < 0.0 || a >= high as f32 {
            continue;
        }
        for k in (a.max(0.0) as usize / band)..=((b as usize).min(high - 1) / band) {
            bands[k].push(i as u32);
        }
    }
    let mut out = Picture::new(wide, high);
    out.pixels.par_chunks_mut(wide * band).enumerate().for_each(|(k, rows)| {
        let mut depth = vec![0f32; rows.len()];
        rows.iter_mut().for_each(|p| *p = [168, 196, 226, 255]);
        for i in &bands[k] {
            let (c, m) = &list[*i as usize];
            let s = c.map(|c| screen(c.0));
            let room = (c[1].1.pos - c[0].1.pos).cross(c[2].1.pos - c[0].1.pos).length();
            let part = (c[1].1.uv - c[0].1.uv).perp_dot(c[2].1.uv - c[0].1.uv).abs();
            let grain = (part / room.max(1e-9)).sqrt() / focus;
            let area = (s[1].0 - s[0].0) * (s[2].1 - s[0].1) - (s[2].0 - s[0].0) * (s[1].1 - s[0].1);
            // Seen from behind.
            if area == 0.0 || (area > 0.0 && !sorts[*m].both_sides) {
                continue;
            }
            let (x0, x1) = (s[0].0.min(s[1].0).min(s[2].0).max(0.0), s[0].0.max(s[1].0).max(s[2].0));
            let (y0, y1) = (s[0].1.min(s[1].1).min(s[2].1), s[0].1.max(s[1].1).max(s[2].1));
            let y0 = (y0.max((k * band) as f32)) as usize;
            let y1 = (y1.max(0.0) as usize).min(k * band + rows.len() / wide - 1);
            for y in y0..=y1 {
                for x in x0 as usize..=(x1.max(0.0) as usize).min(wide - 1) {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let b = ((px - s[0].0) * (s[2].1 - s[0].1) - (s[2].0 - s[0].0) * (py - s[0].1)) / area;
                    let d = ((s[1].0 - s[0].0) * (py - s[0].1) - (px - s[0].0) * (s[1].1 - s[0].1)) / area;
                    if b < 0.0 || d < 0.0 || b + d > 1.0 {
                        continue;
                    }
                    let w = [(1.0 - b - d) / c[0].0.z, b / c[1].0.z, d / c[2].0.z];
                    let near = w[0] + w[1] + w[2];
                    let at = (y - k * band) * wide + x;
                    let over = sorts[*m].over;
                    if near <= depth[at] {
                        continue;
                    }
                    let mix = |f: &dyn Fn(&Vertex) -> Vec3| {
                        (f(&c[0].1) * w[0] + f(&c[1].1) * w[1] + f(&c[2].1) * w[2]) / near
                    };
                    let uv = mix(&|v| v.uv.extend(0.0)).truncate();
                    let Some(colour) = paint(*m, uv, grain / near) else { continue };
                    if !over {
                        depth[at] = near;
                    }
                    let mut normal = mix(&|v| v.normal).normalize_or_zero();
                    if area > 0.0 {
                        normal = -normal;
                    }
                    let light = 0.45 + 0.75 * normal.dot(sun).max(0.0);
                    let fog = (-0.00012 / near).exp();
                    let sky = [0.40, 0.56, 0.77];
                    let own: [f32; 3] = std::array::from_fn(|i| colour[i] * light * fog + sky[i] * (1.0 - fog));
                    let under = rows[at].map(crate::looks::linear);
                    let own: [f32; 3] = std::array::from_fn(|i| own[i] * colour[3] + under[i] * (1.0 - colour[3]));
                    let own = own.map(crate::looks::stored);
                    rows[at] = [own[0], own[1], own[2], 255];
                }
            }
        }
    });
    out
}

pub fn save(p: &Picture, path: &std::path::Path) -> anyhow::Result<()> {
    let bytes: Vec<u8> = p.pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    image::save_buffer(path, &bytes, p.wide as u32, p.high as u32, image::ExtendedColorType::Rgb8)?;
    Ok(())
}
