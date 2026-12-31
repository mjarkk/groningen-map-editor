//! How a square looks from far away: a simple shape with one picture on it, in which all that the shape leaves out is painted.
//!
//! What can be seen from above gets its colours from above, like an aerial photo. Walls get theirs from the front, per
//! flat piece. The colours are found by sending a ray to the original for every pixel.

use glam::{Vec2, Vec3, Vec3A};
use meshopt::SimplifyOptions;
use rayon::prelude::*;

use crate::cdae::{Surface, Vertex};
use crate::looks::{Point, stored};
use crate::mesh;
use crate::pixels::Picture;
use crate::rays::{Grid, Hit, Tree};
use crate::solid::spread;
use crate::split::{Soup, loose_parts, trims, widths};

pub struct Spec {
    /// Metres of the square.
    pub side: f32,
    /// Metres of a pixel.
    pub pixel: f32,
    /// Metres that the shape may be off.
    pub error: f32,
    /// Loose parts that are less wide are left out.
    pub narrow: f32,
    /// Metres that a flat piece may be thick.
    pub slab: f32,
}

pub const MIDDLE: Spec = Spec { side: 256.0, pixel: 0.25, error: 0.25, narrow: 0.4, slab: 0.6 };
pub const COARSE: Spec = Spec { side: 1024.0, pixel: 1.0, error: 0.9, narrow: 1.5, slab: 1.8 };

const GUTTER: usize = 2;
/// How far a trim may be from what it hangs on.
const GAP: f32 = 0.35;

/// What the far view is made of.
pub trait Source: Sync {
    fn soup(&self) -> &Soup;
    /// Whether a triangle belongs to the shape: no glass, no wire fence.
    fn is_solid(&self, triangle: usize) -> bool;
    fn both_sides(&self, triangle: usize) -> bool;
    fn is_there(&self, triangle: usize, uv: Vec2) -> bool;
    /// `scale` is how much of the picture a metre covers.
    fn at(&self, triangle: usize, uv: Vec2, size: f32) -> Point;
}

pub struct Far {
    pub surface: Surface,
    pub colour: Picture,
    pub rough: Picture,
    pub glow: Option<Picture>,
}

struct Chart {
    from: Vec3,
    right: Vec3,
    up: Vec3,
    out: Vec3,
    /// Along right and up.
    low: Vec2,
    high: Vec2,
    triangles: Vec<usize>,
    /// Of its first pixel in the picture.
    at: (usize, usize),
}

impl Chart {
    fn flat(&self, p: Vec3) -> Vec2 {
        Vec2::new((p - self.from).dot(self.right), (p - self.from).dot(self.up))
    }
    fn size(&self, pixel: f32) -> (usize, usize) {
        let d = (self.high - self.low) / pixel;
        (d.x.ceil() as usize + 1 + 2 * GUTTER, d.y.ceil() as usize + 1 + 2 * GUTTER)
    }
}

/// Metres between the places where a large triangle may show.
const SEEN: f32 = 5.0;

/// Its middle, and a point near each corner.
fn samples(t: &[Vec3; 3]) -> [Vec3; 4] {
    let middle = (t[0] + t[1] + t[2]) / 3.0;
    [middle, middle.lerp(t[0], 0.75), middle.lerp(t[1], 0.75), middle.lerp(t[2], 0.75)]
}

