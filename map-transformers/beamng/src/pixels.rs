//! Pictures: reading those of the map, and writing new ones the way a graphics card reads them.

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

/// Red, green, blue and opacity, rows from the top.
#[derive(Clone, Default)]
pub struct Picture {
    pub wide: usize,
    pub high: usize,
    pub pixels: Vec<[u8; 4]>,
}

impl Picture {
    pub fn new(wide: usize, high: usize) -> Self {
        Self { wide, high, pixels: vec![[0; 4]; wide * high] }
    }

    /// Half as wide and high; opacity weighs, so that what is not there gives no colour.
    fn half(&self) -> Self {
        let (wide, high) = ((self.wide / 2).max(1), (self.high / 2).max(1));
        let mut pixels = Vec::with_capacity(wide * high);
        for y in 0..high {
            for x in 0..wide {
                let mut sum = [0u32; 4];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let at = (2 * y + dy).min(self.high - 1) * self.wide + (2 * x + dx).min(self.wide - 1);
                    let p = self.pixels[at].map(u32::from);
                    (0..3).for_each(|i| sum[i] += p[i] * p[3]);
                    sum[3] += p[3];
                }
                let c = [0, 1, 2].map(|i| ((sum[i] + sum[3] / 2) / sum[3].max(1)) as u8);
                pixels.push([c[0], c[1], c[2], sum[3].div_ceil(4) as u8]);
            }
        }
        Self { wide, high, pixels }
    }

    pub fn mips(self) -> Vec<Self> {
        let mut all = vec![self];
        while let Some(last) = all.last().filter(|p| p.wide > 1 || p.high > 1) {
            all.push(last.half());
        }
        all
    }
}

/// Pixels along the shortest side.
const LEAST: usize = 16;

impl Picture {
    /// The game refuses every other size.
    pub fn fits(&self) -> bool {
        [self.wide, self.high].iter().all(|n| n.is_power_of_two() && *n >= LEAST)
    }

    /// Stretched to the next sizes that fit.
    pub fn even(self) -> Self {
        let (wide, high) = (self.wide.next_power_of_two().max(LEAST), self.high.next_power_of_two().max(LEAST));
        let own = self.pixels.concat();
        let own = image::RgbaImage::from_raw(self.wide as u32, self.high as u32, own).expect("four bytes for each pixel");
        let new = image::imageops::resize(&own, wide as u32, high as u32, image::imageops::FilterType::CatmullRom);
        Self { wide, high, pixels: new.pixels().map(|p| p.0).collect() }
    }
}

