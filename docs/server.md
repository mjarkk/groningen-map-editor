# The server and the storage

The map is divided into tiles. People claim tiles, change them on their own computer and publish a new version, which ends the claim.

- **R2 is the source of truth.** The bucket is private. It holds files named after their content (`blobs/<sha256>`), never changed once written.
- **The server** (`server/`, Rust with a SQLite file; `web/` is its page) knows the people, the claims and which version of every tile is the current one. Feedback and the
  designs of signs are in its database too, and nowhere else. It gives out addresses that work for an hour: for downloads and uploads people talk to R2 itself.
- Without R2 the server keeps the files in a folder and gives addresses of itself, signed in the same way. That is for tests and for trying it out.

## Tiles

A tile is one square of the web map grid ("slippy map") at zoom 15, about 734 x 732 m here. Its id is `<x>-<y>`, such as `16984-10641`; y goes south. People and agents
may also say `MM61`, its **short name**: two letters for the column, `AA` at x = 16660 and on to the east, and the row, y - 10580. That covers all of the Netherlands; a tile
outside has only its id. The API and all files have ids only: editor and page translate (`Tile::short` in `shared/src/grid.rs`, `shortOf` in `web/src/logic.ts`). The local frame of
the map is RD New (EPSG:28992) minus [235940, 581920], x east, y north, metres; `shared/src/grid.rs` has the formula. The outline of a tile is the straight line between its four corners in that frame, each
rounded to a millimetre, so that neighbours share their edge exactly.

`base` is one more tile, without a place: sky, sun and settings of the whole map. Only admins claim it.

Every tile has its own ground. Empty ones up to 5 tiles from one that has a version, also slantwise, show **automatic ground**: flat grass that every editor lays itself, and that is in
no version of any tile. A field `automatic_ground` of a group in `base` names its material; without that field there is none. It lies in tiles of which no version is in that copy of
the map, and goes when the person claims the tile there. For the others it stays until the first version of the tile comes in.

## Rules

- Token: `gme_` and 43 characters (32 random bytes, URL-safe base64). The server keeps its SHA-256 only and shows it once.
- Roles: `viewer` downloads; `member` also claims and publishes, and makes designs of signs; `admin` also manages people, breaks claims and restores versions.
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
- A tile that is still in a format of before can be looked at, but not claimed or published, until the server has converted it. A new version is always in the current
  format.
- A tile without a version has version 0 and no manifest: nothing was made there yet. Which tiles may be claimed is fixed in `shared/src/province.rs`: all that the province of
  Groningen touches, and those that have a version.

## Conversion

When the format of the tiles changes, the server translates them itself (`server/src/convert.rs`, with `shared/src/old.rs`). It starts with the server, runs beside everything
else and does one tile at a time, `base` too; tiles that somebody has claimed go first. It can be stopped at any moment and goes on at the next start.

- Only the **list** of a tile is written again. The packs with models and the pictures stay as they are, so nobody downloads them again.
- The new list becomes the next version, with `converted_from`: the number of the version with the same content. `by`, `at` and `note` stay those of who made that content, and it
  counts as nobody's work. Versions of before stay as they are; restoring one converts it first.
- **Until then the tile is locked**: `POST /claims` and `POST /publish` refuse it with 403 `not_allowed`. `GET /tiles` says `unconverted: true`, and the editor and the page show it.
  A list in another format than the current one is refused with 400 `bad_request`, whoever sends it.
- **Claims stay**, and so does work that was not published. An editor that has version 7 of a tile and sees version 8 with `converted_from: 7` knows that it has the same content: it
  takes over the number, translates what is on that computer in the same way, and the work goes on. After several conversions it follows `converted_from` back through
  `GET /tiles/<id>/versions`, for tiles that its person changed or has claimed. When somebody published after the conversion, there is no such number for the version
  here, and the work is overtaken as always.
- A tile that **cannot be converted**, because it has something that the translation does not know, stays as it is, and locked. The reason is in the log, and for admins in `problem` of
  `GET /tiles`; others only hear there that it is so. The others go on. It is tried again at the next start. When the storage does not answer, the server tries again after half a minute, and then ever less often.
- `groningen-map-server check` only reads: it says for every tile whether it can be converted, and what of it gets lost. It also works before the update, beside a server of
  before.

`protocol` of `GET /me` is another number for every format: 4 now. Editors that know only a lower one stop there and say that they must be updated; they can still update themselves. An
editor of now lets people look at the map of a server with a lower protocol, but not work.

## Checklist

