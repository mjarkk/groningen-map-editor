# The server and the storage

The map is divided into tiles. People claim tiles, change them on their own computer and publish a new version, which ends the claim.

- **R2 is the source of truth.** The bucket is private. It holds files named after their content (`blobs/<sha256>`), never changed once written.
- **The server** (`server/`, Rust with a SQLite file; `web/` is its page) knows the people, the claims and which version of every tile is the current one. It
  gives out addresses that work for an hour: for downloads and uploads people talk to R2 itself.
- Without R2 the server keeps the files in a folder and gives addresses of itself, signed in the same way. That is for tests and for trying it out.

## Tiles

A tile is one square of the web map grid ("slippy map") at zoom 15, about 734 x 732 m here. Its id is `<x>-<y>`, such as `16984-10641`; y goes south. The local frame of
the map is RD New (EPSG:28992) minus [235940, 581920], x east, y north, metres; `shared/src/grid.rs` has the formula. The outline of a tile is the straight line between its four corners in that frame, each
rounded to a millimetre, so that neighbours share their edge exactly.

`base` is one more tile, without a place: sky, sun and settings of the level. Only admins claim it.

Every tile has its own ground. Empty ones up to 5 tiles from one that has a version, also slantwise, show **automatic ground**: flat grass that every editor lays itself, and that is in
no version of any tile. A field `automaticGround` of a group in `base` names its material; without that field there is none. It lies in tiles of which no version is in that copy of
the map, and goes when the person claims the tile there. For the others it stays until the first version of the tile comes in.

## Rules

- Token: `gme_` and 43 characters (32 random bytes, URL-safe base64). The server keeps its SHA-256 only and shows it once.
- Roles: `viewer` downloads; `member` also claims and publishes; `admin` also manages people, breaks claims and restores versions.
- One claim per tile, and at most 16 tiles per person at once (`MOST_CLAIMS`, 409 `too_many`). It ends by publishing, by letting go, or one hour (`CLAIM_LASTS`) after the
  agents of that person last did something. Anybody who publishes must have the claim **now**.
- Claiming, publishing and letting go is done by agents, through the editor. The web page only shows it; there an admin can end a claim of somebody who is gone.
- What keeps claims alive is **work**, not an open program: with every `POST /presence` the server sets the end of all claims of that person to one hour after the least
  `idle` of their agents, and never earlier than it was. Claiming again what is yours does the same.
- When a claim ran out, the work stays in the copy of the map of that person. They can claim the tile again and go on, unless somebody else published it meanwhile.
- A publication names the version it was made from (`base`). When that is not the current one, it is refused: nobody overwrites what they have not seen.
- Several tiles in one publication change together or not at all.
- **Ground that is still in `base`** (models named after a tile, `<name>.16984-10641.dae`) can be taken out by who has that tile claimed, without being an admin and without a
  claim on `base`: they publish `base` together with the tile. The server reads the lists and refuses it with 403 unless `base` loses exactly the models named after
  the tiles in this publication, their objects and the packs that nothing in it uses any more, and each of these tiles has them now. While somebody has `base` claimed
  this is refused with 409.
- The editor gets new versions by itself, also while it runs: when `changed` of `/presence` is another number it asks for `/tiles`. Not of tiles that this person has claimed or
  changed. Tiles that were never on that computer come too once at least half of those with a version are there; before that, the large first download waits until it is asked for.
- All versions are kept. Restoring makes a new version that points to old content. A tile that goes back to a version from before its ground was taken out
  of `base`, by `hand-out-ground` or by who had it claimed, has no ground: `base` does not get it back.
- A tile without a version has version 0 and no manifest: nothing was made there yet. Which tiles may be claimed is fixed in `shared/src/province.rs`: all that the province of
  Groningen touches, and those that have a version.

## Checklist

`GET /checklist.md`, outside the API and without a token, is `server/checklist.md`: common pitfalls to check before publishing a tile. The editor only gives agents the link.

## API