fn number(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Of a DDS file, in pixels.
pub fn width(dds: &[u8]) -> usize {
    number(dds, 16) as usize
}

/// A picture and its smaller versions, from the first that is no larger than `most`.
pub fn read(bytes: &[u8], most: usize) -> Result<Vec<Picture>> {
    if !bytes.starts_with(b"DDS ") {
        let p = image::load_from_memory(bytes)?.to_rgba8();
        let own = Picture {
            wide: p.width() as usize,
            high: p.height() as usize,
            pixels: p.pixels().map(|p| p.0).collect(),
        };
        let mut all = own.mips();
        let skip = all.iter().take_while(|p| p.wide.max(p.high) > most).count();
        all.drain(..skip.min(all.len() - 1));
        return Ok(all);
    }
    let (high, wide) = (number(bytes, 12) as usize, number(bytes, 16) as usize);
    let count = number(bytes, 28).max(1) as usize;
    let kind = bytes.get(84..88).context("the picture ends too early")?;
    let (format, mut at) = match kind {
        b"DX10" => (number(bytes, 128), 148),
        b"DXT1" => (71, 128),
        b"DXT5" => (77, 128),
        b"ATI1" | b"BC4U" => (80, 128),
        b"ATI2" | b"BC5U" => (83, 128),
        _ => (0, 128),
    };
    let size = match format {
        70..=72 | 79..=81 => 8,
        76..=78 | 82..=84 | 97..=99 => 16,
        27..=29 | 87 | 90 | 91 => 4,
        0 if number(bytes, 88) == 32 => 4,
        f => bail!("pictures of kind {f} are not known"),
    };
    let mut out = vec![];
    for level in 0..count {
        let (w, h) = ((wide >> level).max(1), (high >> level).max(1));
        let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
        let length = if size == 4 { w * h * 4 } else { bw * bh * size };
        let Some(own) = bytes.get(at..at + length) else { break };
        at += length;
        if w.max(h) > most && level + 1 < count {
            continue;
        }
        let mut p = Picture::new(w, h);
        if size == 4 {
            let swapped = matches!(format, 0 | 87 | 90 | 91);
            for (to, from) in p.pixels.iter_mut().zip(own.chunks_exact(4)) {
                *to = if swapped { [from[2], from[1], from[0], from[3]] } else { [from[0], from[1], from[2], from[3]] };
            }
            out.push(p);
            continue;
        }
        for (i, block) in own.chunks_exact(size).enumerate() {
            let mut texels = [[0u8; 4]; 16];
            match format {
                70..=72 => bcdec_rs::bc1(block, bytemuck::cast_slice_mut(&mut texels), 16),
                76..=78 => bcdec_rs::bc3(block, bytemuck::cast_slice_mut(&mut texels), 16),
                97..=99 => bcdec_rs::bc7(block, bytemuck::cast_slice_mut(&mut texels), 16),
                79..=81 => {
                    let mut one = [0u8; 16];
                    bcdec_rs::bc4(block, &mut one, 4, false);
                    texels = one.map(|v| [v, v, v, 255]);
                }
                _ => {
                    let mut two = [[0u8; 2]; 16];
                    bcdec_rs::bc5(block, bytemuck::cast_slice_mut(&mut two), 8, false);
                    texels = two.map(|v| [v[0], v[1], 255, 255]);
                }
            }
            let (x, y) = (i % bw * 4, i / bw * 4);
            for dy in 0..4.min(h - y) {
                for dx in 0..4.min(w - x) {
                    p.pixels[(y + dy) * w + x + dx] = texels[dy * 4 + dx];
                }
            }
        }
        out.push(p);
    }
    if out.is_empty() {
        bail!("an empty picture");
    }
    Ok(out)
}

struct Bits(u128, u32);

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        self.0 |= u128::from(value) << self.1;
        self.1 += count;
    }
}