/// The shape: solid things that are large enough, with fewer triangles, and none that nobody can see.
fn shape(source: &impl Source, spec: &Spec, tree: &Tree) -> Vec<[Vec3; 3]> {
    let soup = source.soup();
    let parts = loose_parts(soup);
    let wide = widths(soup, &parts);
    let trim = trims(soup, &parts, tree, 40.0 * spec.narrow, GAP);
    let up = |i: usize| {
        let t = soup.triangle(i).map(|v| v.pos);
        (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero().z
    };
    let kept = (0..soup.len()).filter(|i| {
        source.is_solid(*i) && wide[*i] >= spec.narrow && !trim[parts[*i] as usize] && up(*i) > -0.8
    });
    let corners = kept.flat_map(|i| soup.triangle(i)).map(|v| v.pos);
    let (place, indices) = mesh::weld(corners, spec.error * 0.1);
    let border = |p: &Vec3| [p.x, p.y].iter().any(|v| *v <= 0.02 || *v >= spec.side - 0.02);
    let stays: Vec<bool> = place.iter().map(border).collect();
    let less = mesh::simplify_bare(&place, &indices, spec.error, &stays, SimplifyOptions::Prune);

    let mut views = vec![Vec3::Z];
    for (count, height) in [(8, 0.12f32), (8, 0.7), (4, 1.5)] {
        views.extend((0..count).map(|k| {
            let (y, x) = (k as f32 / count as f32 * std::f32::consts::TAU + height).sin_cos();
            Vec3::new(x, y, height).normalize()
        }));
    }
    let seen = |t: &[Vec3; 3]| {
        let out = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
        // Most of a large one can lie under something else: water goes on below the houses beside it.
        let mut points: Vec<(Vec3A, Vec3A)> = samples(t).iter().map(|p| ((*p).into(), out.into())).collect();
        spread(t.map(Vec3A::from), SEEN, SEEN, &mut points);
        points.iter().any(|(p, _)| {
            let from = Vec3::from(*p) + out * (spec.error + 0.05);
            let open = |d: &&Vec3| d.dot(out) > 0.03;
            views.iter().filter(open).any(|d| {
                tree.cast(from.into(), (*d).into(), 90.0, |h| source.is_solid(h.triangle as usize)).is_none()
            })
        })
    };
    let all: Vec<[Vec3; 3]> = less.chunks_exact(3).map(|t| [0, 1, 2].map(|i| place[t[i] as usize])).collect();
    all.into_par_iter().filter(|t| (t[1] - t[0]).cross(t[2] - t[0]).length() > 1e-4 && seen(t)).collect()
}

/// Flat pieces, for what cannot be seen from above.
fn charts(triangles: &[[Vec3; 3]], mut rest: Vec<usize>, spec: &Spec) -> Vec<Chart> {
    let cross = |i: usize| (triangles[i][1] - triangles[i][0]).cross(triangles[i][2] - triangles[i][0]);
    let mut out = vec![];
    rest.sort_by(|a, b| cross(*b).length().total_cmp(&cross(*a).length()));
    let normals: Vec<Vec3> = (0..triangles.len()).map(|i| cross(i).normalize_or(Vec3::Z)).collect();
    let step = 2.0 * spec.slab.max(1.0);

    // Which triangles are where, to find those beside another one.
    let room = 3.0 * step;
    let cells = |i: usize, more: f32| {
        let t = triangles[i];
        let low = ((t[0].min(t[1]).min(t[2]) - more) / room).floor().as_ivec3();
        let high = ((t[0].max(t[1]).max(t[2]) + more) / room).floor().as_ivec3();
        let x = move |z, y| (low.x..=high.x).map(move |x| [x, y, z]);
        (low.z..=high.z).flat_map(move |z| (low.y..=high.y).flat_map(move |y| x(z, y)))
    };
    let mut places: crate::util::FastMap<[i32; 3], Vec<usize>> = Default::default();
    for i in &rest {
        cells(*i, 0.0).for_each(|c| places.entry(c).or_default().push(*i));
    }

    let mut taken = vec![false; triangles.len()];
    for seed in rest {
        if taken[seed] {
            continue;
        }
        let normal = normals[seed];
        let from = triangles[seed][0];
        let right = Vec3::Z.cross(normal).try_normalize().unwrap_or(Vec3::X);
        let up = normal.cross(right);
        let flat = |p: Vec3| Vec2::new((p - from).dot(right), (p - from).dot(up));
        let same = |i: usize| {
            normals[i].dot(normal) > 0.8 && triangles[i].iter().all(|p| (*p - from).dot(normal).abs() < spec.slab)
        };
        let around = |i: usize| {
            let t = triangles[i].map(flat);
            (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2]))
        };
        let mut c = Chart {
            from,
            right,
            up,
            out: normal,
            low: Vec2::MAX,
            high: Vec2::MIN,
            triangles: vec![seed],
            at: (0, 0),
        };
        taken[seed] = true;
        // From the seed on, all that are about as close as a pixel or two.
        let mut next = 0;
        while let Some(&i) = c.triangles.get(next) {
            next += 1;
            let (low, high) = around(i);
            (c.low, c.high) = (c.low.min(low), c.high.max(high));
            for cell in cells(i, step) {
                let Some(list) = places.get_mut(&cell) else { continue };
                list.retain(|j| !taken[*j]);
                for &j in list.iter() {
                    let (l, h) = around(j);
                    if same(j) && l.cmple(high + step).all() && h.cmpge(low - step).all() {
                        taken[j] = true;
                        c.triangles.push(j);
                    }
                }
            }
        }
        out.push(c);
    }
    out
}