`shared/src/api.rs` has the types. JSON under `/api/v1`, with `Authorization: Bearer <token>`. An error is `{"error": "<sentence for people>", "code": "<word>"}` with a fitting status: 400 `bad_request`,
401 `no_access`, 403 `not_allowed`, 404 `not_found`, 409 `taken` / `too_many` / `not_yours` / `outdated` / `missing_blobs`, 413 `too_large`, 500 `failed`. Times are seconds since 1970. An unknown field is a mistake.

| Request | Answer |
|---|---|
| `GET /me` | `{"name", "role", "protocol": 1}` |
| `GET /tiles` | `{"area": {"x": [a, b], "y": [c, d]}, "rows": [[y, a, b]], "now", "tiles": [Tile]}`; every tile that has a version or a claim. `rows` are the tiles that may be claimed, from column a to b; `area` is the rectangle around them |
| `GET /tiles/<id>/versions` | `{"versions": [{"version", "manifest", "by", "at", "note", "restored_from"?}]}`, newest first |
| `POST /claims` `{"tiles": [ids], "note"?}` | `{"claims": [Claim]}`; all or none. 409 `taken` with `"taken": [Claim]`, or `too_many`. Claiming again what is yours renews it |
| `POST /claims/release` `{"tiles": [ids]}` | `{"released": [ids]}`; own claims; an admin may end anybody's |
| `POST /downloads` `{"blobs": [sha256]}` | `{"expires", "blobs": [{"sha256", "size", "url"}]}`; at most 200. Any role. 404 `not_found` with `"missing"` |
| `POST /uploads` `{"blobs": [{"sha256", "size"}]}` | `{"expires", "present": [sha256], "blobs": [{"sha256", "url", "headers": {..}}]}`; at most 200, each at most 64 MiB. For who has a claim, or an admin. Send with `PUT` and exactly these headers |
| `POST /publish` `{"tiles": [{"tile", "base", "manifest": sha256, "blobs": [sha256]}], "note", "keep"?}` | `{"tiles": [Tile]}`. `blobs` is all that the manifest needs. 409 `not_yours`, `outdated` (with `"tiles": [Tile]`) or `missing_blobs` (with `"missing"`). `keep: true` keeps the claims |
| `POST /presence` `{"agents": [{"name", "at": [x, y, z], "eye"?, "fov"?, "above"?, "doing", "idle"}], "totals"?: [{"looks", "edits"}]}` | `{"changed", "feedback", "now", "until": {"<name>": time}, "people": [{"name", "agents", "totals"?}]}`: tells where your agents are and gives everybody's. Any role |
| `GET /presence` | the same, without telling anything |
| `GET /feedback` | `{"now", "feedback": [Feedback]}`; all of it, also what was resolved, oldest first. Any role |
| `POST /feedback` `{"at": [x, y, z], "text"}` | `Feedback`. Any role, and no claim is needed. At most 1000 characters, and 1000 unresolved pieces of one person |
| `POST /feedback/<id>/resolve` `{"resolved", "note"?}` | `Feedback`; who left it, a member or an admin. `false` opens it again. What is so already stays as it was |
| `POST /feedback/<id>/delete` `{}` | `{}`; who left it, or an admin |
| `POST /restore` `{"tile", "version"}` | `{"tile": Tile}`; admin; refused while another has the claim |
| `GET /people` | `{"people": [{"name", "role", "since", "last_seen"?, "days": [{"day", "published", "downloaded", "uploaded"}]}]}`; admin |
| `POST /people` `{"name", "role"}` | `{"name", "role", "token"}`; admin |
| `POST /people/<name>/token` | `{"name", "role", "token"}`; the old one stops at once |
| `PUT /people/<name>` `{"role"}` | the person |
| `DELETE /people/<name>` | `{}`; also ends their claims. Their name stays in the history |

`Tile`: `{"id", "version", "manifest": {"sha256", "size"} | null, "by"?, "at"?, "note"?, "claim": Claim | null}`.
`Claim`: `{"tile", "by", "since", "until", "note"?}`.
`Feedback`: `{"id", "at": [x, y, z], "text", "by", "made", "resolved"?: {"by", "at", "note"?}}`.

