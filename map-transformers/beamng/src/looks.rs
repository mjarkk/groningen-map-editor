//! What a material looks like at one point, for the pictures that stand in for it far away.

use std::sync::OnceLock;

use glam::{Vec2, Vec3};
use serde_json::Value;

use crate::pixels::{self, Picture};
use crate::store::{LEVEL, Map, stem};

/// Pixels across of the largest version that is kept: far away nothing finer is seen, unless one picture covers a whole
/// neighbourhood, as an aerial photo does.
const MOST: usize = 512;
const LARGE: usize = 4096;
/// Light of the brightest thing in a far picture, in nits.
pub const NITS: f32 = 1500.0;

pub fn linear(c: u8) -> f32 {
    (f32::from(c) / 255.0).powf(2.2)
}

pub fn stored(v: f32) -> u8 {
    (v.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8
}

#[derive(Default)]
pub struct Look {
    colour: Vec<Picture>,
    /// Slow changes of colour on top of that, with how often they repeat and their strength.
    detail: Vec<Picture>,
    detail_scale: Vec2,
    detail_strength: f32,
    opacity: Vec<Picture>,
    glow: Vec<Picture>,
    factor: Vec3,
    /// Light that it gives when the object says so, of [`NITS`].
    pub shine: f32,
    rough: f32,
    /// Holes where the opacity is lower than this.
    pub cut: Option<u8>,
    /// Glass and wires: from far away not there.
    pub clear: bool,
    pub both_sides: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Point {
    pub colour: Vec3,
    pub rough: f32,
    pub glow: Vec3,
}

/// The pixel at a place of a picture that repeats, in the version where a pixel is about `size` of the whole.
fn pixel(mips: &[Picture], uv: Vec2, size: f32) -> [u8; 4] {
    let wide = mips[0].wide.max(mips[0].high) as f32;
    let level = (size * wide).max(1.0).log2().round() as usize;
    let p = &mips[level.min(mips.len() - 1)];
    let x = (uv.x.rem_euclid(1.0) * p.wide as f32) as usize;
    let y = ((1.0 - uv.y).rem_euclid(1.0) * p.high as f32) as usize;
    p.pixels[y.min(p.high - 1) * p.wide + x.min(p.wide - 1)]
}

fn picture(map: &Map, path: &str, most: usize) -> Option<Vec<Picture>> {
    let own = path.strip_prefix(LEVEL).map(stem)?;
    let endings = ["dds", "png", "jpg", "jpeg"].map(|e| format!("{own}.{e}"));
    let file = endings.iter().find(|p| map.files.contains_key(*p))?;
    pixels::read(&map.file(file).ok()?, most).ok()
}

/// `picture` gives the picture that a material asks for.
pub fn look(json: &serde_json::Map<String, Value>, picture: &dyn Fn(&str) -> Option<Vec<Picture>>) -> Look {
    let empty = serde_json::Map::new();
    let stage = json.get("Stages").and_then(|s| s.get(0)).and_then(Value::as_object).unwrap_or(&empty);
    let number = |k: &str, or: f32| stage.get(k).and_then(Value::as_f64).map_or(or, |v| v as f32);
    let load = |k: &str| stage.get(k).and_then(Value::as_str).and_then(picture).unwrap_or_default();
    let on = |v: Option<&Value>| v.is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("1"));
    let list = |k: &str| stage.get(k).and_then(Value::as_array);
    let factor = list("baseColorFactor").map_or(Vec3::ONE, |c| {
        Vec3::from([0, 1, 2].map(|i| c.get(i).and_then(Value::as_f64).unwrap_or(1.0) as f32))
    });
    let rough = load("roughnessMap");
    let rough = rough.last().map_or(1.0, |p| f32::from(p.pixels[0][0]) / 255.0) * number("roughnessFactor", 1.0);
    let scale = list("detailScale").map_or(Vec2::ONE, |c| {
        Vec2::from([0, 1].map(|i| c.get(i).and_then(Value::as_f64).unwrap_or(1.0) as f32))
    });
    let glows = on(stage.get("emissive")) && on(stage.get("instanceEmissive"));
    Look {
        colour: load("baseColorMap"),
        detail: load("detailMap"),
        detail_scale: scale,
        detail_strength: number("detailBaseColorMapStrength", 1.0),
        opacity: load("opacityMap"),
        glow: if glows { load("emissiveMap") } else { vec![] },
        factor,
        shine: if glows { (number("emissiveIntensityNits", NITS) / NITS).min(1.0) } else { 0.0 },
        rough,
        cut: on(json.get("alphaTest"))
            .then(|| json.get("alphaRef").and_then(Value::as_f64).unwrap_or(127.0) as u8),
        clear: on(json.get("translucent")),
        both_sides: on(json.get("doubleSided")),
    }
}

/// Looks of the materials, read when they are first asked for.
pub struct Looks<'a> {
    map: &'a Map,
    all: Vec<[OnceLock<Look>; 2]>,
}

impl<'a> Looks<'a> {
    pub fn new(map: &'a Map) -> Self {
        Self { map, all: map.materials.iter().map(|_| Default::default()).collect() }
    }

    /// `metres` is what the picture is stretched over.
    pub fn get(&self, look: usize, metres: f32) -> &Look {
        let large = metres > 40.0;
        let most = if large { LARGE } else { MOST };
        self.all[look][usize::from(large)].get_or_init(|| {
            self::look(&self.map.materials[look].json, &|p| picture(self.map, p, most))
        })
    }
}

impl Look {
    pub fn is_solid(&self) -> bool {
        !self.clear && self.cut.is_none()
    }

    /// Whether there is anything at this place.
    pub fn is_there(&self, uv: Vec2) -> bool {
        let Some(cut) = self.cut else { return !self.clear };
        let mips = [&self.opacity, &self.colour].into_iter().enumerate().find(|(_, m)| !m.is_empty());
        mips.is_none_or(|(i, m)| {
            let p = pixel(m, uv, 0.0);
            (if i == 0 { p[0] } else { p[3] }) >= cut
        })
    }

    /// How much of it shows, from nothing to 1.
    pub fn density(&self, uv: Vec2, size: f32) -> f32 {
        let of = |m: &Vec<Picture>, i: usize| (!m.is_empty()).then(|| f32::from(pixel(m, uv, size)[i]) / 255.0);
        of(&self.opacity, 0).or(of(&self.colour, 3)).unwrap_or(1.0)
    }

    /// `size` is how much of the picture one pixel of the new one covers.
    pub fn at(&self, uv: Vec2, size: f32) -> Point {
        let read = |m: &[Picture]| {
            let p = if m.is_empty() { [255; 4] } else { pixel(m, uv, size) };
            Vec3::new(linear(p[0]), linear(p[1]), linear(p[2]))
        };
        let mut colour = read(&self.colour);
        if !self.detail.is_empty() {
            // The same mix as in the game's defaultMat.hlsl.
            let p = pixel(&self.detail, uv * self.detail_scale, size * self.detail_scale.max_element());
            let p = Vec3::new(p[0].into(), p[1].into(), p[2].into()) / 127.5 - 1.0;
            colour = (colour + p * self.detail_strength).clamp(Vec3::ZERO, Vec3::ONE);
        }
        Point {
            colour: colour * self.factor,
            rough: self.rough,
            glow: if self.shine > 0.0 { read(&self.glow) * self.shine } else { Vec3::ZERO },
        }
    }
}
