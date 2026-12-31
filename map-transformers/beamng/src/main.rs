//! Turns the map of the Groningen map editor into a level for BeamNG.drive, see README.md.

mod build;
mod cdae;
mod check;
mod cost;
mod far;
#[cfg(test)]
mod game;
mod hidden;
mod level;
mod looks;
mod mesh;
mod names;
mod near;
mod pixels;
mod rays;
mod render;
mod ride;
mod seen;
mod solid;
mod split;
mod store;
mod trees;
mod util;
mod view;

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};

const HELP: &str = "transformer level <out> [--map <folder>] [--state <folder>] [--around x,y,metres]
    writes the level; only what changed since the last time is made again
    --map     what the editor stores (default ~/.local/share/groningen-map-editor)
    --state   what is remembered between runs (default: <out>.state)
    --around  only the squares near a point, to try something
transformer check <level> [<map>]
    whether all files are there and good, and cars hit the same as in the map
transformer hidden <level> [<list.json> [<map>]]
    looks for places where a car hits something that nobody sees, writes all of them to the list, and names their models
transformer ride <level> <map> <list.json>
    follows both wheel tracks of every lane, in the map and in the level, and writes all bumps to the list
transformer view <level> <picture.png> <x,y,z> <x,y,z> [near|far|solid]
    draws what the game loads when the camera stands at the first point and looks at the second
transformer cost <level> <x,y,z> <x,y,z>
    counts what the game has to draw there in one frame";

struct Options {
    out: PathBuf,
    map: PathBuf,
    state: Option<PathBuf>,
    around: Option<[f64; 3]>,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut o = Options {
        out: args.next().context(HELP)?.into(),
        map: PathBuf::from(home).join(".local/share/groningen-map-editor"),
        state: None,
        around: None,
    };
    while let Some(a) = args.next() {
        let v = args.next().context(HELP)?;
        match a.as_str() {
            "--map" => o.map = v.into(),
            "--state" => o.state = Some(v.into()),
            "--around" => {
                let all: Vec<f64> = v.split(',').map(str::parse).collect::<Result<_, _>>()?;
                o.around = Some(all.try_into().ok().context(HELP)?);
            }
            _ => bail!(HELP),
        }
    }
    Ok(o)
}

fn make(o: Options) -> Result<()> {
    let start = Instant::now();
    let say = move |text: String| println!("{:6.1} s  {text}", start.elapsed().as_secs_f32());
    let mut state = o.out.clone().into_os_string();
    state.push(".state");
    let work = build::Work { out: o.out, state: o.state.unwrap_or(state.into()) };
    work.is_ours()?;
    let mut map = store::Map::read(&o.map)?;
    if let Some([x, y, far]) = o.around {
        map.objects.retain(|p| p.shape.is_none() || (p.pos.x - x).abs().max((p.pos.y - y).abs()) < far + 400.0);
    }
    say(format!("{} tiles, {} objects, {} models", map.tiles, map.objects.len(), map.shapes.len()));
    let bounds = build::bounds(&map, &work)?;
    let mut split = split::split(&map, &bounds);
    if let Some([x, y, far]) = o.around {
        split.joined.retain(|c, _| {
            let m = split::corner(*c, split::CELL) + split::CELL / 2.0;
            (m.x - x).abs().max((m.y - y).abs()) < far
        });
    }
    let (built, pictures) = rayon::join(
        || build::build(&map, &split, &bounds, &work, &say),
        || level::pictures(&map, &work),
    );
    let built = built?;
    let mut files = level::write(&map, &split, &bounds, &built, &work)?;
    files.extend(pictures?);
    let gone = build::clean(&work, &files)?;
    let near: Vec<&build::Piece> = built.near.values().flatten().collect();
    let sum = |f: fn(&build::Piece) -> u32| near.iter().map(|p| f(p) as u64).sum::<u64>();
    say(format!(
        "{} files, {gone} old ones deleted. Near: {} models, {} slots, {} million triangles; collision: {} million",
        files.len(),
        near.len(),
        sum(|p| p.slots),
        sum(|p| p.triangles) / 1_000_000,
        built.solids.values().flatten().map(|s| u64::from(s.triangles)).sum::<u64>() / 1_000_000,
    ));
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("level") => make(options(args)?),
        Some("view") => view::make(args),
        Some("cost") => cost::count(args),
        Some("check") => check::make(args),
        Some("hidden") => hidden::make(args),
        Some("ride") => ride::make(args),
        _ => bail!(HELP),
    }
}
