//! What far views are made from: the original for the nearer ones, and those for the ones from further away.

use std::collections::{BTreeMap, HashMap};

use glam::{Vec2, Vec3};

use crate::far::Source;
use crate::looks::{Look, Looks, Point, linear};
use crate::pixels::Picture;
use crate::split::{Soup, Split};
use crate::store::Map;

/// The original in a square, as what its far view is made from.
pub struct Original<'a> {
    split: &'a Split<'a>,
    soup: Soup,
    looks: HashMap<u32, &'a Look>,
}

impl<'a> Original<'a> {
    pub fn new(map: &'a Map, split: &'a Split<'a>, looks: &'a Looks<'a>, soup: Soup) -> Self {
        // Per material the surface in the world and in the picture.
        let mut sizes: BTreeMap<u32, (f32, f32)> = BTreeMap::new();
        for i in 0..soup.len() {
            let t = soup.triangle(i);
            let s = sizes.entry(soup.materials[i]).or_default();
            s.0 += (t[1].pos - t[0].pos).cross(t[2].pos - t[0].pos).length();
            s.1 += (t[1].uv - t[0].uv).perp_dot(t[2].uv - t[0].uv).abs();
        }
        let looks = sizes.into_iter().map(|(m, (world, picture))| {
            // A palette has all of a surface in one point, and needs no size.
            let metres = if picture > 1e-9 * world { (world / picture).sqrt() } else { 0.0 };
            (m, looks.get(map.materials[m as usize].look, metres))
        });
        Self { split, looks: looks.collect(), soup }
    }
    fn look(&self, i: usize) -> &Look {
        self.looks[&self.soup.materials[i]]
    }
}

impl Source for Original<'_> {
    fn soup(&self) -> &Soup {
        &self.soup
    }
    fn is_solid(&self, i: usize) -> bool {
        self.look(i).is_solid()
    }
    fn both_sides(&self, i: usize) -> bool {
        self.look(i).both_sides
    }
    fn is_there(&self, i: usize, uv: Vec2) -> bool {
        self.look(i).is_there(uv)
    }
    fn at(&self, i: usize, uv: Vec2, size: f32) -> Point {
        let mut p = self.look(i).at(uv, size);
        let object = self.split.once[self.soup.owner[i] as usize].object;
        if p.glow != Vec3::ZERO && object.text("nightEmissive") != Some("1") {
            p.glow = Vec3::ZERO;
        } else if p.glow != Vec3::ZERO {
            let own = object.text("nightEmissiveColor").unwrap_or("255 255 255");
            let own: Vec<f32> = own.split(' ').filter_map(|v| v.parse::<f32>().ok()).collect();
            if let [r, g, b, ..] = own[..] {
                p.glow *= Vec3::new(r, g, b) / 255.0;
            }
        }
        p
    }
}

/// Far views of the squares in a large one, as what the view from further away is made from.
#[derive(Default)]
pub struct Views {
    pub soup: Soup,
    /// Colour, roughness and light, each with the number of its largest sizes that are left out.
    pub pictures: Vec<[(Vec<Picture>, usize); 3]>,
}

impl Source for Views {
    fn soup(&self) -> &Soup {
        &self.soup
    }
    fn is_solid(&self, _: usize) -> bool {
        true
    }
    fn both_sides(&self, _: usize) -> bool {
        false
    }
    fn is_there(&self, _: usize, _: Vec2) -> bool {
        true
    }
    fn at(&self, i: usize, uv: Vec2, size: f32) -> Point {
        let read = |(mips, skipped): &(Vec<Picture>, usize)| {
            let level = (size * mips[0].wide as f32).max(1.0).log2().round() as usize;
            // Beyond this the pieces of the picture run together.
            let p = &mips[level.min(2usize.saturating_sub(*skipped)).min(mips.len() - 1)];
            let at = |v: f32, n: usize| ((v.clamp(0.0, 1.0) * n as f32) as usize).min(n - 1);
            p.pixels[at(1.0 - uv.y, p.high) * p.wide + at(uv.x, p.wide)]
        };
        let [colour, rough, glow] = &self.pictures[self.soup.materials[i] as usize];
        let light = |p: [u8; 4]| Vec3::new(linear(p[0]), linear(p[1]), linear(p[2]));
        Point {
            colour: light(read(colour)),
            rough: f32::from(read(rough)[0]) / 255.0,
            glow: if glow.0.is_empty() { Vec3::ZERO } else { light(read(glow)) },
        }
    }
}