`GET /checklist.md`, outside the API and without a token, is `server/checklist.md`: common pitfalls to check before publishing a tile. The editor only gives agents the link.

## API

`shared/src/api.rs` has the types. JSON under `/api/v1`, with `Authorization: Bearer <token>`. An error is `{"error": "<sentence for people>", "code": "<word>"}` with a fitting status: 400 `bad_request`,
401 `no_access`, 403 `not_allowed`, 404 `not_found`, 409 `taken` / `too_many` / `not_yours` / `outdated` / `missing_blobs`, 413 `too_large`, 500 `failed`. Times are seconds since 1970. An unknown field is a mistake.

| Request | Answer |
|---|---|
| `GET /me` | `{"name", "role", "protocol": 4}` |
| `GET /tiles` | `{"area": {"x": [a, b], "y": [c, d]}, "rows": [[y, a, b]], "now", "tiles": [Tile]}`; every tile that has a version or a claim. `rows` are the tiles that may be claimed, from column a to b; `area` is the rectangle around them |
| `GET /tiles/<id>/versions` | `{"versions": [{"version", "manifest", "by", "at", "note", "restored_from"?, "converted_from"?}]}`, newest first |
| `POST /claims` `{"tiles": [ids], "note"?}` | `{"claims": [Claim]}`; all or none. 409 `taken` with `"taken": [Claim]`, or `too_many`. Claiming again what is yours renews it |
| `POST /claims/release` `{"tiles": [ids]}` | `{"released": [ids]}`; own claims; an admin may end anybody's |
| `POST /downloads` `{"blobs": [sha256]}` | `{"expires", "blobs": [{"sha256", "size", "url"}]}`; at most 200. Any role. 404 `not_found` with `"missing"` |
| `POST /uploads` `{"blobs": [{"sha256", "size"}]}` | `{"expires", "present": [sha256], "blobs": [{"sha256", "url", "headers": {..}}]}`; at most 200, each at most 64 MiB. For who has a claim, or an admin. Send with `PUT` and exactly these headers |
| `POST /publish` `{"tiles": [{"tile", "base", "manifest": sha256, "blobs": [sha256]}], "note", "keep"?}` | `{"tiles": [Tile]}`. `blobs` is all that the manifest needs. 409 `not_yours`, `outdated` (with `"tiles": [Tile]`) or `missing_blobs` (with `"missing"`). `keep: true` keeps the claims |
| `POST /presence` `{"agents": [{"name", "at": [x, y, z], "eye"?, "fov"?, "above"?, "doing", "idle"}], "totals"?: [{"looks", "edits"}]}` | `{"changed", "feedback", "signs", "now", "until": {"<name>": time}, "people": [{"name", "agents", "totals"?}]}`: tells where your agents are and gives everybody's. Any role |
| `GET /presence` | the same, without telling anything |
| `GET /feedback` | `{"now", "feedback": [Feedback]}`; all of it, also what was resolved, oldest first. Any role |
| `POST /feedback` `{"at": [x, y, z], "text"}` | `Feedback`. Any role, and no claim is needed. At most 1000 characters, and 1000 unresolved pieces of one person |
| `POST /feedback/<id>/resolve` `{"resolved", "note"?}` | `Feedback`; who left it, a member or an admin. `false` opens it again. What is so already stays as it was |
| `POST /feedback/<id>/delete` `{}` | `{}`; who left it, or an admin |
| `GET /signs` | `{"now", "signs": [Sign]}`; the current version of every design, also of those that are retired, in the order of their names. Any role |
| `PUT /signs/<name>` `{"base", "design"}` | `Sign`; member. `base` is the version it was made from, 0 for a new design. 409 `outdated` when that is not the current one. 400 for a name or a design that is not right, or one more than 2000 designs |
| `POST /signs/<name>/retire` `{"retired"}` | `Sign`; member. `false` takes it back. What is so already stays as it was |
| `GET /signs/<name>/versions` | `{"versions": [{"version", "design", "by", "at"}]}`, newest first. Any role |
| `POST /restore` `{"tile", "version"}` | `{"tile": Tile}`; admin; refused while another has the claim |
| `GET /people` | `{"people": [{"name", "role", "since", "last_seen"?, "days": [{"day", "published", "downloaded", "uploaded"}]}]}`; admin |
| `POST /people` `{"name", "role"}` | `{"name", "role", "token"}`; admin |
| `POST /people/<name>/token` | `{"name", "role", "token"}`; the old one stops at once |
| `PUT /people/<name>` `{"role"}` | the person |
| `DELETE /people/<name>` | `{}`; also ends their claims. Their name stays in the history |

