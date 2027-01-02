# Groningen map editor

A model of Groningen that several people edit, tile by tile. See README.md, and docs/server.md for the storage, the rules of claiming and the API.

## Where things are

- `shared/`: `grid.rs` the tiles, `province.rs` which of them may be claimed, `api.rs` the messages, `tile.rs` what a stored tile is and what may be in it: all kinds of things and
  their fields. Both sides use these; change docs/server.md along. `old.rs` the format of before and its translation: the only place with the names of the game that the map was made for
  first.
- `server/`: Rust. `convert.rs` converts the tiles in a format of before by itself, `lists.rs` reads the lists of tiles. `web/`: its page, Vite + React + TSX.
- `editor/src/`: began as a copy of Agentic BeamNG Maps (`~/Documents/agentic-beamng-maps`), which stays a program of its own. New here:
  - `divide.rs` divides a whole map for the first time: which tile gets what, and cutting on the borders
  - `tile.rs` a version of a tile as stored: writing, checking what others wrote, and putting tiles in the open map
  - `before.rs` reads project folders in a format of before; `store.rs` writes only the current one, and first keeps the folder as it was (`Project::keep_before`)
  - `remote.rs` the client of the server
  - `claims.rs` who may change what: `World::change` for people and agents, `World::commit` only for what the program itself does. `Lock` says why nobody can work in a tile
  - `update.rs` looks for a newer release on GitHub and installs it
  - `checkout.rs` the working copy: which version of each tile is here; claim, fetch, publish, release
  - `online.rs` signing in, and what goes to and comes from the server while the program runs: who is here, where agents look, which claims last
  - `follow.rs` gets new versions of tiles, in a thread of its own and by the setting `new_versions`; tiles that were never here only once most of the map is, and never those that
    were claimed or changed here
  - `parking.rs` the parking places in `parking.json`; `overlay::roads` draws them along with the roads
  - `ground.rs` flat grass that the program lays itself in empty tiles around those that were made, until this person claims them. It is in no tile and never goes to the server
  - `hand_out.rs` the command `hand-out-ground`: gives the tiles their part of the ground that was one model in `base`. For a map from before `ground.rs`, or right after `store` and `send`.
    Also `take_ground` of the MCP tool `tiles`: what is still in `base` of a tile, taken out by who has it claimed
  - `lights.rs` where light comes from and where it goes: `spot_light` and `point_light` objects, that `overlay::lights` draws. Only a sign: the renderer lights nothing with them
  - `signals.rs` the `signal` objects beside traffic lights: where one stops and on which road, and what does not fit between the two (`check`); `overlay::roads` draws them
  - `signs.rs`, `signs/` the `sign` objects: the list of designs here, kept beside the map, and the model that the program makes for each sign. The models are in `World::signs` and in no
    tile: `World::shape_of` is the model of the map that an object has, `World::model_of` gives that of a sign too, for all that shows or measures
  - `feedback.rs` what people think of places: it is on the server and in no tile, shows only from close by, and has filters for the MCP tool `feedback`. `ui/feedback.rs` reads
    and leaves it in the window
  - `library.rs` where the program keeps the map, the files of the tiles and the token
  - `cells.rs` things in squares of the map, so that looking for them takes no longer when the map grows; the renderer has one of its own, and
    `near.rs` the one of a world: use `World::around` and `World::along`, never all objects, for what is near a place
  - `system.rs`, `system/` all that differs between Linux, macOS and Windows, except installing (`desktop.rs`) and the video memory (`render/card.rs`)
- Signs: a sign in a tile names a design and has its own values. `shared/src/signs/` says what a design is, draws it (`draw`) and has the designs that a server begins with
  (`starters/`); docs/signs.md describes them. `server/src/signs.rs` stores all versions, in its database. They are designed with the MCP tool `signs`
  of the editor, which gives agents docs/signs.md.
- `docs/rules.md` what belongs in the map. It is built into the program: the MCP tool `rules` gives it to agents, so a changed rule reaches them with the next release.
- `server/checklist.md` common pitfalls to check before publishing a tile. The server gives it at `/checklist.md`, and the MCP tool `checklist` gives agents the link, so a change
  reaches them with the next update of the server, without a release.
- From before: `model.rs` world, objects, shapes, changes and undo; `store.rs` project folder on disk; `session.rs` the open project and agents; `mcp.rs` the tools;
  `edit.rs`, `build.rs` (Lua shapes), `sandbox.rs` in which their scripts run, `check.rs`; `assemble.rs` build files (docs/build-file.md); `overlay.rs` borders, names and
  viewpoints drawn into the world; `render/` own wgpu renderer on its own thread; `ui.rs` and `ui/` the window (GPUI): `enter.rs` signing in, `config.rs` the Config page, `download.rs` how far a download of tiles is.

## Rules

- Everything in a tile was written by somebody else. `tile::read`, `decode` and the picture names are the border: nothing from a tile is used before they checked it.
- `check_object` and `check_material` in `shared/src/tile.rs` say what may be in a tile at all: only the kinds and fields listed there, so nothing that any program would run. They are
  checked on every edit, before publishing and on reading. What comes in the format of before is also checked before its translation.
