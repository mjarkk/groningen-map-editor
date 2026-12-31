//! Who has a tile claimed may take its ground out of `base`, which else only admins change. Only for this the server reads lists of tiles.

use std::collections::BTreeSet;
use std::io::Read;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use shared::api::{Code, NewVersion, Sha};
use shared::grid::{Place, Tile};

use crate::api::Fault;
use crate::app::App;

/// Unpacked.
const LARGEST_LIST: u64 = 64 << 20;

/// What counts of the list of a tile.
#[derive(Deserialize)]
struct Objects {
    objects: Vec<Object>,
}

#[derive(Deserialize)]
struct Object {
    shape: Option<String>,
}

/// Refuses a publication in which more or less leaves `base` than the ground of the tiles beside it, or in which that is gone.
pub async fn only_that_leaves(app: &App, base: &Sha, tiles: &[NewVersion]) -> Result<(), Fault> {
    let mut left: Value = parse(&read(app, base).await?)?;
    let gone = take_out(&mut left, tiles)
        .ok_or_else(|| Fault::internal(&"the list of base is not one"))?;
    let mut right = !gone.is_empty();
    // One by one: together they may be large.
    for new in tiles {
        let list = read(app, &new.manifest).await?;
        let Some(tile) = new.tile.tile() else {
            // The length too: a field that is there twice does not show in what was read.
            right &= serde_json::to_vec(&left).is_ok_and(|b| b.len() == list.len());
            right = right && parse::<Value>(&list)? == left;
            continue;
        };
        let has = parse::<Objects>(&list)?.objects.into_iter();
        let has: BTreeSet<String> = has.filter_map(|o| o.shape).collect();
        let own = |name: &&String| Tile::of_part(name) == Some(tile);
        if let Some(name) = gone.iter().filter(own).find(|name| !has.contains(*name)) {
            return Err(Fault::not_allowed(format!(
                "{tile} would have no ground: {name} leaves base and is not in the tile."
            )));
        }
    }
    if right {
        return Ok(());
    }
    Err(Fault::not_allowed(
        "Only an admin may work on base. Others can take the ground of their tiles out of it, and nothing else.",
    ))
}

/// Gives the names of the models that went. None when this is no list of a tile.
fn take_out(base: &mut Value, tiles: &[NewVersion]) -> Option<BTreeSet<String>> {
    let goes = |t| tiles.iter().any(|new| new.tile == Place::At(t));
    let shapes = base.get_mut("shapes")?.as_object_mut()?;
    let names = shapes.keys().filter(|n| Tile::of_part(n).is_some_and(goes));
    let gone: BTreeSet<String> = names.cloned().collect();
    shapes.retain(|name, _| !gone.contains(name));
    let blobs = shapes.values().filter_map(|m| m.get("blob")?.as_str());
    let used: BTreeSet<String> = blobs.map(str::to_owned).collect();
    let packs = base.get_mut("packs")?.as_object_mut()?;
    packs.retain(|sha, _| used.contains(sha));
    let objects = base.get_mut("objects")?.as_array_mut()?;
    let shape = |o: &Value| Some(o.get("shape")?.as_str()?.to_owned());
    objects.retain(|o| !shape(o).is_some_and(|s| gone.contains(&s)));
    Some(gone)
}

async fn read(app: &App, list: &Sha) -> Result<Vec<u8>, Fault> {
    let packed = app.storage.read(list, app.now()).await;
    let packed = packed.map_err(|e| Fault::storage(&e))?;
    let mut out = Vec::new();
    zstd::Decoder::new(&packed[..])
        .and_then(|from| from.take(LARGEST_LIST + 1).read_to_end(&mut out))
        .map_err(|_| Fault::bad_request("The list of a tile cannot be unpacked."))?;
    if out.len() as u64 > LARGEST_LIST {
        let error = "The list of a tile is too large to take ground out of base.";
        return Err(Fault::new(Code::TooLarge, error.into()));
    }
    Ok(out)
}

fn parse<T: DeserializeOwned>(list: &[u8]) -> Result<T, Fault> {
    serde_json::from_slice(list)
        .map_err(|_| Fault::bad_request("The list of a tile cannot be read."))
}
