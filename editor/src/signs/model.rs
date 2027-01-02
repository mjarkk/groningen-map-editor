//! The model of one sign, made of what `shared::signs::draw` gives: a thin sheet and its posts, in plain colours.
//!
//! What is drawn on a sheet does not lie in layers over each other. From afar these would flicker, because a place in the city is only known to
//! about a millimetre, and further apart one would see them from the side. So each colour gets only what is seen of it, and all lie in one plane.

use std::f32::consts::TAU;
use std::sync::Arc;

use glam::{DVec2, Vec2, Vec3};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use serde_json::json;
use shared::signs::draw::{Drawn, Paint, draw};
use shared::signs::{Color, Design, Values};
use shared::tile::{AUTOMATIC_SIGNS as FOLDER, COLLISION_DETAIL};

use crate::build::Mesh;
use crate::model::{Material, Shape, Vertex, pack_normal};

/// Posts go so far into the ground, which is never quite flat.
const IN_GROUND: f32 = 0.25;
/// The top of a post stays so far below the edge of the sheet.
const BELOW_EDGE: f64 = 20.0;
/// Of the edge and of a plain back.
const METAL: &str = "metal";
/// The name of the material that hidden collision geometry has.
const COLLISION: &str = "collision";

/// Closed, without its first point again at the end.
type Ring = Vec<[f64; 2]>;
/// An outline with its holes.
type Area = Vec<Ring>;

/// How a sign is made from afar.
struct Level {
    /// Pixels that the longest side of the sheet covers at least while this is used.
    from: f32,
    /// How far outlines may be off, and sides of what is left out, as a part of the longest side.
    off: f64,
    smallest: f64,
    /// Sides of a post.
    sides: usize,
}

const LEVELS: [Level; 3] = [
    Level { from: 200.0, off: 0.0, smallest: 0.0, sides: 12 },
    Level { from: 24.0, off: 0.002, smallest: 0.005, sides: 6 },
    Level { from: 8.0, off: 0.016, smallest: 0.08, sides: 4 },
];
/// The last one: a sheet in one colour, on thin posts.
const LAST: Level = Level { from: 0.0, off: 0.05, smallest: 0.0, sides: 3 };
/// As other models: drawn from two pixels in size.
const SMALLEST: i32 = 2;

/// Where things are, in metres from the place of the sign. Its y axis points to who reads it, so the right of the reader is at minus x.
struct Places {
    /// Height of the middle of the sheet.
    middle: f32,
    front: f32,
    back: f32,
}

impl Places {
    fn on_front(&self, p: [f64; 2]) -> Vec3 {
        Vec3::new(-metres(p[0]), self.front, self.middle + metres(p[1]))
    }

    fn on_back(&self, p: [f64; 2]) -> Vec3 {
        Vec3::new(metres(p[0]), self.back, self.middle + metres(p[1]))
    }
}

fn metres(mm: f64) -> f32 {
    (mm / 1000.0) as f32
}

fn half(ring: &[[f64; 2]]) -> f64 {
    let sides = ring.iter().zip(ring.iter().cycle().skip(1));
    sides.map(|(a, b)| a[0] * b[1] - a[1] * b[0]).sum::<f64>() / 2.0
}

/// The same with fewer points, nowhere further off than `off`. None when nothing is left.
fn simpler(ring: &[[f64; 2]], off: f64) -> Option<Ring> {
    fn between(ring: &[[f64; 2]], a: usize, b: usize, off: f64, kept: &mut Vec<usize>) {
        let at = |i: usize| DVec2::from(ring[i % ring.len()]);
        let (from, along) = (at(a), at(b) - at(a));
        let far = |i: usize| {
            let t = (at(i) - from).dot(along) / along.length_squared().max(1e-12);
            at(i).distance(from + along * t.clamp(0.0, 1.0))
        };
        if let Some(i) = (a + 1..b).max_by(|i, j| far(*i).total_cmp(&far(*j))).filter(|i| far(*i) > off) {
            between(ring, a, i, off, kept);
            kept.push(i);
            between(ring, i, b, off, kept);
        }
    }
    if off == 0.0 {
        return (ring.len() > 2).then(|| ring.to_vec());
    }
    let first = DVec2::from(*ring.first()?);
    let other = (1..ring.len()).max_by(|i, j| first.distance(ring[*i].into()).total_cmp(&first.distance(ring[*j].into())))?;
    let mut kept = vec![0];
    between(ring, 0, other, off, &mut kept);
    kept.push(other);
    between(ring, other, ring.len(), off, &mut kept);
    (kept.len() > 2).then(|| kept.into_iter().map(|i| ring[i]).collect())
}

