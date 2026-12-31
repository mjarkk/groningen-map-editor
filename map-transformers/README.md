# Map transformers

The map of Groningen belongs to no game. A program in this folder turns it into something that one game, or another program, can load.

| Folder | Makes |
|---|---|
| [`beamng`](beamng/README.md) | a level for BeamNG.drive |

## Each is a project of its own

- It has its own `Cargo.toml` with an empty `[workspace]`, its own `Cargo.lock`, toolchain, data and README, and is built and tested in its own folder. It is no member of the workspace
  above it, and it need not be in Rust. `cargo build` and `cargo test --workspace` in the root, the image of the server and the releases of the editor do not know that it is there.
- It reads what the editor stores and never writes there: the published tiles, in the format of [docs/server.md](../docs/server.md). It uses no code of `editor`, `shared` or `server`, and
  none of another transformer.
- **What a game needs or cannot do is solved in its transformer, never in the editor, the server or the map.** Names, limits, sizes of pictures, detail for far away, what the format does not
  say: all of that is here.
- The format changes for the map, without waiting for the transformers. They follow. Until then one must stop at what it does not know, and say so, instead of leaving it out.

## A new one

Make a folder with the name of the game. Its README says how to build it, where the result goes, which formats of tiles it reads and how it gets around the limits of the game. Put it in the
table above. What it builds stays out of git, by a `.gitignore` of its own.
