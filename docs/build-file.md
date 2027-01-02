# The build file

`project` with `do: "build"` and `file: "<path>.json"` puts finished meshes and placements in the open map. Any program
can write such a file. `dry_run: true` only counts.

Everything must lie in tiles that you have claimed, also what gives way; otherwise nothing changes, and the answer names the other tile. Make
one file for each tile and end its meshes on the border: an object belongs to the tile in which its position lies, also where it
reaches over the border. `tiles` gives the names, and `Tile::outline` in `shared/src/grid.rs` the corners.

Metres, x east, y north, z up. Triangles are counter-clockwise seen from outside; their back is not drawn.

```json
{
  "format": "groningen-build-2",
  "name": "centre_w",
  "data": "centre_w.bin",
  "materials": {"my_brick": {"color_map": "art/generated/tex/my_brick.color.png", "roughness": 0.8}},
  "textures": {"art/generated/tex/my_brick.color.png": "/absolute/path/brick.png"},
  "meshes": [],
  "shapes": {},
  "objects": [],
  "roads": []
}
```

Only `format` and `name` (letters, digits, `_`) are required. An unknown field is a mistake, not ignored. All mistakes are
listed at once, and nothing changes as long as there is one.

Files of the format before this one, `agentic-build-1`, still work: their names are translated when the file is read, and they take the place of what
was built from them earlier. Write no new ones.

**Arrays** are a plain list, or `{"at": <offset in bytes>, "n": <number of values>}` in the file `data`, which holds raw
little-endian numbers without a header. `at` is a multiple of 4. `p`, `uv` and `n` are 32-bit floats, `t` is 32-bit unsigned.
To write the data file again, make a new one and put it in the place of the old one; do not change it while it is read.

**materials** define what the project may lack. A material the project has under that name stays as it is and is used. The list of their fields is in
docs/server.md; the tool `materials` shows those of one that is there. A picture is named by its path in the map, `art/...`. **textures** are the files
for them; a file the project has with other content is a mistake.

## meshes: ground, roads, buildings

One for each part and material, in world coordinates, as large as you like: they are divided into squares and joined per square.

| Field | |
|---|---|
| `name` | only for messages |
| `material` | |
| `p`, `t` | points, and three point numbers per triangle |
| `uv` | two per point, v upward |
| `n` | normal per point; default flat per triangle |
| `up` | `true`: all normals straight up, for ground made of thin triangles |
| `solid` | `false`: cars go through it. Default `true` |
| `reach` | metres from which it is not drawn at all |
| `far` | `"flat"`: simpler from 200 and 500 m, for ground and paving. `"thin"`: loose parts too thin to see from there are left out, for window frames and railings. Default `"same"` |
| `group` | the group of the objects, `<name>_<group>`. Default `static` |
| `layer` | parts with another layer never share a shape |
| `fields` | other fields for the objects |

Every material of every shape is drawn by itself, which costs time. Squares are 1024 m, and smaller only where a material has
many triangles. Parts with another `group`, `layer`, `solid`, `reach` or `fields` do not share shapes, so use few of these.

## shapes: models placed more than once

```json
"art/generated/centre_w/tower.dae": {
  "levels": [{"pixels": 250, "parts": [{"material": "my_brick", "p": [], "t": []}]}, {"pixels": 2, "parts": []}],
  "simplify": false,
  "collision": "box"
}
```

A level is drawn as long as the model is at least `pixels` high on the screen; finest first. With one
level and `simplify` the versions for far away are made. `collision` is a simple shape for cars to hit: `"box"`, or a list of
`{"p", "t"}`.

## objects: placements, lights, water

`{"shape": "art/...dae", "pos": [x, y, z], "yaw": 90}` with a shape of the file or the project, or
`{"kind": "spot_light", "name": "lamp_1", "pos": [x, y, z], "fields": {"range": 20}}` for another kind: `spot_light`, `point_light`,
`water`, `start` or `sign`. docs/server.md has the fields of each.

