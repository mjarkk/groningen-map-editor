---
name: map-transformers
description: The border between the editor and server on one side, and the programs in map-transformers/ that turn the map into levels for games such as BeamNG on the other. Use before changing anything in map-transformers/, when adding a transformer for another game, and whenever a change in editor/, shared/, server/, web/ or the tile format is asked for, or seems handy, because of what a game or a transformer needs.
---

# The editor and server know nothing of the map transformers

The map belongs to no game. `map-transformers/<game>` turns it into something that one game can load, and depends on the map. Nothing depends on a transformer. `map-transformers/README.md`
has the rules for the transformers themselves.

## In editor/, shared/, server/ and web/

- Change nothing there because of a transformer or its game: no field, kind, check, limit, name, setting, export or tool. Solve it in the transformer.
- Do not name a game there. `shared/src/old.rs` is the one exception: it translates the first format.
- Does the map lack something that is true of the city, whatever the program that shows it, such as where one stops for a traffic light? That can go into the format, in neutral words and by the
  rules of `CLAUDE.md`. Ask the person first, and say that a transformer made you think of it.
- A change of the format is made for the map. Do not hold it back, bend it or keep something old alive for a transformer, and do not change the transformers in the same commit. Tell the person which
  of them have to follow: they stop at a format that they do not know.

## In map-transformers/

- Work in the folder of that one game only. A task there never touches a file outside `map-transformers/`.
- Each is a project of its own. Keep it out of `members` in the root `Cargo.toml`, out of the root `Cargo.lock`, `server/Dockerfile`, `release/`, `docs/release.md` and the version of the editor.
  No `path` dependency in either direction, also not on `shared`: the format in `docs/server.md` is all that they have in common.
- Build and test in its own folder. `cargo test --workspace` in the root does not run its tests, and must not.
- It only reads the data folder of the editor. It never writes there, and never uses `server.json` or the server.

## Check

`git status --short` shows changes on one side of the border only. If both sides changed for one task, something is in the wrong place.
