# Groningen map editor

A model of Groningen that several people edit, tile by tile. See README.md, and docs/server.md for the storage, the rules of claiming and the API.

## Where things are

- `shared/`: `grid.rs` the tiles, `api.rs` the messages. Both sides use these; change docs/server.md along.
- `server/`: Rust. `web/`: its page, Vite + React + TSX.
- `editor/src/`: began as a copy of Agentic BeamNG Maps (`~/Documents/agentic-beamng-maps`), which stays a program of its own. New here:
  - `divide.rs` divides a whole map for the first time: which tile gets what, and cutting on the borders
  - `tile.rs` a version of a tile as stored: writing, checking what others wrote, and putting tiles in the open map
  - `remote.rs` the client of the server
  - `claims.rs` who may change what: `World::change` for people and agents, `World::commit` only for what the program itself does
  - `update.rs` looks for a newer release on GitHub and installs it
  - `checkout.rs` the working copy: which version of each tile is here; claim, fetch, publish, release
  - `online.rs` signing in, and what goes to and comes from the server while the program runs: who is here, where agents look, which claims last
  - `library.rs` where the program keeps the map, the files of the tiles and the token
  - `system.rs`, `system/` all that differs between Linux, macOS and Windows, except installing (`desktop.rs`) and the video memory (`render/card.rs`)
- From before: `model.rs` world, objects, shapes, changes and undo; `store.rs` project folder on disk; `session.rs` the open project and agents; `mcp.rs` the tools;
  `edit.rs`, `build.rs` (Lua shapes), `sandbox.rs` in which their scripts run, `check.rs`; `assemble.rs` build files (docs/build-file.md); `overlay.rs` borders, names and
  viewpoints drawn into the world; `render/` own wgpu renderer on its own thread; `ui.rs` and `ui/` the window (GPUI): `enter.rs` signing in, `config.rs` the Config page, `download.rs` how far a download of tiles is.

## Rules

- Everything in a tile was written by somebody else. `tile::read`, `decode` and the picture names are the border: nothing from a tile is used before they checked it.
- `tile::harmless` says what may be in a tile at all: nothing that BeamNG would run. It is checked on every edit, before publishing and on reading.
- Claiming happens through the MCP tool `tiles` only: no button for it in the window or on the page. At most 10 tiles, one hour without work; the server decides both.
- Only positions of agents go to the server, never pictures. The window draws what they see itself: small, one at a time, and not while BeamNG runs.
- Work that was not published is never thrown away by itself: not when a claim ends, not when another published first, not when somebody else signs in. Only `discard` does.
- A stored file never changes. A changed format gets a new name in `FORMAT`.
- The same map must give the same files, so that nothing is sent twice: sort all lists, and round before writing.
- The token goes only to the server, never to the storage or into a message. Addresses of the storage are secrets for an hour: not in errors or logs.
- The storage is one private bucket at Cloudflare R2.
- The window must use no CPU or GPU while nothing changes. End the program only after `Renderer::close()`: the driver crashes when the card is still in use then.
- The data folder is `~/.local/share/groningen-map-editor`, in it `server.json` with the token, readable for its owner only. Never touch that of `agentic-beamng-maps`: people work in it. Test on a copy or a backup.
- Commits carry the user's name only, without lines about Claude.

- The editor must work on Linux, macOS and Windows. Only Linux can be tested here, so keep what differs between them small and in one place.
- The server runs in Docker on another machine, as https://groningen-map.unknownclouds.com, and is built there. Never start it here except for a test.

## Releases

The user makes them: Actions → Release → Run workflow (`.github/workflows/release.yml`). Never publish one, or make a tag, unless they ask. Empty version: the next patch version.
Without "publish" it only builds, tests and packs, as `0.2.0-test.<run>`: use that to try a change on Windows and macOS (`gh workflow run release.yml --ref <branch> -f publish=false`).

- Packages are made for Linux and Windows on x86_64 and for macOS on Apple silicon, by the choice of the user.
- A run takes what earlier runs compiled of the dependencies from GitHub's cache; the program itself is always built from the commit. The cache is made anew when `Cargo.lock`,
  `editor/Cargo.toml` or the toolchain changes, and GitHub throws it away after a week without a run. Only what a run on main leaves there is seen by all branches.
- GitHub sometimes has no Mac free and cancels that job after 15 minutes. "Re-run failed jobs" on the page of the run (`gh run rerun <run> --failed`) repeats only that one, and
  then publishes with the packages that the others made.
- `GME_VERSION` at build time makes a build a release. Without it the program never updates itself.
- `.github/package.sh` names the packages and `update.rs` looks for those names, and for the program at a fixed place in them: change both together. Editors that are out there
  look for the names of today.
- The updater takes only a newer whole version, checks size and SHA-256 with what GitHub's API says, takes nothing but the program out of the package, and lets that install itself
  with `--install`. So `--install` and `--version` must keep working without a window. The running program stays as it is until the person clicks.
- Whoever can publish a release here can run a program on the computers of all users. Keep the actions pinned to a commit, and `contents: write` in the last job only.
- `GME_RELEASES` names a stand-in for GitHub, on this computer only; `editor/tests/update.rs` uses it for a whole update.

## Testing

`cargo test --workspace`. After a change in `divide.rs` or `tile.rs` also run `store` on a backup of the real map (50 s); it compares the result with what
went in.

To try the editor with a server: start one that keeps its files in a folder (server/README.md), and give each person an `XDG_DATA_HOME` and `XDG_CONFIG_HOME` of their own,
`GME_SERVER` with the address of the server, and `AGENTIC_PORT`. `serve map <port>` runs without a window; the first time it takes the token from `GME_TOKEN`.
