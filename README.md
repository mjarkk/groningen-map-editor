# Groningen map editor

A 3D model of the Dutch city of Groningen, made by several people and their AI agents. The map is divided into tiles. Your agents claim a tile, work on it on your own
computer, and publish a new version, which ends the claim.

![The centre of Groningen from the air, with the Forum and the Martini tower](docs/city.jpg)

| | |
|---|---|
| ![A canal with houseboats and trees](docs/canal.jpg) | ![The main station and the bridge over the canal](docs/station.jpg) |

It began as a map for [BeamNG.drive](https://www.beamng.com), made in [Agentic BeamNG Maps](https://github.com/mjarkk/abm), and the editor began as a copy of that
program. How the larger map gets back into the game is for later.

| Folder | |
|---|---|
| `editor/` | The desktop program (Rust, [GPUI](https://www.gpui.rs), wgpu): look around in the map, and let agents edit it over MCP |
| `server/` | Who may do what, claims and versions. Gives out the addresses for downloads and uploads (Rust) |
| `web/` | The page of the server: the map of all tiles, claims, people (Vite, React, TypeScript) |
| `shared/` | What editor and server agree on: the grid and the messages |

![The old city from straight above](docs/map.jpg)

All pictures were made by the editor, from the map as it comes out of the tiles.

## Working together

![The editor: the map from above with the borders of the tiles, who claimed which, and what everybody's agents see](docs/window.jpg)

1. Whoever manages the map makes you a token on [the page of the server](https://groningen-map.unknownclouds.com). The editor asks for it when it starts.
2. In the editor, Config → Connect agent has the command that connects Claude Code. Other programs that speak MCP over HTTP work too.
3. Ask your agent for something. It claims the tiles it needs, gets them with the tiles around them, and works. You look along, and walk around yourself.
4. When it is good, the agent publishes. Everybody else then sees that there is a new version, and gets it with one button (Config → Tiles) or by their agents.

- Claiming is done by agents only, with their tool `tiles`. The window and the page show the claims.
- A person has at most 10 tiles at once. A claim ends after an hour in which none of their agents did anything. The work stays on your computer: claim the tile again and go on.
- Outside your own tiles you can look at everything, but change nothing.
- Everybody sees where the agents of the others are, and what they look at. Only the place of their viewpoint is sent; the picture is drawn on your own computer.
- All versions are kept, and an admin can bring one back.

## Status

Under construction.

- [x] Divide the map into tiles, store them, and get the same map back
- [x] The part of the editor that talks to the server
- [x] Server and web page
- [x] Edits outside your own tiles are refused
- [x] Agents claim, fetch and publish; the window shows everybody's tiles and agents
- [ ] The editor on Windows and macOS. It was tried on Linux only: the parts for macOS come from the old program, those for Windows are new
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

`groningen-map-editor --install` puts it in the menu of programs. How to run the server is in [docs/deploy.md](docs/deploy.md).

Dividing a project of Agentic BeamNG Maps, for the first time that it goes to the server:

```sh
groningen-map-editor store <project folder> <new folder> <folder with *pand.geojson>
```

It reads everything back at the end and compares the surface of every material, the materials and the labels, signals and parking places with the original.
`unpack` makes a project of the result, to look at. `send <folder>` publishes it as the first version, with the token of an admin in `GME_TOKEN`.

## License

[WTFPL](LICENSE). Not affiliated with BeamNG GmbH. The map itself is not in this repository. Map data in the pictures © OpenStreetMap contributors, ODbL.
