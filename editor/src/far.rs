//! What is seen of a map that is loaded by distance, beyond what is loaded: the ground as flat tiles and whatever stands
//! on it as boxes, on a grid of [`SQUARE`] metres, each square in the average colour of the material that is on top of it.
//! Small things are left out, and so is what one sees through, such as leaves.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use glam::{Affine3A, Vec2, Vec3};
use rayon::prelude::*;

use crate::build::palette_uv;
use crate::model::{COLLISION_DETAIL, Material, Object, Part, Shape, Vertex, World, pack_normal};

/// The one material of all of it, with [`PICTURE`].
pub const MATERIAL: &str = "agentic_stream_far";
/// The name of the picture with its colours.
pub const PICTURE: &str = "far.color.png";

const SQUARE: f32 = 4.0;
/// Heights are only sampled this far apart, in each direction.
const SAMPLE: f32 = SQUARE / 2.0;
/// Vertices of one node of a model.
const NODE: usize = 60_000;
/// Squares around a square that say how low the ground is there.
const AROUND: i32 = 3;
/// Objects wider than this are around the camera wherever it is on such a map, and always loaded.
const EVERYWHERE: f32 = 3000.0;

/// The side up to which pictures are looked at.
const PICTURE_SIDE: u32 = 128;
/// Steps of a colour that pass for the average of its material, so that the grain of a wall does not show as patches.
const GRAIN: u8 = 24;

/// How a material looks from far away: its picture in a few small sizes, because many materials share one picture with a
/// colour in each corner of it, so that only the place a triangle points at says what colour it has.
pub struct Look {
    /// Largest first, each half the one before: width, height and pixels.
    levels: Vec<(u32, u32, Vec<[u8; 3]>)>,
    mean: [u8; 3],
}

impl Look {
    fn plain(color: [u8; 3]) -> Self {
        Self {
            levels: vec![(1, 1, vec![color])],
            mean: color,
        }
    }

    /// Of a triangle with these texture coordinates, taken from the size of the picture in which it covers a pixel or two.
    fn color(&self, uv: [Vec2; 3]) -> [u8; 3] {
        let low = uv[0].min(uv[1]).min(uv[2]);
        let high = uv[0].max(uv[1]).max(uv[2]);
        let (width, height, _) = self.levels[0];
        let across = ((high.x - low.x) * width as f32).max((high.y - low.y) * height as f32);
        let level = (across / 1.5).max(1.0).log2().ceil() as usize;
        let (width, height, pixels) = &self.levels[level.min(self.levels.len() - 1)];
        let middle = (uv[0] + uv[1] + uv[2]) / 3.0;
        // A model has the bottom of the picture at 0.
        let x = (middle.x.rem_euclid(1.0) * *width as f32) as u32;
        let y = ((1.0 - middle.y).rem_euclid(1.0) * *height as f32) as u32;
        let color = pixels[(y.min(height - 1) * width + x.min(width - 1)) as usize];
        match color
            .iter()
            .zip(self.mean)
            .all(|(a, b)| a.abs_diff(b) < GRAIN)
        {
            true => self.mean,
            false => color,
        }
    }
}

/// The materials that can be seen from far away, by name.
pub type Looks = HashMap<String, Look>;

fn linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let c = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round() as u8
}