`Tile`: `{"id", "version", "manifest": {"sha256", "size"} | null, "by"?, "at"?, "note"?, "claim": Claim | null, "converted_from"?, "unconverted"?: true, "problem"?}`; see
"Conversion" for the last three.
`Claim`: `{"tile", "by", "since", "until", "note"?}`.
`Feedback`: `{"id", "at": [x, y, z], "text", "by", "made", "resolved"?: {"by", "at", "note"?}}`.
`Sign`: `{"name", "version", "design", "by", "at", "retired"?: true}`; `by` and `at` are those of this version. [signs.md](signs.md) has what is in a `design`.

**Feedback** is what somebody thinks is wrong or missing at a place. It is kept in the database of the server and is no part of a tile, so that it can be left on the
work of others. `feedback` of `/presence` differs after every change of it, as `changed` does for the tiles; a server from before has no such number. The numbers of
deleted feedback are not used again. An editor shows it only within 150 m, or from above in a picture of at most 600 m high.

**Signs**: a sign in a tile only names its design and has its own values; the designs are one list for the whole map. They are in the database of the server, not in R2 and in
no tile: so they are in every backup of the database, no claim is needed for them, and a better design shows on all signs without a new version of any tile.

- A name is 1 to 48 small letters, digits and `-`. It never changes, and no design is ever deleted, because signs ask for it by name. `retired` says that it is not for new
  signs; those that have it still show it. It is no new version, and a new version does not take it back.
- All versions are kept. `base` must be the current version, so nobody overwrites what they have not seen. Saving exactly what is current gives that back, whatever `base` is, and makes
  no version: so a request whose answer got lost can be sent again.
- Nothing is stored before `Design::read` in `shared/src/signs/mod.rs` passed, and then as the server writes it: with all sizes as numbers with a point, and what was left out filled
  in. A design is at most 64 KB. Who gets one checks it again.
- The server begins with the designs of `shared/src/signs/starters.rs`, by `server`. At every start it adds those of which it does not know the name yet, and never
  touches one that is there: what people changed or retired stays so.
- `signs` of `/presence` differs after every change, as `feedback` does; a server from before has no such number.
- Designs are made and changed in the editor only, with its tool `signs`. The web page has nothing about signs. Editors draw them themselves.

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

The manifest is JSON, compressed with zstd, stored as a blob like all others. At most 64 MiB unpacked.

