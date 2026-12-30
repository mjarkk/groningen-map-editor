# The server and the storage

The map is divided into tiles. People claim tiles, change them on their own computer and publish a new version, which ends the claim.

- **R2 is the source of truth.** The bucket is private. It holds files named after their content (`blobs/<sha256>`), never changed once written.
- **The server** (`server/`, Rust with a SQLite file; `web/` is its page) knows the people, the claims and which version of every tile is the current one. It
  gives out addresses that work for an hour: for downloads and uploads people talk to R2 itself.
- Without R2 the server keeps the files in a folder and gives addresses of itself, signed in the same way. That is for tests and for trying it out.
- **The mirror** (optional) is a public bucket at Hugging Face with the same files. Only the server writes there. A program downloads from the mirror first and
  from R2 when that fails. It always checks the SHA-256, so it does not matter where a file came from.

## Tiles

A tile is one square of the web map grid ("slippy map") at zoom 15, about 734 x 732 m here. Its id is `<x>-<y>`, such as `16984-10641`; y goes south. The local frame of
the map is RD New (EPSG:28992) minus [235940, 581920], x east, y north, metres; `shared/src/grid.rs` has the formula. The outline of a tile is the straight line between its four corners in that frame, each
rounded to a millimetre, so that neighbours share their edge exactly.

`base` is one more tile, without a place: sky, sun, settings of the level and what is wider than tiles. Only admins claim it.

## Rules

- Token: `gme_` and 43 characters (32 random bytes, URL-safe base64). The server keeps its SHA-256 only and shows it once.
- Roles: `viewer` downloads; `member` also claims and publishes; `admin` also manages people, breaks claims and restores versions.
- One claim per tile. It ends by publishing, by letting go, or after 7 days (`CLAIM_DAYS`) without renewal. Anybody who publishes must have the claim **now**.
- A publication names the version it was made from (`base`). When that is not the current one, it is refused: nobody overwrites what they have not seen.
- Several tiles in one publication change together or not at all.
- All versions are kept. Restoring makes a new version that points to old content.
- A tile without a version has version 0 and no manifest: ground to be made. Which tiles may be claimed is the `area` that admins set.

## API

`shared/src/api.rs` has the types. JSON under `/api/v1`, with `Authorization: Bearer <token>`. An error is `{"error": "<sentence for people>", "code": "<word>"}` with a fitting status: 400 `bad_request`,
401 `no_access`, 403 `not_allowed`, 404 `not_found`, 409 `taken` / `not_yours` / `outdated` / `missing_blobs`, 413 `too_large`, 500 `failed`. Times are seconds since 1970. An unknown field is a mistake.

| Request | Answer |
|---|---|
| `GET /me` | `{"name", "role", "protocol": 1}` |
| `GET /tiles` | `{"area": {"x": [a, b], "y": [c, d]}, "now", "tiles": [Tile]}`; every tile that has a version or a claim |
| `GET /tiles/<id>/versions` | `{"versions": [{"version", "manifest", "by", "at", "note", "restored_from"?}]}`, newest first |
| `POST /claims` `{"tiles": [ids], "note"?}` | `{"claims": [Claim]}`; all or none. 409 `taken` with `"taken": [Claim]`. Claiming again what is yours renews it |
| `POST /claims/release` `{"tiles": [ids]}` | `{"released": [ids]}`; own claims; an admin may end anybody's |
| `POST /downloads` `{"blobs": [sha256]}` | `{"expires", "blobs": [{"sha256", "size", "url", "mirror"?}]}`; at most 200. Any role. 404 `not_found` with `"missing"` |
| `POST /uploads` `{"blobs": [{"sha256", "size"}]}` | `{"expires", "present": [sha256], "blobs": [{"sha256", "url", "headers": {..}}]}`; at most 200, each at most 64 MiB. For who has a claim, or an admin. Send with `PUT` and exactly these headers |
| `POST /publish` `{"tiles": [{"tile", "base", "manifest": sha256, "blobs": [sha256]}], "note", "keep"?}` | `{"tiles": [Tile]}`. `blobs` is all that the manifest needs. 409 `not_yours`, `outdated` (with `"tiles": [Tile]`) or `missing_blobs` (with `"missing"`). `keep: true` keeps the claims |
| `POST /restore` `{"tile", "version"}` | `{"tile": Tile}`; admin; refused while another has the claim |
| `PUT /area` `{"x": [a, b], "y": [c, d]}` | the same back; admin |
| `GET /people` | `{"people": [{"name", "role", "since", "last_seen"?}]}`; admin |
| `POST /people` `{"name", "role"}` | `{"name", "role", "token"}`; admin |
| `POST /people/<name>/token` | `{"name", "role", "token"}`; the old one stops at once |
| `PUT /people/<name>` `{"role"}` | the person |
| `DELETE /people/<name>` | `{}`; also ends their claims. Their name stays in the history |

`Tile`: `{"id", "version", "manifest": {"sha256", "size"} | null, "by"?, "at"?, "note"?, "claim": Claim | null}`.
`Claim`: `{"tile", "by", "since", "until", "note"?}`.

The size and the SHA-256 of an upload are part of its signature, so R2 refuses anything else. Before a version becomes current, the server looks in R2 whether every new
file is there with that size and checksum.

## A version of a tile

The manifest is JSON, compressed with zstd, stored as a blob like all others.

```json
{
  "format": "groningen-tile-1",
  "tile": "16984-10641",
  "origin": [-469, -582, 0],
  "outline": [[-468.091, -581.959], [265.795, -569.629], [253.439, 162.432], [-480.336, 150.103]],
  "objects": [],
  "shapes": {},
  "materials": {},
  "files": {},
  "loose": {}
}
```

- **objects**: `{"id", "class", "group", "name"?, "pos", "rot"?, "scale"?, "shape"?, "nodes"?, "fields"}` in coordinates of the map. A model whose points are given relative to `origin` stands at `origin`.
- **shapes**: name -> `{"blob", "at", "vertices", "indices", "parts", "collision_node"?, "billboard"?, "script"?}`. `blob` is the SHA-256 of a pack. Unpacked it holds, at byte `at`, the points (24 bytes
  each: position 3 x f32, normal 2 x i16 octahedral, uv 2 x f32), and then the indices (u32). All little-endian.
- A **pack** is one zstd frame of at most 32 MiB unpacked. In front of compression the bytes are put in columns, see `editor/src/tile.rs`. A new version keeps the packs of the version before for what did not change.
- **materials**: name -> definition, complete for this tile. **files**: path in the level -> `{"blob", "size", "zstd"?}`: textures.
- **loose**: the part of labels, signals and parking places that lies in this tile.

Two tiles may use one name for different things. What is loaded second then gets another name in the open map.