const WEIGHTS: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// Sixteen pixels as BC7, always in the mode with one line of sixteen steps through colour and opacity.
pub fn bc7(p: &[[u8; 4]; 16]) -> [u8; 16] {
    let own = p.map(|p| p.map(f32::from));
    let mut middle = [0f32; 4];
    own.iter().for_each(|p| (0..4).for_each(|i| middle[i] += p[i] / 16.0));
    // The direction in which the pixels differ most, by repeated multiplication.
    let mut along = [0.0f32; 4];
    for p in &own {
        let d: [f32; 4] = std::array::from_fn(|i| p[i] - middle[i]);
        let sign = if (0..4).map(|i| d[i] * along[i]).sum::<f32>() < 0.0 { -1.0 } else { 1.0 };
        (0..4).for_each(|i| along[i] += sign * d[i]);
    }
    for _ in 0..4 {
        let mut next = [0f32; 4];
        for p in &own {
            let t: f32 = (0..4).map(|i| (p[i] - middle[i]) * along[i]).sum();
            (0..4).for_each(|i| next[i] += t * (p[i] - middle[i]));
        }
        let long = next.iter().map(|v| v * v).sum::<f32>().sqrt();
        if long < 1e-6 {
            break;
        }
        along = next.map(|v| v / long);
    }
    let long = along.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
    along = along.map(|v| v / long);
    let place = |p: &[f32; 4]| (0..4).map(|i| (p[i] - middle[i]) * along[i]).sum::<f32>();
    let (low, high) = own.iter().map(place).fold((f32::MAX, f32::MIN), |a, t| (a.0.min(t), a.1.max(t)));
    let mut ends = [low, high].map(|t| -> [f32; 4] { std::array::from_fn(|i| middle[i] + along[i] * t) });

    // Seven bits of each colour and one that they share.
    let round = |end: &[f32; 4]| -> ([u32; 4], u32, [i32; 4]) {
        let tries = [0u32, 1].map(|bit| {
            let v = end.map(|v| ((v - bit as f32) / 2.0).round().clamp(0.0, 127.0) as u32);
            let back = v.map(|v| (v * 2 + bit) as i32);
            let off: f32 = (0..4).map(|i| (back[i] as f32 - end[i]).powi(2)).sum();
            (off, v, bit, back)
        });
        let best = if tries[0].0 <= tries[1].0 { tries[0] } else { tries[1] };
        (best.1, best.2, best.3)
    };
    let choose = |ends: &[[f32; 4]; 2]| {
        let (a, b) = (round(&ends[0]), round(&ends[1]));
        let steps = WEIGHTS.map(|w| -> [i32; 4] { std::array::from_fn(|i| ((64 - w) * a.2[i] + w * b.2[i] + 32) >> 6) });
        let mut off = 0;
        let list = p.map(|p| {
            let away = |s: &[i32; 4]| (0..4).map(|i| (s[i] - i32::from(p[i])).pow(2)).sum::<i32>();
            let best = (0..16).min_by_key(|k| away(&steps[*k])).unwrap_or(0);
            off += away(&steps[best]);
            best as u32
        });
        (off, a, b, list)
    };
    let mut best = choose(&ends);
    // The ends that fit these steps best.
    if best.0 > 0 {
        let (mut aa, mut ab, mut bb) = (0f32, 0f32, 0f32);
        let (mut ax, mut bx) = ([0f32; 4], [0f32; 4]);
        for (p, k) in own.iter().zip(best.3) {
            let b = WEIGHTS[k as usize] as f32 / 64.0;
            let a = 1.0 - b;
            (aa, ab, bb) = (aa + a * a, ab + a * b, bb + b * b);
            (0..4).for_each(|i| (ax[i], bx[i]) = (ax[i] + a * p[i], bx[i] + b * p[i]));
        }
        let det = aa * bb - ab * ab;
        if det.abs() > 1e-4 {
            ends = [
                std::array::from_fn(|i| ((ax[i] * bb - bx[i] * ab) / det).clamp(0.0, 255.0)),
                std::array::from_fn(|i| ((bx[i] * aa - ax[i] * ab) / det).clamp(0.0, 255.0)),
            ];
            let again = choose(&ends);
            if again.0 < best.0 {
                best = again;
            }
        }
    }
    let (_, mut a, mut b, mut list) = best;
    // The first step is written with three bits, so it has to be in the lower half.
    if list[0] > 7 {
        std::mem::swap(&mut a, &mut b);
        list = list.map(|k| 15 - k);
    }
    let mut out = Bits(0, 0);
    out.put(1 << 6, 7);
    for i in 0..4 {
        out.put(a.0[i], 7);
        out.put(b.0[i], 7);
    }
    out.put(a.1, 1);
    out.put(b.1, 1);
    list.iter().enumerate().for_each(|(i, k)| out.put(*k, if i == 0 { 3 } else { 4 }));
    out.0.to_le_bytes()
}

/// Sixteen values as BC4.
pub fn bc4(p: &[u8; 16]) -> [u8; 8] {
    let (low, high) = p.iter().fold((255u8, 0u8), |a, v| (a.0.min(*v), a.1.max(*v)));
    let mut out = Bits(0, 0);
    out.put(high.into(), 8);
    out.put(low.into(), 8);
    let wide = u32::from(high - low).max(1);
    for v in p {
        // Seven steps down from the highest; the lowest is number 1.
        let step = (u32::from(high - v) * 7 + wide / 2) / wide;
        out.put(if high == low { 0 } else { [0, 2, 3, 4, 5, 6, 7, 1][step as usize] }, 3);
    }
    out.0.to_le_bytes()[..8].try_into().expect("eight bytes")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Colour,
    /// One value, from the first of each pixel.
    Value,
    /// Which way the surface faces: the first two of each pixel, from which the card finds the third.
    Normal,
}

