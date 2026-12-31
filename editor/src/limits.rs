//! How heavy the pictures of the map are, for those who download it and for the graphics card. These are warnings, not errors: the person
//! decides.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::model::{Material, World};

/// Longest side of a picture.
pub const LARGEST: u32 = 4096;
/// All pictures of the map together as the graphics card holds them. More than this is not on a common card at once, and is drawn less sharp.
const PICTURE_BYTES: u64 = 4 << 30;
/// How many examples of one kind of fault are named.
const NAMED: usize = 5;

#[derive(Clone, Copy)]
struct Texture {
    width: u32,
    height: u32,
    /// On the card, with its smaller versions.
    bytes: u64,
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
    KNOWN.lock().insert(path.to_owned(), (stamp.0, stamp.1, read));
    read
}

fn read_header(path: &Path) -> Option<Texture> {
    let mut head = Vec::with_capacity(148);
    File::open(path).ok()?.take(148).read_to_end(&mut head).ok()?;
    if !head.starts_with(b"DDS ") {
        let (width, height) = image::image_dimensions(path).ok()?;
        // Four bytes a texel, and a third more for the smaller versions.
        return Some(Texture { width, height, bytes: u64::from(width) * u64::from(height) * 4 * 4 / 3 });
    }
    let word = |at: usize| Some(u32::from_le_bytes(head.get(at..at + 4)?.try_into().ok()?));
    let (height, width, levels) = (word(12)?, word(16)?, word(28)?.max(1));
    // Bytes of a block of 4 x 4 texels, or none for what is not packed in blocks.
    let block = match head.get(84..88)? {
        b"DXT1" | b"ATI1" | b"BC4U" => Some(8),
        b"DX10" => match word(128)? {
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
    Some(Texture { width, height, bytes: bytes.sum() })
}

fn paths(m: &Material) -> impl Iterator<Item = &str> {
    [&m.base, &m.normal, &m.roughness_map, &m.opacity, &m.metallic_map, &m.coat_map]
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

/// What the pictures that are in use take, and where that is too much. Reads their headers, so hand it a `World::frozen()` and not the
/// locked world. `dir` is that of the project.
pub fn of(world: &World, dir: &Path) -> Vec<String> {
    let shapes: BTreeSet<&Arc<str>> = world.objects.values().filter_map(|o| o.shape.as_ref()).collect();
    let mut used: BTreeSet<&str> = shapes.iter().filter_map(|s| world.shapes.get(*s)).flat_map(|s| s.materials()).collect();
    for o in world.objects.values().filter(|o| o.extra.contains("\"material\":")) {
        let fields = o.fields();
        let named = fields.get("material").and_then(|m| m.as_str());
        used.extend(named.and_then(|n| Some(&**world.materials.get_key_value(n)?.0)));
    }
    let mut all: BTreeMap<&str, bool> = BTreeMap::new();
    for m in world.materials.values() {
        let in_use = used.contains(m.name.as_str());
        paths(m).for_each(|p| *all.entry(p).or_default() |= in_use);
    }
    let (mut bytes, mut huge) = (0, vec![]);
    for (path, in_use) in all {
        // Missing files are `check`'s business.
        let Some(t) = texture(&dir.join("level").join(path)) else { continue };
        if in_use {
            bytes += t.bytes;
        }
        if t.width.max(t.height) > LARGEST {
            huge.push(format!("{path} ({} x {})", t.width, t.height));
        }
    }
    let mut out = vec![format!("the pictures in use take {} MB of video memory when all are on the card", bytes >> 20)];
    if bytes > PICTURE_BYTES {
        out.push(format!("WARNING: that is more than the {} MB to stay below: use fewer or smaller ones", PICTURE_BYTES >> 20));
    }
    if !huge.is_empty() {
        out.push(format!("WARNING: {} pictures are larger than {LARGEST}: {}", huge.len(), some(&huge)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Draft, Object};
    use serde_json::json;

    #[test]
    fn only_pictures_that_are_in_use_count_and_too_large_ones_are_named() {
        let dir = std::env::temp_dir().join(format!("agentic-limits-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("level/art")).unwrap();
        for (name, w, h) in [("good", 1000, 750), ("spare", 64, 64), ("wide", 4100, 2)] {
            let picture = image::RgbImage::new(w, h);
            picture.save(dir.join(format!("level/art/{name}.png"))).unwrap();
        }
        let mut w = World::default();
        let materials = ["good", "spare", "wide"].map(|n| {
            let m = Material::parse(n, &json!({"color_map": format!("art/{n}.png")})).unwrap();
            (n.into(), Some(m))
        });
        let plane: Object = serde_json::from_value(json!({
            "id": 1, "kind": "plane", "group": "g", "name": "", "pos": [0, 0, 0], "rot": null, "scale": null,
            "shape": null, "nodes": [], "extra": "{\"material\":\"good\"}", "rev": 0, "by": "a", "why": "", "at": 0
        }))
        .unwrap();
        w.commit("a", "try", Draft { materials: materials.into(), objects: vec![(1, Some(plane))], ..Default::default() });
        let found = of(&w, &dir);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains(" 3 MB"), "{found:?}");
        assert!(found[1].contains("wide.png (4100 x 2)"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