- A `spot_light` shines along its own y axis, so without `rot` to the north: `"rot": [1, 0, 0, 0, 0, 1, 0, -1, 0]` is straight down.
- A `sign` has a design of the tool `signs` in its fields: `{"design": "street-name", "values": {"street": "Herestraat"}}`. Its y axis points to who reads
  it: `"yaw": 180` is for who goes north. It takes no `shape` and no `scale`.
- `yaw` in degrees counter-clockwise, or `rot`: the rows of the matrix M in `world = M * point`, without scale. `scale`: `[x, y, z]`.
- `collision`: `"mesh"`, `"simple"` (its collision shape) or `"none"`. Default, like all other fields: as most copies of that shape
  in the project.
- `fields`: other fields; `null` removes one. `group`: default `props`.

## roads: what traffic follows

`{"name": "road_1", "nodes": [[x, y, z, width], ...], "fields": {"one_way": true, "lanes_left": 0, "lanes_right": 1}}`,
`group` default `ai_roads`.

## Making room

`clear` in the call names files with what gives way, in the same change, so that nobody sees an empty district and one undo takes
all of it back:

```json
{"calls": [
  {"tool": "cut", "arguments": {"area": {"polygon": [[0, 0], [100, 0], [100, 100]], "from": [12, 15], "materials": ["grass"], "exact": true}}},
  {"tool": "edit", "arguments": {"ops": [{"do": "delete", "which": {"ids": [31, 32]}}]}}
]}
```

`keep` beside `calls` names what stays all the same. It goes for the calls of all files of the build:

```json
{"keep": [{"why": "the hospital", "materials": ["grn_umcg_*"], "polygon": [[-1760, 290], [-1390, 290], [-1390, 625], [-1760, 625]]},
          {"why": "its stairs", "ids": [64630, 64631]}],
 "calls": []}
```

An entry has `ids`, `polygon` or `materials` (`*` is any text), `z` if wanted, and all that it has must hold. A cut leaves those
triangles. A deletion leaves a merged piece whole when any triangle of it must stay, and other objects when their middle lies in the
outline. `set` still changes what is kept. The `area` of `cut` takes `keep` too.

**First with `dry_run: true`**: it lists what would disappear, by material and by model, with the place and the object numbers, and what
each `keep` saves; "saved NOTHING" is mostly a mistake in the entry. `list`: a new .json file that gets everything, per object. To
judge only the clearing, a build file with just `format` and `name` will do.

The arguments are those of the tools `cut` and `edit`; `cut` always deletes here. `exact` divides triangles on the outline. Give
these files only with the first build: the numbers are those of the project as it was.

## Files of the map

Signals (`signals.json`), parking places (`parking.json`) and other JSON files that lie loose in the map belong to the map as a
whole, so a build file does not have them. They have a history of their own and come in with the build:

1. `project` with `do: "read_files"` and `path`: an empty folder. It gets the files as they are now, saved or not.
2. Change them there.
3. `project` with `do: "build"` and `map_files`: that folder. Files that differ are in the same change, so one undo takes back both.
   Without a build: `do: "write_files"`, `path`, `why`.

When others changed the same file since step 1, it is refused: begin again. Undo works per file: when two builds changed `signals.json`,
undo the last one first. A file left out of the folder stays as it is.

Do not write in the `level/` folder of a project that is open: it is as old as the last save. What another program writes there
all the same becomes a change by "outside".

## Building it again

The same `name` again takes the place of the earlier version, in one change that `history` can undo: only what differs is
changed. This goes per group: groups that are not in the file stay as they are. What somebody changed since the earlier build
stays too and is listed, unless `replace` is `true`. What somebody deleted comes back.

To leave out of a new file what others did inside the area, `history` with `since`, `polygon`, `not_why: "build of <name>"` and
`file` writes what they added, changed and deleted since a change number, with the cells of 0.5 m where triangles differ.