**Feedback** is what somebody thinks is wrong or missing at a place. It is kept in the database of the server and is no part of a tile, so that it can be left on the
work of others. `feedback` of `/presence` differs after every change of it, as `changed` does for the tiles; a server from before has no such number. The numbers of
deleted feedback are not used again. An editor shows it only within 150 m, or from above in a picture of at most 600 m high.

**Days**: what somebody did on each of the last 3 days (`LAST_DAYS`) on which they were active: their agents worked, or files went to or from them. `day` is its start, in
UTC; the newest is first. `published` is how many versions of tiles they made, without those they restored; the other two are bytes. The server counts this itself, so it
needs nothing from the editor: a download when it gives out the address, also when it is broken off afterwards, and an upload when it finds the file in the storage. The
owner is not counted.

**Presence**: an editor tells where its agents look and what they do, every 3 seconds while they work and every 20 seconds otherwise. That takes the place of what it
told before, and is forgotten 45 seconds after the last word (`PRESENT`), or at once with an empty list. It is kept in memory only, never on disk. Only the place of the viewpoint
and the direction go over the network, never a picture: every editor draws what the agents of others see from its own copy of the map. `changed` is a number that
differs after every change of a claim or a version, so that nobody has to ask for all tiles to stay up to date. A claim that only lasts longer is no such change:
`until` has the time at which the claims of everybody end. `totals` says how often each agent looked and edited since its editor was started, in the order of
`agents`; editors up to 0.1.1 leave it out, and refuse an answer with a new field in `agents`. At most 64 agents of a person, names up to 40
characters and `doing` up to 200, without control characters; numbers must be finite. More is refused with 400.

The size and the SHA-256 of an upload are part of its signature, so R2 refuses anything else. Before a version becomes current, the server looks in R2 whether every new
file is there with that size and checksum.

## A version of a tile

The manifest is JSON, compressed with zstd, stored as a blob like all others.

```json
{
  "format": "groningen-tile-1",
  "tile": "16984-10641",
  "outline": [[-468.274, -582.197], [265.612, -569.866], [253.256, 162.195], [-480.518, 149.865]],
  "packs": {},
  "objects": [],
  "shapes": {},
  "materials": {},
  "files": {},
  "loose": {}
}
```

- **outline**: the corners, for other programs; the editor computes them. `base` has none.
- **packs**: SHA-256 -> `{"size", "raw", "shared"?}`: the files with the models, packed and unpacked size. `shared`: other tiles use it too.
- **objects**: `{"id", "class", "group", "name"?, "pos", "rot"?, "scale"?, "shape"?, "nodes"?, "fields"}` in coordinates of the map. `rot` has the
  x, y and z axis of the object as directions in the map, one after another, without scale. A light is an object of class `SpotLight`, which shines along its y axis, or `PointLight`. Ground, roads and all else that was cut on the borders stands at the origin of its tile (`Tile::origin`, whole metres), so that its points are small numbers.
- **shapes**: name -> `{"blob", "at", "vertices", "indices", "parts", "collision_node"?, "billboard"?, "script"?}`. `blob` is one of `packs`; unpacked, the model starts at
  byte `at` with its points and then its indices, in columns.
- **Points** are 24 bytes: position 3 x f32, normal 2 x i16 octahedral, uv 2 x f32; so six numbers of 32 bits. **Indices** are u32. Both are stored as columns: of every number the
  difference with that of the row before (wrapping), and then of each of the numbers the lowest byte of all rows, the second byte of all rows, and so on. Neighbours differ
  little, so most of these bytes are zero and pack well. All little-endian. `into_columns` in `editor/src/tile.rs` is this in ten lines.
- A **pack** is one zstd frame of at most 32 MiB unpacked, unless one model alone is larger. A new version keeps the packs of the version before for what did not change.
- **materials**: name -> definition, complete for this tile. **files**: path in the level -> `{"blob", "size", "zstd"?}`: textures.
- **loose**: the part of labels, signals and parking places that lies in this tile.

Two tiles may use one name or one object number for different things. What is loaded second then gets another one in the open map.

Whoever loads a tile must not trust it: other people made it. The editor refuses one with objects of a class that a map does not need, with fields that BeamNG would run or read a
file by, with paths outside the level, or with numbers that do not fit (`tile::read`).