/// Width, height and pixels of a small version of a picture file.
fn pixels(path: &Path) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if path
        .extension()
        .is_none_or(|e| !e.eq_ignore_ascii_case("dds"))
    {
        let mut small = image::open(path).ok()?;
        // Only ever smaller: making a picture larger would blend what is seen with what is not.
        if small.width().max(small.height()) > PICTURE_SIDE {
            small = small.thumbnail(PICTURE_SIDE, PICTURE_SIDE);
        }
        let small = small.to_rgba8();
        let (width, height) = small.dimensions();
        return Some((width, height, small.pixels().map(|p| p.0).collect()));
    }
    let data = fs::read(path).ok()?;
    let word = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    if data.get(..4) != Some(b"DDS ") {
        return None;
    }
    let (mut height, mut width) = (word(12)?.max(1), word(16)?.max(1));
    let levels = word(28)?.max(1);
    let (mut at, format) = match data.get(84..88)? {
        b"DX10" => (148, word(128)?),
        b"DXT1" => (128, 71),
        b"DXT5" => (128, 77),
        _ => return None,
    };
    // Bytes of a block of 4 x 4, or of one pixel.
    let (side, size) = match format {
        71 | 72 => (4, 8),
        77 | 78 | 98 | 99 => (4, 16),
        28 | 29 => (1, 4),
        _ => return None,
    };
    let bytes = |w: u32, h: u32| (w.div_ceil(side) * h.div_ceil(side)) as usize * size;
    for _ in 1..levels {
        if width.max(height) <= PICTURE_SIDE {
            break;
        }
        at += bytes(width, height);
        (width, height) = ((width / 2).max(1), (height / 2).max(1));
    }
    let level = data.get(at..at + bytes(width, height))?;
    let mut out = vec![[0; 4]; (width * height) as usize];
    for (i, block) in level.chunks_exact(size).enumerate() {
        if side == 1 {
            out[i] = block.try_into().ok()?;
            continue;
        }
        let mut decoded = [0u8; 64];
        match format {
            71 | 72 => bcdec_rs::bc1(block, &mut decoded, 16),
            77 | 78 => bcdec_rs::bc3(block, &mut decoded, 16),
            _ => bcdec_rs::bc7(block, &mut decoded, 16),
        }
        let (bx, by) = (i as u32 % width.div_ceil(4), i as u32 / width.div_ceil(4));
        for (k, p) in decoded.chunks_exact(4).enumerate() {
            let (x, y) = (bx * 4 + k as u32 % 4, by * 4 + k as u32 / 4);
            if x < width && y < height {
                out[(y * width + x) as usize] = p.try_into().ok()?;
            }
        }
    }
    Some((width, height, out))
}

/// How a material looks from far away, or nothing when most of it is not there to see.
fn look(world: &World, root: &Path, m: &Material) -> Option<Look> {
    if m.translucent {
        return None;
    }
    let factor = [m.color[0], m.color[1], m.color[2]];
    let file = m.base.as_deref().and_then(|p| world.local_path(p));
    let Some((mut width, mut height, found)) = file.and_then(|p| pixels(&root.join(p))) else {
        // Without a picture the factor is the colour; a picture that the game brings itself leaves a middle grey.
        let grey = if m.base.is_some() { 0.2 } else { 1.0 };
        return Some(Look::plain(factor.map(|f| srgb(f * grey))));
    };
    let cut = m.alpha_ref.map_or(0, |a| (a * 255.0) as u8);
    let seen = found.iter().filter(|p| p[3] >= cut).count();
    if seen * 2 < found.len() {
        return None;
    }
    // Linear, and weighed by whether it is there to see.
    let mut level: Vec<[f32; 4]> = found
        .iter()
        .map(|p| {
            let there = if p[3] >= cut { 1.0 } else { 0.0 };
            let [r, g, b] = [0, 1, 2].map(|i| linear(p[i]) * factor[i] * there);
            [r, g, b, there]
        })
        .collect();
    let color = |p: [f32; 4]| [0, 1, 2].map(|i| srgb(p[i] / p[3].max(1e-6)));
    let mut levels = vec![];
    loop {
        levels.push((width, height, level.iter().map(|&p| color(p)).collect()));
        if width.max(height) == 1 {
            break;
        }
        let (w, h) = ((width / 2).max(1), (height / 2).max(1));
        level = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w * 2, i / w * 2);
                let at =
                    |x: u32, y: u32| level[(y.min(height - 1) * width + x.min(width - 1)) as usize];
                let four = [at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1)];
                std::array::from_fn(|k| four.iter().map(|p| p[k]).sum::<f32>() / 4.0)
            })
            .collect();
        (width, height) = (w, h);
    }
    let mean = color(level[0]);
    Some(Look { levels, mean })
}

pub fn looks(world: &World, root: &Path) -> Looks {
    let materials: Vec<_> = world.materials.values().collect();
    materials
        .par_iter()
        .filter_map(|m| Some((m.name.clone(), look(world, root, m)?)))
        .collect()
}

