//! A design as a flat picture, without the map: what the person who makes it wants to see.

use shared::signs::draw::{Drawn, Paint};
use shared::signs::{Design, Values, draw};

use crate::render::Picture;

/// Behind and around the signs.
const AROUND: [u8; 3] = [0x3a, 0x40, 0x48];
/// Pixels between them and the edge.
const MARGIN: u32 = 12;
/// How often each pixel is looked at, in both directions.
const TIMES: u32 = 4;

/// Front, and beside it the back when that shows something. The picture is at most this wide and high.
pub fn picture(design: &Design, values: &Values, width: u32, height: u32) -> Picture {
    let Drawn { size: [w, h], front, back, .. } = draw::draw(design, values);
    let sides: Vec<Vec<Paint>> = [front, back].into_iter().filter(|s| !s.is_empty()).collect();
    let n = sides.len() as u32;
    let room = |all: u32, n: u32| f64::from(all.saturating_sub((n + 1) * MARGIN).max(1));
    let scale = (room(width, n) / w / f64::from(n)).min(room(height, 1) / h);
    let [across, down] = [w, h].map(|s| ((s * scale).ceil() as u32).max(1));
    let (width, height) = (across * n + MARGIN * (n + 1), down + MARGIN * 2);
    let [r, g, b] = AROUND;
    let mut pixels = [b, g, r, 255].repeat((width * height) as usize);
    for (i, side) in (0..).zip(&sides) {
        let left = MARGIN + i * (across + MARGIN);
        // Of the middle of the sheet.
        let at = [f64::from(left) + f64::from(across) / 2.0, f64::from(MARGIN) + f64::from(down) / 2.0];
        side.iter().for_each(|p| fill(&mut pixels, width, height, p, at, scale));
    }
    Picture { width, height, pixels, stats: Default::default(), rev: 0 }
}

fn fill(pixels: &mut [u8], width: u32, height: u32, paint: &Paint, at: [f64; 2], scale: f64) {
    let Some([r, g, b]) = paint.color.rgb() else { return };
    let times = f64::from(TIMES);
    let rings = paint.areas.iter().flat_map(|a| std::iter::once(&a.outer).chain(&a.holes));
    let sides: Vec<[[f64; 2]; 2]> = rings
        .flat_map(|r| r.iter().zip(r.iter().cycle().skip(1)))
        .map(|(a, b)| [a, b].map(|p| [(at[0] + p[0] * scale) * times, (at[1] - p[1] * scale) * times]))
        .collect();
    let mut cover = vec![0u32; width as usize];
    for y in 0..height {
        cover.fill(0);
        for line in 0..TIMES {
            let y = f64::from(y * TIMES + line) + 0.5;
            let crosses = sides.iter().filter(|[a, b]| (a[1] <= y) != (b[1] <= y));
            let mut xs: Vec<f64> = crosses.map(|[a, b]| a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1])).collect();
            xs.sort_by(f64::total_cmp);
            for pair in xs.as_chunks::<2>().0 {
                let [from, to] = [pair[0], pair[1]].map(|x| (x - 0.5).ceil().clamp(0.0, f64::from(width * TIMES)) as u32);
                (from..to).for_each(|x| cover[(x / TIMES) as usize] += 1);
            }
        }
        let row = (y * width * 4) as usize;
        for (pixel, n) in pixels[row..].as_chunks_mut::<4>().0.iter_mut().zip(&cover).filter(|(_, n)| **n > 0) {
            for (old, new) in pixel.iter_mut().zip([b, g, r]) {
                let all = TIMES * TIMES;
                *old = ((u32::from(*old) * (all - n) + u32::from(new) * n + all / 2) / all) as u8;
            }
        }
    }
}

