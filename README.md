# Groningen map editor

A 3D model of the Dutch city of Groningen, made by several people and their AI agents. The map is divided into tiles. You claim a tile, work on it on your own
computer, and publish a new version, which ends the claim.

It began as a map for [BeamNG.drive](https://www.beamng.com), made in [Agentic BeamNG Maps](https://github.com/mjarkk/abm), and the editor began as a copy of that
program. How the larger map gets back into the game is for later.

| Folder | |
|---|---|
| `editor/` | The desktop program (Rust, [GPUI](https://www.gpui.rs), wgpu): look around in the map, and let agents edit it over MCP |
| `server/` | Who may do what, claims and versions. Gives out the addresses for downloads and uploads (Rust) |
| `web/` | The page of the server: the map of all tiles, claims, people (Vite, React, TypeScript) |
| `shared/` | What editor and server agree on: the grid and the messages |

## Status

Under construction.

- [x] Divide the map into tiles, store them, and get the same map back
- [x] The part of the editor that talks to the server
- [ ] Server and web page
- [ ] Claim, fetch and publish from the window and by agents
- [ ] The way back into BeamNG

## How the map is stored

[docs/server.md](docs/server.md) describes it completely. In short:

- A tile is a square of the web map grid at zoom 15, about 734 x 732 m. The grid goes on in all directions, so the map can grow.
- A house belongs to one tile as a whole. Ground, roads and all else are cut exactly on the border.
- All files are named after their content. A new version of a tile only adds what changed.
- Points are kept to half a millimetre, in columns, packed with zstd. The map of December 2026 (154,000 objects) takes 1.9 GB in 80 tiles, with all its textures. As
  a project of the old program it took 12 GB, much of it for undo.

## Build

You need [Rust](https://rustup.rs), a C and C++ compiler, and on Linux the development files of libxkbcommon and a graphics card with Vulkan.

```sh
cargo build --release -p editor      # target/release/groningen-map-editor
cargo test --workspace --lib
```

Dividing a project of Agentic BeamNG Maps, for the first time that it goes to the server:

```sh
groningen-map-editor store <project folder> <new folder> <folder with *pand.geojson>
```

It reads everything back at the end and compares the surface of every material with the original.

## License

[WTFPL](LICENSE). Not affiliated with BeamNG GmbH. The map itself is not in this repository.