/// One square of the grid.
#[derive(Clone, Copy)]
struct Square {
    top: f32,
    floor: f32,
    color: [u8; 3],
    side: [u8; 3],
}

#[derive(Default)]
struct Grid {
    /// Highest surface that faces up or down at a point, by the point's number.
    tops: HashMap<(i32, i32), (f32, [u8; 3])>,
    /// Sums of the colours of what stands upright in a square, and how many.
    sides: HashMap<(i32, i32), ([u32; 3], u32)>,
    floors: HashMap<(i32, i32), f32>,
}

fn square_of(p: Vec3) -> (i32, i32) {
    ((p.x / SQUARE).floor() as i32, (p.y / SQUARE).floor() as i32)
}

impl Grid {
    fn floor(&mut self, p: Vec3) {
        let low = self.floors.entry(square_of(p)).or_insert(p.z);
        *low = low.min(p.z);
    }

    fn top(&mut self, at: (i32, i32), z: f32, color: [u8; 3]) {
        let top = self.tops.entry(at).or_insert((z, color));
        if z > top.0 {
            *top = (z, color);
        }
    }

    fn triangle(&mut self, [a, b, c]: [Vec3; 3], color: [u8; 3]) {
        let normal = (b - a).cross(c - a);
        let area = normal.length() / 2.0;
        if !(area > 0.0) {
            return;
        }
        for p in [a, b, c] {
            self.floor(p);
        }
        if (normal.z / 2.0 / area).abs() > 0.35 {
            let (a2, b2, c2) = (a.truncate(), b.truncate(), c.truncate());
            let whole = (b2 - a2).perp_dot(c2 - a2);
            let low = a2.min(b2).min(c2) / SAMPLE - 0.5;
            let high = a2.max(b2).max(c2) / SAMPLE - 0.5;
            let mut hit = false;
            for x in low.x.ceil() as i32..=high.x.floor() as i32 {
                for y in low.y.ceil() as i32..=high.y.floor() as i32 {
                    let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) * SAMPLE;
                    let u = (p - a2).perp_dot(c2 - a2) / whole;
                    let v = (b2 - a2).perp_dot(p - a2) / whole;
                    if u >= -1e-4 && v >= -1e-4 && u + v <= 1.0001 {
                        self.top((x, y), a.z + (b.z - a.z) * u + (c.z - a.z) * v, color);
                        hit = true;
                    }
                }
            }
            // Fine meshes have triangles that lie between the points.
            if !hit && whole.abs() > 0.4 {
                let p = (a + b + c) / 3.0;
                let at = ((p.x / SAMPLE).floor() as i32, (p.y / SAMPLE).floor() as i32);
                self.top(at, p.z, color);
            }
        } else {
            // Along the longest way across.
            let edges = [(a, b), (b, c), (c, a)];
            let flat = |e: &(Vec3, Vec3)| (e.1 - e.0).truncate().length();
            let (from, to) = *edges
                .iter()
                .max_by(|p, q| flat(p).total_cmp(&flat(q)))
                .unwrap_or(&edges[0]);
            let steps = (flat(&(from, to)) / SAMPLE).floor() as usize + 1;
            // A wall often stands on the line between two squares: both hear of it.
            let beside = normal.truncate().normalize_or_zero().extend(0.0) * 0.1;
            for i in 0..steps {
                let p = from.lerp(to, (i as f32 + 0.5) / steps as f32);
                let mut squares = [square_of(p - beside), square_of(p + beside)].to_vec();
                squares.dedup();
                for at in squares {
                    let side = self.sides.entry(at).or_default();
                    (0..3).for_each(|k| side.0[k] += color[k] as u32);
                    side.1 += 1;
                }
            }
        }
    }

    /// The squares of which at least two of the four points are covered, so that posts and wires are not.
    fn squares(&self) -> BTreeMap<(i32, i32), Square> {
        let mut found: HashMap<(i32, i32), Vec<(f32, [u8; 3])>> = HashMap::new();
        for (&(x, y), &top) in &self.tops {
            found
                .entry((x.div_euclid(2), y.div_euclid(2)))
                .or_default()
                .push(top);
        }
        // Where nothing near a square says how low the ground is, what is low in the whole of it does.
        let mut lows: Vec<f32> = self.floors.values().copied().collect();
        lows.sort_by(f32::total_cmp);
        let base = lows.get(lows.len() / 10).copied();
        let floor_near = |(x, y): (i32, i32)| {
            let near = (x - AROUND..=x + AROUND)
                .flat_map(|x| (y - AROUND..=y + AROUND).map(move |y| (x, y)));
            near.filter_map(|at| self.floors.get(&at).copied())
                .min_by(f32::total_cmp)
                .or(base)
        };
        found
            .into_iter()
            .filter(|(_, tops)| tops.len() >= 2)
            .map(|(at, mut tops)| {
                // The second highest: a roof that covers half of a square counts, a lamp on it does not.
                tops.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
                let (height, color) = tops[1];
                let floor = floor_near(at).unwrap_or(height);
                // Ground lies a little below the real one, roofs a little below theirs: what is loaded covers it.
                let raised = height - floor > 2.0;
                let (top, floor) = match raised {
                    true => ((height / 1.5).round() * 1.5 - 0.5, floor.floor()),
                    false => {
                        let ground = (height * 2.0).round() / 2.0 - 0.25;
                        (ground, ground)
                    }
                };
                let side = match self.sides.get(&at) {
                    Some((sum, n)) => sum.map(|s| (s / n) as u8),
                    None => color.map(|c| (c as u32 * 4 / 5) as u8),
                };
                (
                    at,
                    Square {
                        top,
                        floor,
                        color,
                        side,
                    },
                )
            })
            .collect()
    }
}