/// Gives every chart a place outside the square of `above` pixels at the start; false when they do not fit.
fn place(charts: &mut [Chart], above: usize, wide: usize, high: usize, pixel: f32) -> bool {
    let mut order: Vec<usize> = (0..charts.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(charts[*i].size(pixel).1));
    // Free areas: beside the aerial photo and under it. Filled in rows.
    let areas = [(above, 0, wide - above, above.min(high)), (0, above, wide, high.saturating_sub(above))];
    let mut rows: Vec<(usize, usize, usize, usize)> = vec![];
    let mut used = [0, 0];
    'charts: for i in order {
        let (w, h) = charts[i].size(pixel);
        if let Some(row) = rows.iter_mut().find(|r| r.2 >= w && r.3 >= h) {
            charts[i].at = (row.0, row.1);
            row.0 += w;
            row.2 -= w;
            continue;
        }
        for (a, area) in areas.iter().enumerate() {
            if area.2 >= w && area.3 - used[a] >= h {
                charts[i].at = (area.0, area.1 + used[a]);
                rows.push((area.0 + w, area.1 + used[a], area.2 - w, h));
                used[a] += h;
                continue 'charts;
            }
        }
        return false;
    }
    true
}

/// Fills what has no colour from the smaller versions, so that nothing foreign shows at the edges.
fn fill(p: Picture) -> Picture {
    let mips = p.mips();
    let mut last: Option<Picture> = None;
    for mut own in mips.into_iter().rev() {
        if let Some(small) = last {
            for y in 0..own.high {
                for x in 0..own.wide {
                    let to = &mut own.pixels[y * own.wide + x];
                    if to[3] == 0 {
                        *to = small.pixels[(y / 2).min(small.high - 1) * small.wide + (x / 2).min(small.wide - 1)];
                    }
                }
            }
        }
        last = Some(own);
    }
    let mut out = last.expect("a picture has one size at least");
    out.pixels.iter_mut().for_each(|p| p[3] = 255);
    out
}

