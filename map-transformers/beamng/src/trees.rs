//! Trees far away: two crossed boards with a picture of the tree. All of them share one picture, so the hundreds of trees on
//! the horizon cost four triangles each.

use glam::{Vec2, Vec3, Vec3A};
use rayon::prelude::*;

use crate::cdae::{Surface, Vertex};
use crate::looks::{Look, stored};
use crate::pixels::Picture;
use crate::rays::Tree;
use crate::split::Bounds;

/// Pixels of the part of the shared picture for one kind of tree, and of the whole.
const PART: usize = 128;
pub const SIDE: usize = 2048;
pub const MOST: usize = (SIDE / PART) * (SIDE / PART);
/// Opacity from which there is a leaf.
pub const CUT: u8 = 110;
/// What the leaves in front take of the light.
const SHADE: f32 = 0.8;

/// The finest level of a tree: corners, and per triangle what it looks like.
pub struct Kind<'a> {
    pub corners: Vec<Vertex>,
    pub looks: Vec<&'a Look>,
}

struct Frame {
    middle: Vec2,
    half: f32,
    low: f32,
    high: f32,
}

fn frame(corners: &[Vertex]) -> Frame {
    let mut b = Bounds::NONE;
    corners.iter().for_each(|v| b.add(v.pos));
    let middle = ((b.min + b.max) / 2.0).truncate();
    let half = ((b.max - b.min).truncate() / 2.0).max_element().max(0.1);
    Frame { middle, half, low: b.min.z, high: b.max.z }
}

fn paint(kind: &Kind) -> Vec<[u8; 4]> {
    let f = frame(&kind.corners);
    let tree = Tree::new(kind.corners.iter().map(|v| v.pos.into()));
    let uv = |i: u32, at: [f32; 2]| {
        let t = &kind.corners[3 * i as usize..];
        t[0].uv + (t[1].uv - t[0].uv) * at[0] + (t[2].uv - t[0].uv) * at[1]
    };
    let mut out = Vec::with_capacity(PART * PART);
    const FINE: usize = 3;
    for y in 0..PART {
        for x in 0..PART {
            let (mut sum, mut there) = (Vec3::ZERO, 0);
            for k in 0..FINE * FINE {
                let place = |n: usize, k: usize| (n as f32 + (k as f32 + 0.5) / FINE as f32 - 1.0) / (PART - 2) as f32;
                let (across, down) = (place(x, k % FINE), place(y, k / FINE));
                let from = Vec3A::new(
                    f.middle.x + (across * 2.0 - 1.0) * f.half,
                    f.middle.y - 2.0 * f.half - 1.0,
                    f.high - down * (f.high - f.low),
                );
                let hit = tree.cast(from, Vec3A::Y, 4.0 * f.half + 2.0, |h| {
                    kind.looks[h.triangle as usize].is_there(uv(h.triangle, h.at))
                });
                if let Some(h) = hit {
                    // Leaves at the back get less light.
                    let deep = (h.far / (4.0 * f.half + 2.0)).clamp(0.0, 1.0);
                    let look = kind.looks[h.triangle as usize];
                    sum += look.at(uv(h.triangle, h.at), 0.05).colour * SHADE * (1.15 - 0.5 * deep);
                    there += 1;
                }
            }
            let c = (sum / there.max(1) as f32).to_array().map(stored);
            out.push([c[0], c[1], c[2], (there * 255 / (FINE * FINE)) as u8]);
        }
    }
    out
}

/// The picture that all share, in all sizes. As it gets smaller the crowns stay as full as they were.
pub fn picture(kinds: &[Kind]) -> Vec<Picture> {
    let mut all = Picture::new(SIDE, SIDE);
    let parts: Vec<Vec<[u8; 4]>> = kinds.par_iter().map(paint).collect();
    for (n, part) in parts.iter().enumerate() {
        let (x, y) = (n % (SIDE / PART) * PART, n / (SIDE / PART) * PART);
        for (row, own) in part.chunks_exact(PART).enumerate() {
            all.pixels[(y + row) * SIDE + x..][..PART].copy_from_slice(own);
        }
    }
    let full = |p: &Picture, scale: f32| {
        let there = p.pixels.iter().filter(|p| f32::from(p[3]) * scale >= f32::from(CUT)).count();
        there as f32 / p.pixels.len() as f32
    };
    let goal = full(&all, 1.0);
    // Colour under the holes too, or the edges of the leaves turn black.
    let mut mips = all.mips();
    for i in (0..mips.len() - 1).rev() {
        let small = mips[i + 1].clone();
        let own = &mut mips[i];
        for y in 0..own.high {
            for x in 0..own.wide {
                let to = &mut own.pixels[y * own.wide + x];
                if to[3] == 0 {
                    let from = small.pixels[y / 2 * small.wide + x / 2];
                    *to = [from[0], from[1], from[2], 0];
                }
            }
        }
    }
    for p in &mut mips[1..] {
        let (mut low, mut high) = (0.5f32, 6.0f32);
        for _ in 0..12 {
            let middle = (low + high) / 2.0;
            if full(p, middle) < goal { low = middle } else { high = middle }
        }
        p.pixels.iter_mut().for_each(|p| p[3] = (f32::from(p[3]) * high).min(255.0) as u8);
    }
    mips
}

/// The file with the opacity of that picture. The game does not look at the opacity in a picture of colours: without this
/// file every tree is a green rectangle.
pub fn holes(picture: &str) -> String {
    picture.replace(".color.", ".data.")
}

/// The boards of kind number `n`.
pub fn boards(corners: &[Vertex], n: usize, material: usize) -> Surface {
    let f = frame(corners);
    let part = PART as f32 / SIDE as f32;
    let from = Vec2::new((n % (SIDE / PART)) as f32, (n / (SIDE / PART)) as f32) * part;
    let edge = 1.0 / SIDE as f32;
    let mut s = Surface { material, ..Default::default() };
    for along in [Vec3::X, Vec3::Y] {
        for front in [1.0f32, -1.0] {
            let first = s.vertices.len() as u32;
            for (right, up) in [(-1.0f32, 0.0f32), (1.0, 0.0), (1.0, 1.0), (-1.0, 1.0)] {
                let pos = f.middle.extend(f.low + up * (f.high - f.low)) + along * right * f.half * front;
                // Lit like a round crown: at the sides from the side, at the top from above.
                let facing = along.cross(Vec3::Z) * front;
                let normal = (facing * 0.5 + along * right * front * 0.5 + Vec3::Z * (0.35 + 0.5 * up)).normalize();
                let u = from.x + if right < 0.0 { edge } else { part - edge };
                let v = from.y + if up > 0.0 { edge } else { part - edge };
                s.vertices.push(Vertex { pos, normal, uv: Vec2::new(u, 1.0 - v) });
            }
            s.indices.extend([0, 1, 2, 0, 2, 3].map(|i| first + i));
        }
    }
    s
}