/// Colours of the picture that are one for the far view, so that more squares join.
fn rounded(color: [u8; 3]) -> [u8; 3] {
    color.map(|c| ((c as u32 + 8) / 17 * 17) as u8)
}

/// Flat shapes with the same height and colour become one.
#[derive(Default)]
struct Mesh {
    vertices: Vec<Vertex>,
    corner: Vec3,
}

impl Mesh {
    fn quad(&mut self, corners: [Vec3; 4], normal: Vec3, color: [u8; 3]) {
        let uv = palette_uv(color).to_array();
        let normal = pack_normal(normal);
        self.vertices.extend(corners.map(|p| Vertex {
            pos: (p - self.corner).to_array(),
            normal,
            uv,
        }));
    }

    fn tops(&mut self, squares: &BTreeMap<(i32, i32), Square>) {
        let key = |s: &Square| ((s.top * 4.0).round() as i32, rounded(s.color));
        let mut done: HashMap<(i32, i32), bool> = HashMap::new();
        // By rows, so that each rectangle starts at its lowest corner.
        let mut order: Vec<_> = squares.keys().copied().collect();
        order.sort_by_key(|&(x, y)| (y, x));
        for (x, y) in order {
            if done.contains_key(&(x, y)) {
                continue;
            }
            let like = key(&squares[&(x, y)]);
            let fits = |done: &HashMap<(i32, i32), bool>, x, y| {
                !done.contains_key(&(x, y)) && squares.get(&(x, y)).is_some_and(|s| key(s) == like)
            };
            let wide = 1 + (x + 1..).take_while(|&i| fits(&done, i, y)).count() as i32;
            let deep = 1
                + (y + 1..)
                    .take_while(|&j| (x..x + wide).all(|i| fits(&done, i, j)))
                    .count() as i32;
            for i in x..x + wide {
                for j in y..y + deep {
                    done.insert((i, j), true);
                }
            }
            let at = |i: i32, j: i32| {
                Vec3::new(i as f32 * SQUARE, j as f32 * SQUARE, like.0 as f32 / 4.0)
            };
            let corners = [
                at(x, y),
                at(x + wide, y),
                at(x + wide, y + deep),
                at(x, y + deep),
            ];
            self.quad(corners, Vec3::Z, like.1);
        }
    }

