# From the map to a BeamNG level

Turns the map of the Groningen map editor into a level for [BeamNG.drive](https://www.beamng.com). The map does not have to know anything about the
limits of the game: whoever builds it uses as many materials, objects and triangles as the city needs, and this program makes it fit.

```sh
uv run --with-requirements requirements.txt python install.py       # the normal way: builds, checks and installs, with the game closed
#   --build  only makes and checks build/groningen; --ready installs that; --back puts back the version that was installed before
scripts/log.sh                                       # after playing: what the game complained about, and how fast it was

cargo build --release                                # the program by itself
target/release/transformer level <out>               # writes the level; what did not change since the last time is kept
target/release/transformer check <level>             # files, limits, and whether cars hit the same as in the map
target/release/transformer hidden <level> [<list.json> [<map>]]                       # places where a car hits something that nobody sees, and which model does it
target/release/transformer ride <level> <map> <list.json>    # bumps in both wheel tracks of every lane, in the map and in the level, so that you see which of the two made them (20 s, not part of install.py)
target/release/transformer view <level> a.png <x,y,z> <x,y,z> [near|far|solid]     # draws what the game would load there
target/release/transformer cost <level> <x,y,z> <x,y,z>                             # objects, draws and triangles of one frame there, shadows too
LEVEL=<level> cargo test --release                   # the tests, with a drive through that level in a copy of the engine's behaviour
```

`install.py` was only used on Linux, with BeamNG from Steam as a Flatpak; its first lines say how to give it other folders. It takes up to 24 GB of memory, and the level some 10 GB on the disk.
The program itself runs on every system that Rust does.

It reads the **published** tiles in `~/.local/share/groningen-map-editor` (`map/tiles.json` and `blobs`) and never writes there. Work that is not published yet is not in the level.

## The names of the map

Since the format `groningen-tile-2` (31 Dec 2026) the map says nothing about BeamNG: it has a `road` with `lanes_left`, not a `DecalRoad`. `names.rs` turns that into what the game calls it, and adds what
only the game wants to know (`autoLanes`, sky pictures, how water ripples, the text of `info.json`). All that is in one place there.

- A kind or field that `names.rs` does not know stops the build and says which tile it is in. When the map gets a new one (`docs/server.md` of the editor describes the format), add it here.
- What the map no longer says is recognised: a **tree** by its five levels of detail that all have leaves, around a trunk for cars (`is_tree` in `store.rs`); a **traffic light** by a material with
  `color_by_object` and no picture of its own. A model with a `glow_by_object` material and no `night_glow` stays dark.
- Starting locations are the `start` objects of the map. Their titles come from `data/spawn_points.json` and their pictures from `data/spawns`, the first one there is the default; one without a title is called by its name.
- `groningen-tile-3` has `signal` objects beside the traffic lights, and roads that name them. The game takes the same from `signals.json`, so they are left out here.
- Tiles in `groningen-tile-1` are still read. That is needed: when the server only translated a tile, the editor takes over the new number without getting the new list. The program then reads the old
  list, which the editor kept in `map/before-<number>`, and only when it is exactly one version older for every translation in between. When it is gone, the build says so; *Config -> Tiles -> Refresh all* in the editor gets the lists.

## The limits, and the way around each

| BeamNG | The city | What happens here |
|---|---|---|
| 8,192 places for materials: one per material per loaded model | over 20,000 | the level file holds almost nothing; a script loads squares of 256 m around the camera, at most 6,000 places, nearest first |
| 4 GB of corners and 1 GB of indices | more | the same: at most 55 million triangles in full detail |
| what is not loaded is not visible | a view over the whole city | every square has a second model with one picture, *baked* from all sides out of the full one; 16 squares together have a coarse one. They swap without a hole: the old view goes only when the new one is complete |
| cars fall through what is not loaded, and loading collision freezes the game | 133 km² | all collision is in the level file as models of 512 m, which the script deletes when the game has built its collision from them. The engine keeps it |
| collision of the drawn models is needlessly heavy | 44 million triangles | flat ground with fewer triangles, 42 million; ground stays within 8 mm to 2 cm, checked on a grid over the whole city |
| COLLADA is converted while driving, 25 to 150 ms per model | 9,600 models | the game's own compiled format, `.cdae`, written directly |
| a model that repeats is expensive the first time and nearly free after that | 2,300 models, some 150,000 copies | one copy of each that is used within 2.5 km (`KEEP` in `level.rs`) stays loaded, deep under the ground: at most some 2,000 places for materials |
| every loaded object costs time in every frame, drawn or not; its own cities have about 20,000 | 150,000 | small things are loaded no further than they are drawn, and removed before anything new is loaded; trees stand in the squares, and beyond those all trees of a square are one model of boards |
| any change makes the game write its list of all objects anew, some milliseconds | squares come and go while driving | unless something close by is missing, changes come in bursts with 0.15 s between them |
| the sun's shadows draw the city four times more | | shadows to 400 m, and simpler levels from 110 and 250 m |
| every body of water is work in every frame, also when it is far away | 1,765, BeamNG's own levels have 3 to 6 | loaded within 960 m, as far as the far corner of a near square; the views from afar have the water in them |
| the hidden shape for cars of some models is larger than the model | containers, sheds, benches, trunks | cars then hit what is seen inside that shape (`solid::tight`) |
| the map of the game looks at the whole city at once | | the coarse views are always loaded, and loading rests while the map is open |
| pictures only with sides that are powers of two from 16 pixels | any size, and .jpg too | written as .dds in a size that fits, by what the materials use them for |
| objects and groups with the same name: the second one is refused | names repeat between tiles | everything gets a name of its own |
| lights on objects that are loaded later stay dark at night | lamps, windows, signs | the script switches them with the game's own night |
| missions and other scripts rebuild the collision, and then the map is gone | | the script feels for the ground now and then, and loads it again |

## Where things are

- `names.rs` gives everything the names of the game
- `store.rs` reads the map. Equal materials get one name, made of what they look like, so a change in one tile leaves the others alone
- `split.rs` divides it into squares, repeated models and what has to be in the level file (lights, water, roads, parking places)
- `near.rs`, `far.rs` + `seen.rs`, `trees.rs`, `solid.rs`: the full view, the baked view from afar, trees from afar, and what cars hit
- `build.rs` runs these per square and remembers each by the contents that went into it, in `<out>.state`
- `level.rs` writes the level; `stream.lua` and `mainLevel.lua` are the scripts in the game
- `cdae.rs` the compiled models; `scripts/compare_cdae.py` compares them with those that the game wrote itself: run it after an update of the game
- `hidden.rs`: looks for invisible obstacles in the finished files only, so that it does not repeat a mistake in how the map is read
- `check.rs`, `view.rs`, `render.rs`: look at the finished level as the game would; `game.rs`, `engine.lua`: the script driving through it at up to 250 km/h
- `install.py` does all steps, on a snapshot of the list of tiles: others go on publishing while it works. `scripts/clear_bays.py` keeps parking places out of the way of the traffic,
  `scripts/walk_lights.py` puts in the lights for walkers and cyclists, `scripts/check.py` looks at the files. `build/` has the level, what is remembered of it, and the version before

## In the game

- `settings/groningen_stream.json` in the user folder of the game may hold `{"detail": 0.6}` for a slower computer (0.3 to 1.25; it takes effect when the level is loaded).
- What the script does is in `beamng.log` with `map_stream`; `scripts/log.sh` shows it. Every 10 s of driving it writes a line "speed at": frames a second, time per frame with and without loading,
  milliseconds of the processor and the graphics card, objects, and free memory on the card. The larger of the two times is what to work on.
- `MOST` and `REFINE` in `stream.lua` are repeated in `view.rs`, which imitates the script: change both.
- A full rebuild takes 50 to 90 s and 17 GB of memory at most; after a change in a few tiles it takes seconds, and the checks 20 s. A change in the code of this program rebuilds everything.
- The rotation of an object, in the tiles as in level files, goes axis by axis: the first three numbers say where its x axis points. A turn to the left stays one (`store.rs`, tested).
- Materials that need a rule here (`level.rs`): a see-through texture must also be given as `opacityMap`, the game does not take it from the colour map; signs get a roughness of at least 0.8 and no reflections (`matt`), or low sun makes them white; glass with `PreMulAlpha` gets its colour times its opacity (`thin`), or it looks like a white wall.