pub fn build(source: &impl Source, spec: &Spec) -> Option<Far> {
    let soup = source.soup();
    if soup.len() == 0 {
        return None;
    }
    let tree = soup.tree();
    let triangles = shape(source, spec, &tree);
    if triangles.is_empty() {
        return None;
    }
    let counts = |h: &Hit, along: Vec3A| {
        let i = h.triangle as usize;
        let t = soup.triangle(i);
        if !source.both_sides(i) {
            let out = (t[1].pos - t[0].pos).cross(t[2].pos - t[0].pos);
            if Vec3A::from(out).dot(along) >= 0.0 {
                return false;
            }
        }
        let uv = t[0].uv + (t[1].uv - t[0].uv) * h.at[0] + (t[2].uv - t[0].uv) * h.at[1];
        source.is_there(i, uv)
    };
    let (mut above, mut walls) = (vec![], vec![]);
    for (i, t) in triangles.iter().enumerate() {
        let out = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
        // Where something stands on it the picture shows that, but then so does the view.
        let open = out.z > 0.45
            && samples(t).iter().any(|p| {
                let top = Vec3A::new(p.x, p.y, p.z + 300.0);
                let deep = 300.0 - 2.0 * spec.error;
                tree.cast(top, Vec3A::NEG_Z, deep, |h| counts(h, Vec3A::NEG_Z)).is_none()
            });
        if open { above.push(i) } else { walls.push(i) }
    }
    let mut charts = charts(&triangles, walls, spec);

    // Little to see needs few pixels.
    let less = match soup.len() {
        0..3000 => 4,
        3000..25_000 => 2,
        _ => 1,
    };
    let mut photo = (spec.side / spec.pixel) as usize / less;
    if above.is_empty() {
        photo = 16;
    }
    let goal = spec.pixel * less.min(2) as f32;
    let (mut wide, mut high, mut pixel) = (photo, photo, goal);
    if !charts.is_empty() {
        (wide, high) = (2 * photo, photo);
        while !place(&mut charts, photo, wide, high, pixel) {
            if pixel < 1.25 * goal {
                pixel *= 1.12;
            } else if wide < 2048 || high < 2048 {
                (wide, high) = if high < wide { (wide, 2 * high) } else { (2 * wide, high) };
                pixel = goal;
            } else {
                pixel *= 1.12;
            }
        }
    }

    // Colours.
    let reach = 2.0 * spec.slab + 0.4;
    let colour = |hit: Hit, size: f32| -> Point {
        let i = hit.triangle as usize;
        let t = soup.triangle(i);
        let uv = t[0].uv + (t[1].uv - t[0].uv) * hit.at[0] + (t[2].uv - t[0].uv) * hit.at[1];
        let world = (t[1].pos - t[0].pos).cross(t[2].pos - t[0].pos).length();
        let (a, b) = (t[1].uv - t[0].uv, t[2].uv - t[0].uv);
        let scale = (a.perp_dot(b).abs() / world.max(1e-9)).sqrt();
        source.at(i, uv, scale * size)
    };
    let look = |g: Grid, size: f32| -> Vec<Option<Point>> {
        let seen = tree.grid(&g, |h| counts(h, g.along));
        seen.into_iter().map(|h| h.map(|h| colour(h, size))).collect()
    };
    let mut points: Vec<Option<Point>> = vec![None; wide * high];
    if !above.is_empty() {
        let size = spec.side / photo as f32;
        const ROWS: usize = 64;
        points.par_chunks_mut(wide * ROWS).take(photo.div_ceil(ROWS)).enumerate().for_each(|(n, part)| {
            let first = n * ROWS;
            // North is up.
            let g = Grid {
                from: Vec3A::new(0.5 * size, spec.side - (first as f32 + 0.5) * size, 900.0),
                right: Vec3A::X * size,
                down: Vec3A::NEG_Y * size,
                along: Vec3A::NEG_Z,
                far: 1000.0,
                wide: photo,
                high: ROWS.min(photo - first),
            };
            let own = look(g, size);
            part.chunks_mut(wide).zip(own.chunks(photo)).for_each(|(to, from)| to[..photo].copy_from_slice(from));
        });
    }
    let painted: Vec<(usize, Vec<Option<Point>>)> = charts
        .par_iter()
        .map(|c| {
            let (w, h) = c.size(pixel);
            let left = c.low.x + (0.5 - GUTTER as f32) * pixel;
            let top = c.high.y - (0.5 - GUTTER as f32) * pixel;
            let from = c.from + c.right * left + c.up * top + c.out * (spec.slab + 0.3);
            let g = Grid {
                from: from.into(),
                right: (c.right * pixel).into(),
                down: (-c.up * pixel).into(),
                along: (-c.out).into(),
                far: reach,
                wide: w,
                high: h,
            };
            (w, look(g, pixel))
        })
        .collect();
    for (c, (w, own)) in charts.iter().zip(painted) {
        for (i, p) in own.into_iter().enumerate() {
            points[(c.at.1 + i / w) * wide + c.at.0 + i % w] = p;
        }
    }
    let paint = |of: &dyn Fn(&Point) -> [u8; 3]| {
        let mut p = Picture::new(wide, high);
        for (to, from) in p.pixels.iter_mut().zip(&points) {
            if let Some(from) = from {
                let [r, g, b] = of(from);
                *to = [r, g, b, 255];
            }
        }
        fill(p)
    };
    let picture = paint(&|p| p.colour.to_array().map(stored));
    let rough = paint(&|p| [(p.rough.clamp(0.0, 1.0) * 255.0) as u8; 3]);
    let glows = points.iter().flatten().any(|p| p.glow != Vec3::ZERO);
    let glow = glows.then(|| {
        let mut p = Picture::new(wide, high);
        for (to, from) in p.pixels.iter_mut().zip(&points) {
            let own = from.map_or(Vec3::ZERO, |p| p.glow).to_array().map(stored);
            *to = [own[0], own[1], own[2], 255];
        }
        p
    });

    // The shape with its places in the picture.
    let mut around: crate::util::FastMap<[u32; 3], Vec<u32>> = Default::default();
    let key = |p: Vec3| p.to_array().map(f32::to_bits);
    let crosses: Vec<Vec3> = triangles.iter().map(|t| (t[1] - t[0]).cross(t[2] - t[0])).collect();
    for (i, t) in triangles.iter().enumerate() {
        t.iter().for_each(|p| around.entry(key(*p)).or_default().push(i as u32));
    }
    let normal = |i: usize, p: Vec3| {
        let own = crosses[i].normalize_or(Vec3::Z);
        let near = around[&key(p)].iter().map(|j| crosses[*j as usize]);
        near.filter(|c| c.normalize_or_zero().dot(own) > 0.75).sum::<Vec3>().normalize_or(own)
    };
    let mut corners = Vec::with_capacity(triangles.len() * 3);
    let mut add = |i: usize, uv: &dyn Fn(Vec3) -> Vec2| {
        corners.extend(triangles[i].map(|p| {
            let at = uv(p) / Vec2::new(wide as f32, high as f32);
            Vertex { pos: p, normal: normal(i, p), uv: Vec2::new(at.x, 1.0 - at.y) }
        }));
    };
    let size = spec.side / photo as f32;
    for i in above {
        add(i, &|p| Vec2::new(p.x, spec.side - p.y) / size);
    }
    for c in &charts {
        for i in &c.triangles {
            add(*i, &|p| {
                let f = c.flat(p);
                let own = Vec2::new(f.x - c.low.x, c.high.y - f.y) / pixel + GUTTER as f32;
                own + Vec2::new(c.at.0 as f32, c.at.1 as f32)
            });
        }
    }
    let surface = mesh::tidy(&mesh::index(0, corners.into_iter()));
    Some(Far { surface, colour: picture, rough, glow })
}
