//! A square of the map as the driver sees it: every triangle of the original, joined per material in a few files.

use std::collections::BTreeMap;

use crate::cdae::{Level, Model, Surface, Vertex};
use crate::mesh;
use crate::split::{Bounds, Soup, Split, loose_parts, tint, widths};
use crate::store::Map;

/// The game stands still while it loads a file, for about a millisecond per material and per few thousand triangles.
const MOST_TRIANGLES: usize = 40_000;
const MOST_MATERIALS: usize = 4;
/// Levels with fewer triangles: from how many metres they are good enough, how far they may be off, and how thin the
/// loose parts are that they leave out. All of it is less than a pixel there.
const LESS: [(f32, f32, f32); 2] = [(110.0, 0.05, 0.08), (250.0, 0.15, 0.2)];

pub struct Piece {
    pub model: Model,
    /// Fields that its object gets, as JSON: how it lights up at night.
    pub tint: String,
    pub bounds: Bounds,
}

/// Whether a material shows what the object gives it.
pub fn is_tinted(map: &Map, look: usize) -> bool {
    let stages = map.materials[look].json.get("Stages").and_then(|s| s.as_array());
    let asks = ["instanceDiffuse", "instanceEmissive", "instanceOpacity", "colorPaletteMap"];
    stages.into_iter().flatten().any(|s| asks.iter().any(|k| s.get(k).is_some_and(|v| v != false)))
}

fn cut(mut list: Vec<u32>, soup: &Soup, out: &mut Vec<Vec<u32>>) {
    if list.len() <= MOST_TRIANGLES {
        return out.push(list);
    }
    let mut b = Bounds::NONE;
    let middle = |i: u32| soup.corners[3 * i as usize].pos;
    list.iter().for_each(|i| b.add(middle(*i)));
    let axis = usize::from(b.max.y - b.min.y > b.max.x - b.min.x);
    let half = list.len() / 2;
    list.select_nth_unstable_by(half, |a, b| middle(*a)[axis].total_cmp(&middle(*b)[axis]));
    let rest = list.split_off(half);
    cut(list, soup, out);
    cut(rest, soup, out);
}

fn piece(map: &Map, tint: String, group: Vec<(usize, Vec<u32>)>, soup: &Soup, width: &[f32]) -> Piece {
    let materials = group.iter().map(|(look, _)| map.materials[*look].shown.clone()).collect();
    let corners = |list: &[u32]| -> Vec<Vertex> {
        list.iter().flat_map(|i| soup.triangle(*i as usize)).collect()
    };
    let mut bounds = Bounds::NONE;
    let mut all: [Vec<Surface>; 1 + LESS.len()] = Default::default();
    for (n, (look, list)) in group.iter().enumerate() {
        let full = mesh::index(n, corners(list).into_iter());
        full.vertices.iter().for_each(|v| bounds.add(v.pos));
        for (i, (_, error, thin)) in LESS.iter().enumerate() {
            let thick: Vec<u32> = list.iter().copied().filter(|i| width[*i as usize] >= *thin).collect();
            let mut less = match thick.len() == list.len() {
                true => full.clone(),
                false => mesh::index(n, corners(&thick).into_iter()),
            };
            // Leaves that change shape change size too.
            if !map.materials[*look].json.contains_key("alphaTest") {
                less = mesh::simplify(&less, *error);
            }
            all[i + 1].push(mesh::tidy(&less));
        }
        all[0].push(mesh::tidy(&full));
    }
    let count = |l: &[Surface]| l.iter().map(|s| s.indices.len()).sum::<usize>();
    let radius = (bounds.max - bounds.min).length() / 2.0;
    let mut levels: Vec<Level> = vec![];
    for (i, surfaces) in all.into_iter().enumerate() {
        if let Some(last) = levels.last_mut() {
            // Not worth its memory.
            if count(&surfaces) * 10 >= count(&last.surfaces) * 7 {
                continue;
            }
            last.size = mesh::detail_beyond(radius, LESS[i - 1].0);
        }
        levels.push(Level { size: 2, surfaces });
    }
    Piece { model: Model { materials, levels }, tint, bounds }
}

/// The files of a square. `soup` is what is drawn in it.
pub fn pieces(map: &Map, split: &Split, soup: &Soup) -> Vec<Piece> {
    let width = widths(soup, &loose_parts(soup));
    let mut tints: BTreeMap<u32, String> = BTreeMap::new();
    let mut groups: BTreeMap<(String, usize), Vec<u32>> = BTreeMap::new();
    let mut tinted: BTreeMap<usize, bool> = BTreeMap::new();
    for i in 0..soup.len() {
        let look = map.materials[soup.materials[i] as usize].look;
        let own = match *tinted.entry(look).or_insert_with(|| is_tinted(map, look)) {
            true => {
                let o = soup.owner[i];
                tints.entry(o).or_insert_with(|| tint(split.once[o as usize].object)).clone()
            }
            false => String::new(),
        };
        groups.entry((own, look)).or_default().push(i as u32);
    }
    let mut out = vec![];
    let mut files: Vec<(String, Vec<(usize, Vec<u32>)>, usize)> = vec![];
    for ((tint, look), list) in groups {
        let mut parts = vec![];
        cut(list, soup, &mut parts);
        for list in parts {
            let n = list.len();
            let room = files.iter_mut().rev().take(12).find(|f| {
                f.0 == tint
                    && f.2 + n <= MOST_TRIANGLES
                    && f.1.len() < MOST_MATERIALS
                    && f.1.iter().all(|(l, _)| *l != look)
            });
            match room {
                Some(f) => {
                    f.1.push((look, list));
                    f.2 += n;
                }
                None => files.push((tint.clone(), vec![(look, list)], n)),
            }
        }
    }
    for (tint, group, _) in files {
        out.push(piece(map, tint, group, soup, &width));
    }
    out
}
