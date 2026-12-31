//! The list of what is in a tile, as far as the server looks into it. People made them, so nothing in one is trusted.

use std::io::Read;

use shared::api::{Code, NewVersion, Sha};
use shared::tile::{FORMAT, LARGEST_LIST, format_of};

use crate::api::Fault;
use crate::app::App;

pub enum Unpacked {
    List(Vec<u8>),
    TooLarge,
    Damaged,
}

pub fn unpack(packed: &[u8]) -> Unpacked {
    let mut out = Vec::new();
    let done = zstd::Decoder::new(packed)
        .and_then(|from| from.take(LARGEST_LIST + 1).read_to_end(&mut out));
    match done {
        Err(_) => Unpacked::Damaged,
        Ok(_) if out.len() as u64 > LARGEST_LIST => Unpacked::TooLarge,
        Ok(_) => Unpacked::List(out),
    }
}

/// One that somebody sent, unpacked.
pub async fn read(app: &App, list: &Sha) -> Result<Vec<u8>, Fault> {
    let packed = app.storage.read(list, app.now()).await;
    let packed = packed.map_err(|e| Fault::storage(&e))?;
    match unpack(&packed) {
        Unpacked::List(list) => Ok(list),
        Unpacked::Damaged => Err(Fault::bad_request(
            "The list of a tile cannot be unpacked.",
        )),
        Unpacked::TooLarge => Err(Fault::new(
            Code::TooLarge,
            format!(
                "The list of a tile is larger than {} MiB.",
                LARGEST_LIST >> 20
            ),
        )),
    }
}

/// Refuses lists that are not in the current format, such as those of an older editor.
pub async fn only_current(app: &App, tiles: &[NewVersion]) -> Result<(), Fault> {
    // One by one: together they may be large.
    for new in tiles {
        let list = read(app, &new.manifest).await?;
        let found = tokio::task::spawn_blocking(move || format_of(&list));
        match found.await.map_err(|e| Fault::internal(&e))? {
            Some(f) if f == FORMAT => {}
            Some(_) => {
                return Err(Fault::bad_request(format!(
                    "The list of {} is not in the format {FORMAT}. Update the editor, then publish again.",
                    new.tile
                )));
            }
            None => {
                return Err(Fault::bad_request(format!(
                    "The list of {} cannot be read.",
                    new.tile
                )));
            }
        }
    }
    Ok(())
}