/// All sizes of a picture as a file for the game.
pub fn write(mips: &[Picture], kind: Kind) -> Vec<u8> {
    let first = &mips[0];
    let size: u32 = if kind == Kind::Value { 8 } else { 16 };
    let mut out = b"DDS ".to_vec();
    let blocks = (first.wide.div_ceil(4) * first.high.div_ceil(4)) as u32;
    let mut head = vec![124u32, 0xa1007, first.high as u32, first.wide as u32, blocks * size, 1, mips.len() as u32];
    head.extend([0; 11]);
    head.extend([32, 4, u32::from_le_bytes(*b"DX10"), 0, 0, 0, 0, 0]);
    head.extend([0x401008, 0, 0, 0, 0]);
    let format = match kind {
        Kind::Colour => 99,
        Kind::Value => 80,
        Kind::Normal => 83,
    };
    head.extend([format, 3, 0, 1, 0]);
    out.extend(head.iter().flat_map(|n| n.to_le_bytes()));
    for p in mips {
        let (bw, bh) = (p.wide.div_ceil(4), p.high.div_ceil(4));
        let rows: Vec<Vec<u8>> = (0..bh)
            .into_par_iter()
            .map(|by| {
                let mut row = Vec::with_capacity(bw * size as usize);
                for bx in 0..bw {
                    let own: [[u8; 4]; 16] = std::array::from_fn(|i| {
                        let (x, y) = ((bx * 4 + i % 4).min(p.wide - 1), (by * 4 + i / 4).min(p.high - 1));
                        p.pixels[y * p.wide + x]
                    });
                    match kind {
                        Kind::Colour => row.extend(bc7(&own)),
                        Kind::Value => row.extend(bc4(&own.map(|p| p[0]))),
                        Kind::Normal => (0..2).for_each(|i| row.extend(bc4(&own.map(|p| p[i])))),
                    }
                }
                row
            })
            .collect();
        rows.iter().for_each(|r| out.extend(r));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient() -> Picture {
        let mut p = Picture::new(64, 32);
        for (i, v) in p.pixels.iter_mut().enumerate() {
            let (x, y) = (i % 64, i / 64);
            *v = [(x * 4) as u8, (y * 8) as u8, 90, if x > 32 { 255 } else { 40 }];
        }
        p
    }

    #[test]
    fn colours_survive_the_card() {
        let back = read(&write(&gradient().mips(), Kind::Colour), 4096).unwrap();
        assert_eq!((back.len(), back[0].wide, back[0].high), (7, 64, 32));
        for (a, b) in gradient().pixels.iter().zip(&back[0].pixels) {
            assert!((0..4).all(|i| a[i].abs_diff(b[i]) <= 12), "{a:?} {b:?}");
        }
        let flat = [[13, 200, 77, 255]; 16];
        let mut texels = [[0u8; 4]; 16];
        bcdec_rs::bc7(&bc7(&flat), bytemuck::cast_slice_mut(&mut texels), 16);
        assert!(texels.iter().all(|t| (0..4).all(|i| t[i].abs_diff(flat[0][i]) <= 1)), "{:?}", texels[0]);
    }

    #[test]
    fn a_small_picture_is_made_to_fit() {
        let mut row = Picture::new(64, 4);
        for (i, v) in row.pixels.iter_mut().enumerate() {
            *v = [(i % 64 * 4) as u8, 90, 20, 255];
        }
        assert!(!row.fits() && gradient().fits());
        let big = row.clone().even();
        assert!(big.fits() && (big.wide, big.high) == (64, 16));
        assert!(big.pixels.chunks(64).all(|line| line == &row.pixels[..64]));
    }

    #[test]
    fn normals_survive_the_card() {
        let back = read(&write(&gradient().mips(), Kind::Normal), 4096).unwrap();
        assert_eq!((back.len(), back[0].wide, back[0].high), (7, 64, 32));
        for (a, b) in gradient().pixels.iter().zip(&back[0].pixels) {
            assert!((0..2).all(|i| a[i].abs_diff(b[i]) <= 1), "{a:?} {b:?}");
        }
    }

    #[test]
    fn single_values_survive_the_card() {
        let back = read(&write(&gradient().mips(), Kind::Value), 4096).unwrap();
        for (a, b) in gradient().pixels.iter().zip(&back[0].pixels) {
            assert!(a[0].abs_diff(b[0]) <= 1, "{a:?} {b:?}");
        }
    }
}