    fn walls(&mut self, squares: &BTreeMap<(i32, i32), Square>) {
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            // Line of the edge and place along it -> bottom, top, colour.
            let mut edges: BTreeMap<(i32, i32), (i32, i32, [u8; 3])> = BTreeMap::new();
            for (&(x, y), s) in squares {
                let below = squares.get(&(x + dx, y + dy)).map_or(s.floor, |n| n.top);
                if s.top - below < 0.1 {
                    continue;
                }
                let at = if dx != 0 { (x, y) } else { (y, x) };
                let whole = |z: f32| (z * 4.0).round() as i32;
                edges.insert(at, (whole(below), whole(s.top), rounded(s.side)));
            }
            let mut edges = edges.into_iter().peekable();
            while let Some(((line, from), like)) = edges.next() {
                let mut to = from + 1;
                while edges
                    .next_if(|e| e.0 == (line, to) && e.1 == like)
                    .is_some()
                {
                    to += 1;
                }
                let across = (line + i32::from(dx + dy > 0)) as f32 * SQUARE;
                let point = |along: i32, z: i32| {
                    let along = along as f32 * SQUARE;
                    let (x, y) = if dx != 0 {
                        (across, along)
                    } else {
                        (along, across)
                    };
                    Vec3::new(x, y, z as f32 / 4.0)
                };
                let (bottom, top, color) = like;
                // Counter-clockwise seen from outside.
                let (a, b) = if dx - dy > 0 { (from, to) } else { (to, from) };
                let corners = [
                    point(a, bottom),
                    point(b, bottom),
                    point(b, top),
                    point(a, top),
                ];
                self.quad(corners, Vec3::new(dx as f32, dy as f32, 0.0), color);
            }
        }
    }

    fn shape(self, name: &str) -> Option<Shape> {
        if self.vertices.is_empty() {
            return None;
        }
        let (mut parts, mut indices) = (vec![], vec![]);
        for (node, quads) in self.vertices.chunks(NODE).enumerate() {
            let first_index = indices.len() as u32;
            for q in 0..quads.len() as u32 / 4 {
                indices.extend([0, 1, 2, 0, 2, 3].map(|i| q * 4 + i));
            }
            parts.push(Part {
                node: format!("far{node}_a2"),
                detail: 2,
                material: MATERIAL.into(),
                first_vertex: (node * NODE) as u32,
                vertex_count: quads.len() as u32,
                first_index,
                index_count: indices.len() as u32 - first_index,
            });
        }
        Some(Shape::new(
            name.into(),
            parts,
            self.vertices,
            indices,
            false,
            None,
            None,
        ))
    }
}

