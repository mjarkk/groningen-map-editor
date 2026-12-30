//! What BeamNG can take, and where the map goes over it. These are warnings, not errors: the person decides.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::labels;
use crate::model::{Material, World};

/// The game has 8192 material slots; cars and all else it loads need the rest.
pub const SLOTS: usize = 6300;
/// The game indexes the vertices of one node of a model with 16 bits.
const NODE_VERTICES: u32 = 65_535;
/// Sides of a texture. BeamNG's texture cooker refuses smaller ones; larger ones it recommends to avoid.
const SMALLEST: u32 = 16;
const LARGEST: u32 = 4096;
/// All textures of the map together as the video card holds them. The game streams them and has no fixed limit: this is what
/// a common card has left beside the game and the cars.
pub const TEXTURE_BYTES: u64 = 4 << 30;
/// How many examples of one kind of fault are named.
const NAMED: usize = 5;

#[derive(Debug, Default)]
pub struct Limits {
    pub slots: usize,
    /// Of the textures that placed models and roads use, with their smaller versions.
    pub texture_bytes: u64,
    pub warnings: Vec<String>,
}

impl Limits {
    /// The map may grow beyond what BeamNG can load at once: this only says how heavy it is.
    pub fn describe(&self) -> String {
        format!("textures {} MB, {} material slots", self.texture_bytes >> 20, self.slots)
    }
}

#[derive(Clone, Copy)]
struct Texture {
    width: u32,
    height: u32,
    bytes: u64,
    /// A PNG with 16 bits per colour or a palette, which the texture cooker does not convert.
    odd_png: bool,
}

type Known = HashMap<PathBuf, (u64, SystemTime, Option<Texture>)>;

/// Headers that were read: a map has thousands of textures, and most calls ask again.
static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);

fn texture(path: &Path) -> Option<Texture> {
    let meta = std::fs::metadata(path).ok()?;
    let stamp = (meta.len(), meta.modified().ok()?);
    if let Some((len, at, known)) = KNOWN.lock().get(path)
        && (*len, *at) == stamp
    {
        return *known;
    }
    let read = read_header(path);
    KNOWN
        .lock()
        .insert(path.to_owned(), (stamp.0, stamp.1, read));
    read
}

fn read_header(path: &Path) -> Option<Texture> {
    let mut head = Vec::with_capacity(148);
    File::open(path)
        .ok()?
        .take(148)
        .read_to_end(&mut head)
        .ok()?;
    let little = |at: usize| Some(u32::from_le_bytes(head.get(at..at + 4)?.try_into().ok()?));
    let big = |at: usize| Some(u32::from_be_bytes(head.get(at..at + 4)?.try_into().ok()?));
    if head.starts_with(b"DDS ") {
        let (height, width, levels) = (little(12)?, little(16)?, little(28)?.max(1));
        // Bytes of a block of 4 x 4 texels, or none for what is not packed in blocks.
        let block = match head.get(84..88)? {
            b"DXT1" | b"ATI1" | b"BC4U" => Some(8),
            b"DX10" => match little(128)? {
                70..=72 | 79..=81 => Some(8),
                73..=78 | 82..=84 | 94..=99 => Some(16),
                _ => None,
            },
            b"DXT3" | b"DXT5" | b"ATI2" | b"BC5U" => Some(16),
            _ => None,
        };
        let bytes = (0..levels.min(16)).map(|i| {
            let side = |s: u32| u64::from((s >> i).max(1));
            match block {
                Some(b) => side(width).div_ceil(4) * side(height).div_ceil(4) * b,
                None => side(width) * side(height) * 4,
            }
        });
        return Some(Texture {
            width,
            height,
            bytes: bytes.sum(),
            odd_png: false,
        });
    }
    let (width, height, odd_png, halves) = if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (depth, kind) = (*head.get(24)?, *head.get(25)?);
        let name = path.file_name()?.to_str()?;
        // What the cooker makes of it, in halves of a byte per texel: the name says which kind of packing.
        let grey = kind == 0 && name.ends_with(".data.png");
        let halves = match () {
            _ if grey || name.ends_with(".dataR.png") => 1,
            _ if [".color.png", ".data.png", ".normal.png"]
                .iter()
                .any(|e| name.ends_with(e)) =>
            {
                2
            }
            // Not converted.
            _ => 8,
        };
        (big(16)?, big(20)?, depth > 8 || kind == 3, halves)
    } else {
        let (width, height) = image::image_dimensions(path).ok()?;
        (width, height, false, 8)
    };
    let texels = u64::from(width) * u64::from(height);
    Some(Texture {
        width,
        height,
        // A third more for the smaller versions.
        bytes: texels * halves / 2 * 4 / 3,
        odd_png,
    })
}

fn paths(m: &Material) -> impl Iterator<Item = &str> {
    [
        &m.base,
        &m.normal,
        &m.roughness_map,
        &m.opacity,
        &m.metallic_map,
        &m.coat_map,
    ]
    .into_iter()
    .chain(&m.details)
    .filter_map(|p| p.as_deref())
}

/// `a, b, c and 4 more`
fn some(all: &[String]) -> String {
    let mut list = all[..all.len().min(NAMED)].join(", ");
    if all.len() > NAMED {
        list += &format!(" and {} more", all.len() - NAMED);
    }
    list
}

/// A level with a script of its own cannot be loaded by distance: all of it is loaded at once. `dir` is that of the project.
pub fn at_once(dir: &Path) -> bool {
    let script = std::fs::read(dir.join("level").join(labels::SCRIPT_FILE));
    script.is_ok_and(|s| !s.starts_with(labels::SCRIPT_MARK.as_bytes()))
}