/// What is seen of each paint: that over which nothing else lies.
fn seen(paints: &[Paint], off: f64, smallest: f64) -> Vec<(Color, Vec<Area>)> {
    let least = smallest * smallest;
    let ring = |r: &Ring| simpler(r, off).filter(|r| half(r).abs() > least);
    let rings = |p: &Paint| -> Vec<Ring> {
        let areas = p.areas.iter().filter_map(|a| Some((ring(&a.outer)?, &a.holes)));
        areas.flat_map(|(outer, holes)| std::iter::once(outer).chain(holes.iter().filter_map(&ring))).collect()
    };
    let mut over: Vec<Ring> = vec![];
    let mut out = vec![];
    for paint in paints.iter().rev() {
        let own = rings(paint);
        if own.is_empty() {
            continue;
        }
        // `over` is what a union gave, so its rings do not cross.
        let shown: Vec<Area> = own.overlay(&over, OverlayRule::Difference, FillRule::EvenOdd);
        over = own.overlay(&over, OverlayRule::Union, FillRule::EvenOdd).concat();
        out.push((paint.color.clone(), shown));
    }
    out.reverse();
    out
}

fn linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// The colour of all this together from afar.
fn together(seen: &[(Color, Vec<Area>)]) -> Option<Color> {
    let (mut sum, mut all) = ([0.0; 3], 0.0);
    for (color, areas) in seen {
        // Holes go the other way round.
        let size = areas.iter().flatten().map(|r| half(r)).sum::<f64>().abs() as f32;
        let rgb = color.rgb()?.map(linear);
        (0..3).for_each(|i| sum[i] += rgb[i] * size);
        all += size;
    }
    let screen = |c: f32| if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    let [r, g, b] = (all > 0.0).then(|| sum.map(|c| (screen(c / all) * 255.0).round().clamp(0.0, 255.0) as u8))?;
    Some(Color(format!("#{r:02x}{g:02x}{b:02x}")))
}

struct Maker {
    mesh: Mesh,
    detail: i32,
}

impl Maker {
    /// A triangle that is seen from where its normals point.
    fn triangle(&mut self, material: &str, mut corners: [(Vec3, Vec3); 3]) {
        let [a, b, c] = corners.map(|c| c.0);
        let n = (b - a).cross(c - a);
        if n == Vec3::ZERO {
            return;
        }
        if n.dot(corners.iter().map(|c| c.1).sum()) < 0.0 {
            corners.swap(1, 2);
        }
        let material = match material {
            COLLISION => material.to_owned(),
            _ => format!("{FOLDER}{material}"),
        };
        let vertex = |(p, n): (Vec3, Vec3)| Vertex { pos: p.into(), normal: pack_normal(n), uv: [0.0; 2] };
        self.mesh.triangles.entry((self.detail, material)).or_default().push(corners.map(vertex));
    }

    fn square(&mut self, material: &str, [a, b, c, d]: [(Vec3, Vec3); 4]) {
        self.triangle(material, [a, b, c]);
        self.triangle(material, [a, c, d]);
    }

    fn flat(&mut self, material: &str, area: &[Ring], normal: Vec3, at: impl Fn([f64; 2]) -> Vec3) {
        let points: Vec<[f64; 2]> = area.iter().flatten().copied().collect();
        let holes: Vec<usize> = area.iter().scan(0, |n, r| { *n += r.len(); Some(*n) }).take(area.len().saturating_sub(1)).collect();
        // It cannot fail on a list of pairs.
        let order = earcutr::earcut(points.as_flattened(), &holes, 2).unwrap_or_default();
        for t in order.as_chunks::<3>().0 {
            self.triangle(material, [t[0], t[1], t[2]].map(|i| (at(points[i]), normal)));
        }
    }