```json
{
  "format": "groningen-tile-4",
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
- **objects**: `{"id", "kind", "group"?, "name"?, "pos", "rot"?, "scale"?, "shape"?, "nodes"?, "fields"}` in coordinates of the map. `rot` has the
  x, y and z axis of the object as directions in the map, one after another, without scale. Ground, roads and all else that was cut on the borders stands at the origin of its tile (`Tile::origin`, whole metres), so that its points are small numbers.
- **shapes**: name -> `{"blob", "at", "vertices", "indices", "parts", "script"?}`. `blob` is one of `packs`; unpacked, the model starts at
  byte `at` with its points and then its indices, in columns. A part with `detail` -1 is not drawn: it is what cars hit.
- **Points** are 24 bytes: position 3 x f32, normal 2 x i16 octahedral, uv 2 x f32; so six numbers of 32 bits. **Indices** are u32. Both are stored as columns: of every number the
  difference with that of the row before (wrapping), and then of each of the numbers the lowest byte of all rows, the second byte of all rows, and so on. Neighbours differ
  little, so most of these bytes are zero and pack well. All little-endian. `into_columns` in `editor/src/tile.rs` is this in ten lines.
- A **pack** is one zstd frame of at most 32 MiB unpacked, unless one model alone is larger. A new version keeps the packs of the version before for what did not change.
- **materials**: name -> fields, complete for this tile. **files**: path in the map -> `{"blob", "size", "zstd"?}`: pictures.
- **loose**: the part of the JSON files of the map that lies in this tile: `labels.json`, `signals.json`, `parking.json` (docs/rules.md says what is in it), and in `base` `about.json`.
- **plans**: name -> `{"format", "blob", "size", "zstd"?}`, left out when there are none: what parts of the tile were made from. The models that came out of it are in the tile as
  always, so who does not know the format of a plan still sees everything. At most 8; names and formats are at most 32 lower case letters, digits, `-` and `_`. The server and the editor do not look
  inside. An editor that does not know the format of a plan keeps it as it is and lets nobody claim, change or publish that tile: the models would no longer fit the plan. **No editor
  knows any format yet**.

Two tiles may use one name or one object number for different things. What is loaded second then gets another one in the open map.

### Kinds of objects

A kind has these fields and no others. All of them can be left out. Colours are red, green and blue from 0 to 1, as on a screen. `key`, which all have, is for the build file that made an
object: it finds it again by this.

| Kind | Fields |
|---|---|
| `model` | `collision`: `none`, `simple` (the parts with detail -1) or `mesh` (what is drawn). `night_glow`: the colour in which it shines at night, for materials with `glow_by_object`. `signal`: which traffic light of `signals.json` it is. `color`, `color_2`, `color_3`: for materials with `color_by_object` |
| `road` | Where traffic drives; not drawn. `nodes` has the middle and the width of it. `one_way`, `lanes_left`, `lanes_right`, `speed_limit` in metres per second, `drivability` from 0 to 1, `gated`, `material`. `signals`: the names of the traffic lights that one stops for on this road, at most 32 |
| `water` | A block of 1 x 1 x 1 m times `scale`. `color`, `underwater_color`, `clarity`, `waves`, `ripples`, `foam`, `reflectivity` |
| `spot_light` | Shines along its y axis. `color`, `brightness`, `intensity`, `range` in metres, `inner_angle` and `outer_angle` in degrees, `shadows`, `on`: `night`, `always` or `never` |
| `point_light` | The same, with `radius` in the place of `range` and the angles |
| `start` | Where one who opens the map can begin |
| `signal` | What a traffic light means for traffic; not drawn, and beside the models of the light. It stands at the head of the light, and its y axis points to those who have to look at it. `signal`: its name in `signals.json`. `stop`: [x, y, z] on the road, where one stops for it, in the lane that waits. `road`: the `key` of that road, which has the name in its `signals` |
| `sign` | A sign, which looks as its design on the server says. Its y axis points to who reads it. `design`: the name of the design. `values`: what this one fills in, by the names of the inputs of the design: at most 16 numbers, or texts of at most 120 characters. `posts`: `design`, those of the design, or `none`. `height` in metres, from the ground to the lower edge of the sheet, in the place of that of the design. With posts, `pos` is on the ground between their feet; without, it is the middle of the back of the sheet, unless there is a `height`: then it is on the ground again |

Only in `base`: `group` (`automatic_ground`), `sky` (`brightness`, `shadow_distance`, `scattering`), `sun` (`latitude`, `longitude`, `axis_tilt`, `time`), `fog` (`color`, `density`, `height`,
`visible_distance`), `clouds` (`color`, `coverage`, `height`, `wind_speed`) and `plane`, flat ground without end (`material`, `picture_size` in metres).

### Fields of a material

| | |
|---|---|
| Colour | `color` (with opacity as the fourth number), `color_map`, `opacity`, `opacity_map` |
| Surface | `normal_map`, `normal_strength`, `roughness`, `roughness_map`, `metallic`, `metallic_map`, `coat`, `coat_roughness`, `coat_map`, `mirrors_sky` |
| From close by | `detail_scale`, and `detail_color_`, `detail_normal_`, `detail_roughness_` and `detail_opacity_`, each with `map` and `strength` |
| See-through | `cutoff`: not drawn where the opacity is lower, 0 to 255. `blend`: mixed with what is behind it, `alpha`, `premultiplied` or `add`; `depth_write`: and still hides what is drawn later |
| Sides and shadow | `two_sided`, `shadows` |
| Light | `glow`, `glow_color`, `glow_nits`, `glow_map`, `glow_by_object` |
| Colour of the object | `color_by_object`, `color_by_object_map` |
| For cars | `surface`: what it is to drive on, such as `asphalt` or `grass` |

All that ends in `map` is the path of a picture in the map, such as `art/generated/tex/brick.png`.

### Reading one

Whoever loads a tile must not trust it: other people made it. `Manifest::check` in `shared/src/tile.rs` allows only the kinds and fields above, with values that fit, only paths that stay
in the map and name a picture, and only possible numbers; `tile::read` in the editor also checks the packs and the models. So nothing in a tile can be a script, or name a file to read.

The server does not look whether the design of a `sign` exists, or has such inputs: designs change, and tiles stay. What is missing shows the default of the design.

**`groningen-tile-3`** is the same without the kind `sign`. **`groningen-tile-2`** is that without the kind `signal` and the field `signals` of a road. **`groningen-tile-1`** is the
format before that, with the names of the game for which the map was made first. `shared/src/old.rs` translates all three, and is the only place that knows those names. The editor still reads them, checks them as strictly as before the translation, and
then once more as every other tile. Nothing writes them any more.