/// The far view of these objects, placed at `corner`.
pub fn view(
    name: &str,
    objects: &[(&Object, &Shape)],
    looks: &Looks,
    corner: Vec3,
) -> Option<Shape> {
    let mut grid = Grid::default();
    for (o, shape) in objects {
        let drawn = |p: &&Part| p.detail != COLLISION_DETAIL;
        // The simplest version that the model has of itself is more than enough.
        let Some(coarsest) = shape.parts.iter().filter(drawn).map(|p| p.detail).min() else {
            continue;
        };
        let t: Affine3A = o.transform();
        let size = (shape.center() - Vec3::ZERO, shape.radius());
        if size.1 * 2.0 * t.matrix3.x_axis.length().max(t.matrix3.y_axis.length()) > EVERYWHERE {
            continue;
        }
        let (vertices, indices) = (shape.vertices(), shape.indices());
        for p in shape.parts.iter().filter(|p| p.detail == coarsest) {
            let Some(look) = looks.get(&p.material) else {
                continue;
            };
            let from = p.first_index as usize;
            for triangle in indices[from..from + p.index_count as usize].chunks_exact(3) {
                let three: [&Vertex; 3] =
                    std::array::from_fn(|i| &vertices[(p.first_vertex + triangle[i]) as usize]);
                let corners = three.map(|v| t.transform_point3(v.pos.into()));
                grid.triangle(corners, look.color(three.map(|v| Vec2::from(v.uv))));
            }
        }
    }
    let squares = grid.squares();
    let mut mesh = Mesh {
        corner,
        ..Default::default()
    };
    mesh.tops(&squares);
    mesh.walls(&squares);
    mesh.shape(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A house of 8 by 12 metres and 6 high, a post beside it, and the road under both.
    #[test]
    fn a_house_becomes_a_box_on_the_ground() {
        let mut grid = Grid::default();
        let mut quad = |q: [[f32; 3]; 4], color| {
            let q = q.map(Vec3::from);
            grid.triangle([q[0], q[1], q[2]], color);
            grid.triangle([q[0], q[2], q[3]], color);
        };
        let flat = |x0: f32, y0: f32, x1: f32, y1: f32, z: f32| {
            [[x0, y0, z], [x1, y0, z], [x1, y1, z], [x0, y1, z]]
        };
        quad(flat(-8.0, -8.0, 24.0, 24.0, 0.0), [68, 68, 68]);
        quad(flat(0.0, 0.0, 8.0, 12.0, 6.0), [153, 51, 51]);
        quad(flat(16.0, 16.0, 16.3, 16.3, 9.0), [0, 0, 0]);
        let ground = [[0.0, 0.0], [8.0, 0.0], [8.0, 12.0], [0.0, 12.0], [0.0, 0.0]];
        for edge in ground.windows(2) {
            let ([x0, y0], [x1, y1]) = (edge[0], edge[1]);
            let side = [[x0, y0, 0.0], [x1, y1, 0.0], [x1, y1, 6.0], [x0, y0, 6.0]];
            quad(side, [204, 187, 170]);
        }
        let squares = grid.squares();
        assert_eq!(squares.len(), 64);
        assert_eq!(squares.values().filter(|s| s.top > 5.0).count(), 6);
        assert!(squares[&(4, 4)].top < 0.0, "the post is not seen");

        let mut mesh = Mesh::default();
        mesh.tops(&squares);
        let tops = mesh.vertices.len() / 4;
        assert!((2..=7).contains(&tops), "{tops}");
        mesh.walls(&squares);
        assert_eq!(mesh.vertices.len() / 4 - tops, 4, "one wall on each side");
        // Every wall faces away from the house.
        for q in mesh.vertices[tops * 4..].chunks_exact(4) {
            let [a, b, c] = [0, 1, 2].map(|i| Vec3::from(q[i].pos));
            let out = (b - a).cross(c - a).normalize();
            let away = (a + c) / 2.0 - Vec3::new(4.0, 6.0, (a.z + c.z) / 2.0);
            assert!(out.dot(away) > 0.0, "{a} {b} {c}");
        }
    }

    #[test]
    fn the_colour_of_a_picture_is_its_average_where_it_is_seen() {
        let folder = std::env::temp_dir().join(format!("agentic-far-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let picture = image::RgbaImage::from_fn(8, 8, |x, _| {
            image::Rgba(if x < 6 {
                [200, 100, 50, 255]
            } else {
                [0, 0, 0, 0]
            })
        });
        picture.save(folder.join("a.png")).unwrap();
        let world = World::default();
        let material = |alpha: bool| {
            let v = serde_json::json!({"alphaTest": alpha, "alphaRef": 127, "Stages": [{"baseColorMap": "a.png"}]});
            Material::parse("m", &v).unwrap()
        };
        let got = look(&world, &folder, &material(true)).unwrap();
        assert_eq!(got.mean, [200, 100, 50]);
        // A picture with two colours: a triangle that points at one has that one, one that covers it all their average.
        let two = image::RgbImage::from_fn(64, 64, |x, _| {
            image::Rgb(if x < 32 { [255, 0, 0] } else { [0, 0, 255] })
        });
        two.save(folder.join("a.png")).unwrap();
        let got = look(&world, &folder, &material(false)).unwrap();
        let at = |u: f32| [Vec2::new(u, 0.5); 3];
        assert_eq!(got.color(at(0.1)), [255, 0, 0]);
        assert_eq!(got.color(at(0.9)), [0, 0, 255]);
        assert_eq!(
            got.color([Vec2::ZERO, Vec2::X * 8.0, Vec2::ONE * 8.0]),
            got.mean
        );
        fs::remove_dir_all(folder).ok();
    }
}