    fn post(&mut self, material: &str, x: f32, half: f32, top: f32, sides: usize) {
        let around = |i: usize| {
            // Flat sides to the front.
            let (s, c) = ((i as f32 + 0.5) / sides as f32 * TAU).sin_cos();
            Vec3::new(s, c, 0.0)
        };
        let middle = |z: f32| Vec3::new(x, 0.0, z);
        for i in 0..sides {
            let (a, b) = (around(i), around(i + 1));
            let at = |n: Vec3, z: f32| (middle(z) + n * half, n);
            self.square(material, [at(a, -IN_GROUND), at(b, -IN_GROUND), at(b, top), at(a, top)]);
            self.triangle(material, [middle(top), middle(top) + a * half, middle(top) + b * half].map(|p| (p, Vec3::Z)));
        }
    }

    fn block(&mut self, material: &str, low: Vec3, high: Vec3) {
        for axis in 0..3 {
            for (side, sign) in [(low, -1.0), (high, 1.0)] {
                let mut normal = Vec3::ZERO;
                normal[axis] = sign;
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let corner = |a: Vec3, b: Vec3| {
                    let mut p = side;
                    (p[u], p[v]) = (a[u], b[v]);
                    (p, normal)
                };
                self.square(material, [corner(low, low), corner(high, low), corner(high, high), corner(low, high)]);
            }
        }
    }
}

/// The highest point of the sheet over `x`, in millimetres.
fn top_at(sheet: &[[f64; 2]], x: f64) -> f64 {
    let sides = sheet.iter().zip(sheet.iter().cycle().skip(1));
    let over = sides.filter_map(|(a, b)| {
        let t = (x - a[0]) / (b[0] - a[0]);
        (0.0..=1.0).contains(&t).then(|| a[1] + (b[1] - a[1]) * t)
    });
    over.fold(f64::NEG_INFINITY, f64::max)
}

/// `height` is that of the lower edge of the sheet over the ground. With neither that nor posts the place of the sign is the middle of its back.
pub fn make(name: Arc<str>, design: &Design, values: &Values, posts: bool, height: Option<f64>) -> Shape {
    let drawn: Drawn = draw(design, values);
    let posts = design.posts.as_ref().filter(|_| posts);
    let [w, h] = drawn.size;
    let lower = height.map(|h| h as f32).or(posts.map(|p| metres(p.height)));
    let back = posts.map_or(0.0, |p| metres(p.width / 2.0));
    let places = Places { middle: lower.map_or(0.0, |l| l + metres(h / 2.0)), back, front: back + metres(design.depth) };
    // Where the posts stand, and how high.
    let standing: Vec<(f32, f32, f32)> = posts.map_or(vec![], |p| {
        let side = w / 2.0 - (w * 0.12).max(p.width);
        let xs = if p.count == 2 { vec![-side, side] } else { vec![0.0] };
        let one = |x: f64| {
            let top = [x - p.width / 2.0, x, x + p.width / 2.0].map(|x| top_at(&drawn.sheet, x));
            let top = top.into_iter().filter(|t| t.is_finite()).fold(h / 2.0, f64::min);
            (-metres(x), metres(p.width / 2.0), places.middle + metres(top - BELOW_EDGE))
        };
        xs.into_iter().map(one).collect()
    });
    let plain = Color(METAL.to_owned());
    let post = posts.map_or(&plain, |p| &p.color);

    let long = w.max(h);
    // Of the sheet with its posts: a level is chosen by the size of the whole.
    let low = if standing.is_empty() { places.middle - metres(h / 2.0) } else { -IN_GROUND };
    let tall = places.middle + metres(h / 2.0) - low;
    let part = Vec2::new(metres(w), tall).length() / 2.0 / metres(long);
    let mut maker = Maker { mesh: Mesh::default(), detail: SMALLEST };
    let mut above = SMALLEST;
    let edge = |maker: &mut Maker, off: f64| {
        let sheet = simpler(&drawn.sheet, off * long).unwrap_or_else(|| drawn.sheet.clone());
        for (a, b) in sheet.iter().zip(sheet.iter().cycle().skip(1)) {
            let out = Vec3::new(-(b[1] - a[1]) as f32, 0.0, -(b[0] - a[0]) as f32).normalize_or(Vec3::Z);
            let behind = |p: [f64; 2]| places.on_front(p).with_y(places.back);
            maker.square(METAL, [places.on_front(*a), behind(*a), behind(*b), places.on_front(*b)].map(|p| (p, out)));
        }
        sheet
    };

    let whole = [&drawn.front, &drawn.back].map(|side| together(&seen(side, 0.0, 0.0)));
    let sheet = edge(&mut maker, LAST.off);
    maker.flat(&whole[0].as_ref().unwrap_or(&design.color).0, std::slice::from_ref(&sheet), Vec3::Y, |p| places.on_front(p));
    maker.flat(&whole[1].as_ref().unwrap_or(&plain).0, &[sheet], -Vec3::Y, |p| places.on_front(p).with_y(places.back));
    standing.iter().for_each(|(x, half, top)| maker.post(&post.0, *x, *half, *top, LAST.sides));

    for level in LEVELS.iter().rev() {
        above = ((level.from * part).ceil() as i32).max(above + 1);
        maker.detail = above;
        let sheet = edge(&mut maker, level.off);
        for (color, areas) in seen(&drawn.front, level.off * long, level.smallest * long) {
            areas.iter().for_each(|a| maker.flat(&color.0, a, Vec3::Y, |p| places.on_front(p)));
        }
        match drawn.back.is_empty() {
            true => maker.flat(METAL, &[sheet], -Vec3::Y, |p| places.on_front(p).with_y(places.back)),
            false => {
                for (color, areas) in seen(&drawn.back, level.off * long, level.smallest * long) {
                    areas.iter().for_each(|a| maker.flat(&color.0, a, -Vec3::Y, |p| places.on_back(p)));
                }
            }
        }
        standing.iter().for_each(|(x, half, top)| maker.post(&post.0, *x, *half, *top, level.sides));
    }

    maker.detail = COLLISION_DETAIL;
    let corner = Vec3::new(metres(w / 2.0), 0.0, metres(h / 2.0));
    let middle = Vec3::Z * places.middle;
    maker.block(COLLISION, (middle - corner).with_y(places.back), (middle + corner).with_y(places.front));
    for (x, half, top) in &standing {
        maker.block(COLLISION, Vec3::new(x - half, -half, -IN_GROUND), Vec3::new(x + half, *half, *top));
    }
    maker.mesh.into_shape(name, None)
}