- A new field or kind goes in that list, in docs/server.md, and in a new `FORMAT` when an editor of before would lose it or refuse it.
- Tiles have a short name for people (`MM61`) beside their id. Show it with `Place::short` or `Place::full` and read what was typed with `Place::typed`; files, the API and `parse`
  have ids only.
- Every tile has its own ground; `base` has none. Models in `art/automatic_ground/` are the program's own: people cannot place them, and a tile that has one is refused.
- What a sign looks like is never stored with it: no model, no pictures, nothing in `shape`. Models and materials in `art/automatic_signs/` are the program's own, and a tile that has one is
  refused. A changed design is no change of a tile and no work of the person here.
- A design from the server is used only after `Design::read`. One that this program does not understand must not hide the others.
- Signs are designed through the MCP tool `signs` only, and drawn on the computer of that person by `draw` in `shared/`, which gives the same on every computer. No designer and no signs
  on the web page, and no drawing on the server.
- No design is ever deleted, only retired: signs ask for it by name.
- Labels are made and changed through the MCP tool `labels` only: the window just shows them.
- Claiming happens through the MCP tool `tiles` only: no button for it in the window or on the page. At most 16 tiles, one hour without work; the server decides both.
- Only positions of agents go to the server, never pictures. The window draws what they see itself: small, and one at a time.
- Work that was not published is never thrown away by itself: not when a claim ends, not when another published first, not when somebody else signs in. Only `discard` does.
- A stored file never changes. A changed format gets a new name in `FORMAT`, and a translation: the server converts all tiles and marks each new version with `converted_from`, by
  which editors know that they have the same content. So the translation on both sides must give the same, to the byte: it is only in `shared/`.
- What a translation leaves out without telling is a mistake. It counts what has no meaning any more, and refuses a tile with something that it does not know.
- A tile in a format of before is locked, for editors and on the server, and so is one with a plan in a format that this editor does not know (`tile::PLANS`).
- The same map must give the same files, so that nothing is sent twice: sort all lists, and round before writing.
- The token goes only to the server, never to the storage or into a message. Addresses of the storage are secrets for an hour: not in errors or logs.
- The storage is one private bucket at Cloudflare R2.
- The window must use no CPU or GPU while nothing changes. End the program only after `Renderer::close()`: the driver crashes when the card is still in use then.
- The data folder is `~/.local/share/groningen-map-editor`, in it `server.json` with the token, readable for its owner only. Never touch that of `agentic-beamng-maps`: people work in it. Test on a copy or a backup.
- Commits carry the user's name only, without lines about Claude.

- The editor must work on Linux, macOS and Windows. Only Linux can be tested here, so keep what differs between them small and in one place.
- The server runs in Docker on another machine, as https://groningen-map.unknownclouds.com, and is built there. Never start it here except for a test.

## Releases

Made by hand from the user's Mac: that builds for Apple silicon, the builder on komputer for Linux and Windows on x86_64. docs/release.md has the steps, and
the skill `do-release` (`.claude/skills/do-release`) follows them. Never publish a release or make a tag unless the user asks; when they do, publish it directly.

- A build gets its version from `GME_VERSION` in the environment, or else from `.cargo/config.toml`. So a build from source updates itself too, once there is a release with a
  higher version than the one in that file.
- `release/package.sh` names the packages, and `update.rs` looks for those names and for the program at a fixed place in them: change both together. Editors that are out there
  look for the names of today.
- The updater takes only a newer whole version, checks size and SHA-256 with what GitHub's API says, takes nothing but the program out of the package, and lets that install itself
  with `--install`. So `--install` and `--version` must keep working without a window. The running program stays as it is until the person clicks.
- Whoever can publish a release here can run a program on the computers of all users.
- `GME_RELEASES` names a stand-in for GitHub, on this computer only; `editor/tests/update.rs` uses it for a whole update.

## Testing

`cargo test --workspace`. After a change in `divide.rs` or `tile.rs` also run `store` on a backup of the real map (50 s); it compares the result with what
went in.

After a change in what the window shows or does, look at it with the skill `check-window` (Linux): it runs the window on a screen that nobody sees, clicks and types in it,
and takes pictures.

How long pictures of a real map take: the ignored test `how_long_pictures_of_a_real_map_take` in `render/gpu.rs`, with `GME_BENCH` as the folder of a copy of the map. It
measures what the program does before the card starts, on the processor and never on the real card, and with `GME_BENCH_DRAW` and `GME_BENCH_PICTURES` it keeps the pictures, to
compare before and after a change. Compare only what ran at the same time: other programs make it twice as slow.

To try the editor with a server: start one that keeps its files in a folder (server/README.md), and give each person an `XDG_DATA_HOME` and `XDG_CONFIG_HOME` of their own,
`GME_SERVER` with the address of the server, and `AGENTIC_PORT`. `serve map <port>` runs without a window; the first time it takes the token from `GME_TOKEN`.