/// Reads the headers of the textures, so hand it a `World::frozen()` and not the locked world.
pub fn of(world: &World, dir: &Path) -> Limits {
    let mut out = Limits {
        slots: world.slots(),
        ..Default::default()
    };
    let at_once = at_once(dir);
    if at_once && out.slots > SLOTS {
        out.warnings.push(format!(
            "the map takes {} material slots, the maximum is {SLOTS}: use fewer materials per model, or share them",
            out.slots
        ));
    } else if at_once && out.slots * 10 > SLOTS * 9 {
        out.warnings.push(format!(
            "the map takes {} of at most {SLOTS} material slots",
            out.slots
        ));
    }

    let shapes: BTreeSet<&Arc<str>> = world
        .objects
        .values()
        .filter_map(|o| o.shape.as_ref())
        .collect();
    let shapes: Vec<_> = shapes
        .into_iter()
        .filter_map(|s| world.shapes.get(s))
        .collect();
    let large: Vec<String> = shapes
        .iter()
        .filter(|s| s.parts.iter().any(|p| p.vertex_count > NODE_VERTICES))
        .map(|s| s.name.to_string())
        .collect();
    if !large.is_empty() {
        out.warnings.push(format!(
            "{} models have a node of more than {NODE_VERTICES} vertices, which the game cannot draw: {}",
            large.len(),
            some(&large)
        ));
    }

    let mut used: BTreeSet<&str> = shapes.iter().flat_map(|s| s.materials()).collect();
    // Roads, water and the like name their materials in their fields.
    for o in world.objects.values() {
        if o.extra.contains("aterial\":") {
            let fields = o.fields();
            let named = ["material", "Material"].map(|k| fields.get(k)?.as_str());
            used.extend(
                named
                    .into_iter()
                    .flatten()
                    .filter_map(|n| Some(world.materials.get_key_value(n)?.0.as_ref())),
            );
        }
    }

    let raw = dir.join("level");
    let mut all: HashMap<&str, bool> = HashMap::new();
    for m in world.materials.values() {
        let in_use = used.contains(m.name.as_str());
        for local in paths(m).filter_map(|p| world.local_path(p)) {
            *all.entry(local).or_default() |= in_use;
        }
    }
    let (mut uneven, mut small, mut huge, mut odd) = (vec![], vec![], vec![], vec![]);
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_unstable();
    for (local, in_use) in all {
        // Missing files are `check`'s business. The game takes a .dds also where a material names the .png.
        let file = raw.join(local);
        let Some(t) = texture(&file).or_else(|| texture(&file.with_extension("dds"))) else {
            continue;
        };
        if in_use {
            out.texture_bytes += t.bytes;
        }
        let (w, h) = (t.width, t.height);
        let said = || format!("{local} ({w} x {h})");
        if !w.is_power_of_two() || !h.is_power_of_two() {
            uneven.push(said());
        } else if w.min(h) < SMALLEST {
            small.push(said());
        }
        if w.max(h) > LARGEST {
            huge.push(said());
        }
        if t.odd_png {
            odd.push(local.to_owned());
        }
    }
    for (list, fault) in [
        (
            uneven,
            "have sides that are not powers of two, which the game needs",
        ),
        (
            small,
            "are smaller than 16 x 16, which the game's texture cooker refuses",
        ),
        (
            huge,
            "are larger than 4096, which costs much video memory in the game",
        ),
        (
            odd,
            "are 16 bit or palette PNGs, which the game's texture cooker does not convert",
        ),
    ] {
        if !list.is_empty() {
            out.warnings
                .push(format!("{} textures {fault}: {}", list.len(), some(&list)));
        }
    }
    if out.texture_bytes > TEXTURE_BYTES {
        let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
        out.warnings.push(format!(
            "the textures in use take {:.1} GB of video memory in the game, more than the {:.0} GB to stay below: \
             use fewer or smaller ones",
            gb(out.texture_bytes),
            gb(TEXTURE_BYTES)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Draft, Object};
    use serde_json::json;

    #[test]
    fn textures_the_game_cannot_take_are_named() {
        let dir = std::env::temp_dir().join(format!("agentic-limits-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("level/art")).unwrap();
        for (name, w, h) in [("good", 64, 32), ("odd", 100, 64), ("tiny", 8, 8)] {
            let picture = image::RgbImage::new(w, h);
            picture
                .save(dir.join(format!("level/art/{name}.color.png")))
                .unwrap();
        }
        let mut w = World {
            level: "l".into(),
            ..Default::default()
        };
        let materials = ["good", "odd", "tiny"].map(|n| {
            let map = format!("/levels/l/art/{n}.color.png");
            let m = Material::parse(n, &json!({"Stages": [{"baseColorMap": map}]})).unwrap();
            (n.into(), Some(m))
        });
        let road: Object = serde_json::from_value(json!({
            "id": 1, "class": "DecalRoad", "group": "g", "name": "", "pos": [0, 0, 0], "rot": null, "scale": null,
            "shape": null, "nodes": [], "extra": "{\"material\":\"good\"}", "rev": 0, "by": "a", "why": "", "at": 0
        }))
        .unwrap();
        w.commit(
            "a",
            "try",
            Draft {
                materials: materials.into(),
                objects: vec![(1, Some(road))],
                ..Default::default()
            },
        );
        let found = of(&w, &dir);
        assert_eq!(found.slots, 0);
        // Only the road's material is in use: 64 x 32 packed to a byte per texel, and a third for the smaller ones.
        assert_eq!(found.texture_bytes, 64 * 32 * 4 / 3);
        assert_eq!(found.warnings.len(), 2, "{:?}", found.warnings);
        assert!(found.warnings[0].contains("odd.color.png (100 x 64)"));
        assert!(found.warnings[1].contains("tiny.color.png (8 x 8)"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