/// The material of this name, when it is one of those above. They are not in the list of the map.
pub fn material(name: &str) -> Option<Material> {
    let color = name.strip_prefix(FOLDER)?;
    let fields = match Color(color.to_owned()).rgb() {
        Some(rgb) => {
            let [r, g, b] = rgb.map(linear);
            json!({"color": [r, g, b, 1], "roughness": 0.5})
        }
        None if color == METAL => json!({"color": [0.42, 0.43, 0.45, 1], "roughness": 0.45, "metallic": 0.4}),
        None => return None,
    };
    Material::parse(name, &fields).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signs::tests::state;
    use serde_json::json;

    fn design(change: impl FnOnce(&mut serde_json::Value)) -> Design {
        let mut json = state("a", 1, "#1a3c8c").design;
        change(&mut json);
        Design::read(&json).unwrap()
    }

    fn made(d: &Design, posts: bool, height: Option<f64>) -> Shape {
        make("a".into(), d, &Values::new(), posts, height)
    }

    /// Area and height range in y of what faces this way at one level, by material.
    fn facing(s: &Shape, detail: i32, way: Vec3) -> Vec<(String, f32, [f32; 2])> {
        let mut out = vec![];
        for p in s.parts.iter().filter(|p| p.detail == detail && p.material != COLLISION) {
            let (mut area, mut ys) = (0.0, [f32::MAX, f32::MIN]);
            for t in 0..p.index_count / 3 {
                let [a, b, c] = s.triangle(p, t);
                let n = (b - a).cross(c - a);
                if n.normalize().dot(way) > 0.999 {
                    area += n.length() / 2.0;
                    for v in [a, b, c] {
                        ys = [ys[0].min(v.y), ys[1].max(v.y)];
                    }
                }
            }
            if area > 0.0 {
                out.push((p.material.trim_start_matches(FOLDER).to_owned(), area, ys));
            }
        }
        out
    }

    #[test]
    fn colours_lie_beside_each_other_in_one_plane() {
        let d = design(|d| d["sheet"]["radius"] = 0.into());
        let s = made(&d, false, None);
        let front = facing(&s, s.finest(), Vec3::Y);
        assert_eq!(front.len(), 2, "the sheet and its text");
        assert!(front.iter().all(|f| f.2 == [0.003, 0.003]), "{front:?}");
        let all: f32 = front.iter().map(|f| f.1).sum();
        assert!((all - 0.6 * 0.15).abs() < 1e-4, "nothing lies over another: {all}");
        assert_eq!(facing(&s, s.finest(), -Vec3::Y), [(METAL.into(), 0.09, [0.0, 0.0])]);
        assert!((s.center().z.abs() < 1e-4) && (s.max.z - 0.075).abs() < 1e-4, "its place is the middle of its back");
    }

    #[test]
    fn it_reads_from_left_to_right_and_points_to_the_right_of_the_reader() {
        let d = design(|d| {
            d["sheet"] = json!({"shape": "pointer", "tip": 100});
            d["layers"] = json!([{"area": [0, 0, 100, 100], "color": "#ffffff", "draw": {"kind": "shape", "shape": {"shape": "rect"}}}]);
        });
        let s = made(&d, false, None);
        let corner = |p: &crate::model::Part| (0..p.index_count / 3).flat_map(|t| s.triangle(p, t)).fold(Vec3::ZERO, |a, b| if b.length() > a.length() { b } else { a });
        let white = s.finest_parts().find(|p| p.material.ends_with("#ffffff")).unwrap();
        let at = corner(white);
        // Who reads it stands at y and looks back, with x to the left.
        assert!(at.x > 0.29 && at.z > 0.07, "the first corner of the sheet is at the left and above: {at}");
        assert!(s.min.x < -0.299 && s.finest_parts().flat_map(|p| (0..p.index_count / 3).flat_map(|t| s.triangle(p, t))).filter(|v| v.x < -0.29).all(|v| v.z.abs() < 0.02));
    }

    #[test]
    fn posts_stand_on_the_ground_and_height_lifts_the_sheet() {
        let d = design(|_| {});
        let sheet = |s: &Shape| facing(s, s.finest(), Vec3::Y).len();
        let low = |s: &Shape| (s.min.z * 100.0).round() / 100.0;
        let high = |s: &Shape| (s.max.z * 100.0).round() / 100.0;
        let with = made(&d, true, None);
        assert!((low(&with), high(&with)) == (-0.25, 2.35) && sheet(&with) >= 2);
        assert_eq!(high(&made(&d, true, Some(3.0))), 3.15);
        let hangs = made(&d, false, Some(3.0));
        assert_eq!((low(&hangs), high(&hangs)), (3.0, 3.15));
        // A design without posts hangs, whatever the sign says.
        let none = design(|d| drop(d.as_object_mut().unwrap().remove("posts")));
        assert_eq!(high(&made(&none, true, None)), 0.08);
        let post = with.parts.iter().filter(|p| p.material.ends_with("#8c9096") && p.detail == with.finest());
        let top = post.flat_map(|p| (0..p.index_count / 3).flat_map(|t| with.triangle(p, t))).fold(0.0, |z: f32, v| z.max(v.z));
        assert!(top < 2.35, "no post shows above the sheet");
    }

    #[test]
    fn from_afar_it_is_simpler() {
        for posts in [false, true] {
            let s = made(&design(|_| {}), posts, None);
            let mut details: Vec<i32> = s.parts.iter().map(|p| p.detail).collect();
            details.dedup();
            assert!(details.len() == 5 && details.is_sorted_by(|a, b| a > b), "{details:?}");
            assert_eq!(details[3..], [SMALLEST, COLLISION_DETAIL]);
            let count = |d: i32| s.parts.iter().filter(|p| p.detail == d).map(|p| p.index_count / 3).sum::<u32>();
            let counts: Vec<u32> = details[..4].iter().map(|d| count(*d)).collect();
            assert!(counts.is_sorted_by(|a, b| a > b) && counts[3] < 60, "{counts:?}");
        }
    }

    #[test]
    fn only_materials_of_signs_are_given() {
        assert_eq!(material(&format!("{FOLDER}#ffffff")).unwrap().color, [1.0; 4]);
        assert!(material(&format!("{FOLDER}metal")).is_some());
        assert!(material(&format!("{FOLDER}x")).is_none() && material("#ffffff").is_none());
        let s = made(&design(|d| d["back"] = "same".into()), true, None);
        assert!(s.materials().iter().all(|m| *m == COLLISION || material(m).is_some()));
    }
}
