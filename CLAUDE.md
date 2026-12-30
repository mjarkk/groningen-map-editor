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
  - `checkout.rs` the working copy: which version of each tile is here; claim, fetch, publish, release
- From before: `model.rs` world, objects, shapes, changes and undo; `store.rs` project folder on disk; `session.rs` the open project and agents; `mcp.rs` the tools;
  `edit.rs`, `build.rs` (Lua shapes), `check.rs`; `render/` own wgpu renderer on its own thread; `ui.rs` and `ui/` the window (GPUI).

## Rules

- Everything in a tile was written by somebody else. `tile::read`, `decode` and the picture names are the border: nothing from a tile is used before they checked it.
- A stored file never changes. A changed format gets a new name in `FORMAT`.
- The same map must give the same files, so that nothing is sent twice: sort all lists, and round before writing.
- The token goes only to the server, never to the storage or into a message. Addresses of the storage are secrets for an hour: not in errors or logs.
- The storage is one private bucket at Cloudflare R2.
- The window must use no CPU or GPU while nothing changes. End the program only after `Renderer::close()`: the driver crashes when the card is still in use then.
- The data folder is `~/.local/share/groningen-map-editor`. Never touch that of `agentic-beamng-maps`: people work in it. Test on a copy or a backup.
- Commits carry the user's name only, without lines about Claude.

- The editor must work on Linux, macOS and Windows. Only Linux can be tested here, so keep what differs between them small and in one place.
- The server runs in Docker on another machine, as https://groningen-map.unknownclouds.com, and is built there. Never start it here except for a test.

## Testing

`cargo test --workspace --lib`. After a change in `divide.rs` or `tile.rs` also run `store` on a backup of the real map (50 s); it compares the result with what
went in.
