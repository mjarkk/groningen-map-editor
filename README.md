# Groningen map editor

A 3D model of the Dutch city of Groningen, made by several people and their AI agents. The map is divided into tiles. Your agents claim a tile, work on it on your own
computer, and publish a new version, which ends the claim.

![The centre of Groningen from the air: on the left the bare shapes, on the right the finished map, with the Martini tower on the line between them](docs/clay-to-real.jpg)

| | |
|---|---|
| ![The Groninger Museum in the canal, with the old city behind it](docs/museum.jpg) | ![The football stadium and the two towers beside it, at the water](docs/stadium.jpg) |

It began as a map for [BeamNG.drive](https://www.beamng.com), made in [Agentic BeamNG Maps](https://github.com/mjarkk/abm), and the editor began as a copy of that
program. Now it is a map of its own, in a format of its own.

| Folder | |
|---|---|
| `editor/` | The desktop program (Rust, [GPUI](https://www.gpui.rs), wgpu): look around in the map, and let agents edit it over MCP |
| `server/` | Who may do what, claims and versions. Gives out the addresses for downloads and uploads (Rust) |
| `web/` | The page of the server: the map of all tiles, claims, people (Vite, React, TypeScript) |
| `shared/` | What editor and server agree on: the grid, the messages, and what may be in a tile |

![The old city from straight above](docs/map.jpg)

All pictures were made by the editor, from the map as it comes out of the tiles.

## Install

Download the package for your computer from [the latest release](https://github.com/mjarkk/groningen-map-editor/releases/latest). You need a graphics card with Vulkan, or a Mac with
Apple silicon.

| | Package | |
|---|---|---|
| Linux | `…-linux-x86_64.zip` | Unpack it and run `./groningen-map-editor --install` once. The editor is then in the menu of programs. Made for Ubuntu 22.04 and all that is newer |
| Windows | `…-windows-x86_64.zip` | Unpack it and open `groningen-map-editor.exe` |
| macOS | `…-macos-aarch64.zip` | Unpack it, and move the app to the folder Applications in your home folder (make it when it is not there) |

The program is not signed, for that costs money every year. So the first time your computer warns you:

- **Windows** says "Windows protected your PC". Choose *More info*, then *Run anyway*. Where Smart App Control is on, Windows refuses programs without a signature, and the
  only way is to build the editor yourself.
- **macOS** says that Apple could not verify the app. Close the message, open System Settings → Privacy & Security, scroll down, and choose *Open Anyway*.

Every release has the SHA-256 of its packages in `SHA256SUMS`.

After that the editor keeps itself up to date. It looks for a new release when it starts and every six hours, installs it, and shows **Update available** at the top. A click there
saves and restarts; nothing happens until you click. Config → Map shows the version. GitHub is told nothing but that somebody asks. An editor that you built yourself does the same.

## Working together

![The editor: the map from above with the borders of the tiles, who claimed which, and what everybody's agents see](docs/window.jpg)

1. Whoever manages the map makes you a token on [the page of the server](https://groningen-map.unknownclouds.com). The editor asks for it when it starts.
2. In the editor, Config → Connect agent has the command that connects Claude Code. Other programs that speak MCP over HTTP work too.
3. Ask your agent for something. It claims the tiles it needs, gets them with the tiles around them, and works. You look along, and walk around yourself.
4. When it is good, the agent publishes. Everybody else gets the new version by itself, within half a minute and also while they work. Tiles that you claimed or changed
   yourself are left alone. Config → Map turns this off. The first time, the map comes with one button (Config → Tiles) or by your agents; once most of it is on your computer, new
   tiles come by themselves too. When something looks wrong, *Refresh all* in Config → Tiles loads every tile again.

- Every tile has a short name, such as `MM61`: the letters go on to the east, the numbers to the south. The map and the page show it, and agents understand it, in capitals or not.
- Claiming is done by agents only, with their tool `tiles`. The window and the page show the claims.
- A person has at most 16 tiles at once. A claim ends after an hour in which none of their agents did anything. The work stays on your computer: claim the tile again and go on.
- Anybody can leave feedback on a spot, also in tiles of others: with the button *Feedback* or a right click on the map. It shows once you are close to it. Agents search it
  with their tool `feedback`, by tile, area, neighbourhood, author, text or age.
- What belongs in the map and what does not is in [docs/rules.md](docs/rules.md). Agents read it with their tool `rules`.
- Before they publish, agents go through a [list of common pitfalls](server/checklist.md). Their tool `checklist` gives the link to it on the server.
- Outside your own tiles you can look at everything, but change nothing.
- Everybody sees where the agents of the others are, and what they look at. Only the place of their viewpoint is sent; the picture is drawn on your own computer.
- All versions are kept, and an admin can bring one back.
- Now and then the tiles get a new format. The server converts them by itself, one by one. Until that is done one can look at a tile but not work on it, and work that you did not
  publish yet goes on afterwards. You need an editor that knows the new format; it updates itself.

## Status

Under construction.

- [x] Divide the map into tiles, store them, and get the same map back
- [x] The part of the editor that talks to the server
- [x] Server and web page
- [x] Edits outside your own tiles are refused
- [x] Agents claim, fetch and publish; the window shows everybody's tiles and agents
- [x] The editor on Linux and macOS
- [ ] The editor on Windows. It is built and passes its tests there, but nobody opened its window yet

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

Dividing a map that is still one project, for the first time that it goes to the server:

```sh
groningen-map-editor store <project folder> <new folder> <folder with *pand.geojson>
```

It reads everything back at the end and compares the surface of every material, the materials and the labels, signals and parking places with the original.
`unpack` makes a project of the result, to look at. `send <folder>` publishes it as the first version, with the token of an admin in `GME_TOKEN`.

## License

[WTFPL](LICENSE). The map itself is not in this repository. Map data in the pictures © OpenStreetMap contributors, ODbL.
