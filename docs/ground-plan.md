# Ground from a plan

**A design, not built yet.** Today the ground is loose triangles that agents make with scripts of their own. Here they say what lies where, in a *plan*, and the editor makes
the ground from it. Slits, overlaps and open banks then cannot be made, instead of being searched for afterwards.

## What it rests on

The BGT, the detailed map of the government, divides the land into surfaces that share their edges. Measured on 2026-12-31 in three tiles, on ground level:

| | 16980-10644, homes | 16981-10640, dense | 16984-10641, ring road |
|---|---|---|---|
| Surfaces | 2811 | 4176 | 838 |
| Overlap | 0 m² | 10 m² | 90 m² |
| Not covered | 589 m² (0.11%) | 1040 m² (0.19%) | 1558 m² (0.29%) |
| of which walls and hedges, a layer of their own | 557 m² | 1038 m² | 520 m² |
| Corners, and after simplifying to 5 cm | 241,000 → 48,000 | 239,000 → 72,000 | 106,000 → 22,000 |
| New gaps by simplifying shared edges together | under 0.1 m² | under 0.1 m² | under 0.1 m² |
| Edges that do not meet exactly | 9 m | 2 m | 1 m |
| On other levels, such as viaducts | 216 m² | 2446 m² | 35,572 m² |

Heights come from the AHN, the height map of the country, with a value every 0.5 m.

- It has no value under buildings and on water: 27 to 53% of a tile. On carriageways 3 to 6% is missing. That is filled from what lies around it.
- As it is, it is too rough to drive on: half of all steps over 0.5 m are more than 1.4 cm. Smoothed that is 0.4 cm or less, and 95% is under 1.4 cm in the two tiles with
  homes, 3.4 cm at the ring road.
- Smoothing is not enough everywhere: 1 in 1000 steps is still 7 to 26 cm. Where a road does that, the editor says so, and an agent decides.

## The plan

One per tile. Everything within the border of the tile is in exactly one surface.

```json
{
  "format": "ground-1",
  "sources": {"bgt": "2026-12-31", "ahn": "dtm_05m"},
  "points": [[25161, 10340]],
  "surfaces": [
    {"id": 812, "kind": "footway", "paving": "tiles", "rings": [[0, 1, 2, 3]], "from": "bgt"},
    {"id": 813, "kind": "yard", "paving": "red_clinkers", "rings": [[3, 2, 9, 8]], "from": "bgt", "guess": ["paving"]}
  ],
  "terrain": {"step": 2, "heights": []},
  "heights": [{"polygon": [], "level": 1.0, "blend": 2, "why": "school yard is level"}]
}
```

- **points**: whole centimetres from the origin of the tile. Surfaces name points by number, so that neighbours do not have equal edges but the *same* edge.
- **kind** says how it behaves: `carriageway`, `cycle_path`, `footway`, `parking`, `yard`, `verge`, `planting`, `water`, `bank`, `building`, `made`.
- **paving** says how it looks. The BGT often knows it (`asfalt`, `tegels`, `gebakken klinkers`), but for yards it only says that they are yards.
- **guess**: what the data did not say. It goes when somebody has looked and set it, so everybody can find what is still a guess.
- **from**: `bgt`, or `hand` after a change. When the BGT is fetched again, what was changed by hand stays.
- **terrain**: smoothed heights in centimetres, on a grid of 2 m. **heights** are corrections on it, each with a reason.

Below a building the ground goes on, so a wall that stands a little wrong shows no hole.

`made` is the way out: there the editor lays nothing, and an ordinary model is the ground. Viaducts, quays and special squares use it at first.

## What the editor makes of it

- **Height** = terrain + corrections + what the kind lies higher: a footway 10 cm, a carriageway 0.
- **Kerbs** stand wherever two surfaces beside each other differ in height. A drive or a crossing lowers the edge it touches.
- **Mesh**: every shared edge gets its points once, and both sides use them. Inside a surface there are more points only where the terrain needs them, to about 1 cm.
- **Water** has one level per connected piece. Bank, bed and water surface come from its outline.
- **Collision** is that same mesh: what is drawn is solid.
- **What stands on it** (trees, lamps, parking places) keeps its height above the ground, and moves along when the ground does.

The result goes into the tile as ordinary models, beside the plan. So nobody needs to compute anything to look at the map, and an editor that does not know plans shows the tile
all the same. The models are the editor's: `cut` and `edit` refuse them and point to the plan.

## Borders

The height along a border is a profile with a point per metre, computed from the AHN alone, so both sides find the same without knowing each other.

- A neighbour with a plan: the profile of who published last counts. Who changes it must have claimed both tiles.
- A neighbour with ground from before: the profile follows its ground.
- When the neighbour changes afterwards, the editor makes the edge again at the next claim. No strip that was made to fit can go stale.
- Both sides go down 0.5 m at the border. A difference then shows as a kerb, never as sky.

## The tool `ground`

| `do` | |
|---|---|
| `start` | gets BGT and AHN for a claimed tile and makes the plan. Lists what is a guess and what needs a decision |
| `paint` | gives an outline a kind and paving. What lies there gives way, edges within 10 cm snap, and scraps go to a neighbour |
| `edge` | moves an edge, or makes a surface wider or narrower by some metres |
| `set` | changes kind, paving or height of surfaces, by number or by filter |
| `height` | makes an area level, sloped, or as high as another surface |
| `list` | surfaces by place, kind, or `guess` |

There is no operation that makes a hole or an overlap: whatever is painted, the rest gives way. `look` gets a layer `plan`, with the outlines and numbers of surfaces.

## Checks at publishing

These come first, for they also help tiles without a plan. `publish` runs them on what changed, and answers with places, not only numbers.

| Refused | Mentioned |
|---|---|
| nothing solid under what is drawn as ground | steps of more than 3 cm in a lane |
| holes and slits through which one sees the sky | things that float or sink |
| lamps, trees and the like in a lane | two surfaces at the same height |
| a border that does not meet the neighbour's | paving that is still a guess |

A refusal can be overruled per place with a reason, which goes into the note. A check that is wrong too often moves to the right column.

## In the tile

The manifest gets a field `plans`: name -> `{"format", "blob", "size", "zstd"?}`. An editor that does not know the format of a plan shows the tile, keeps the plan as it is, and
refuses to claim or publish the tile until it is updated: otherwise models and plan would differ. A plan comes from other people, so it is checked as strictly as the rest of a tile:
sizes, numbers, known kinds, and that the surfaces cover the tile once.

## Order

1. The checks at publishing, and the field `plans` in the format.
2. `start` and the mesh, for a tile on one level. Try it on a copy of the map with 16980-10644: homes, almost nothing on other levels, and with open faults in its ground.
3. `paint`, `edge`, `set`, `height`, and the borders with ground from before.
4. Markings and parking rows along edges of the plan.
5. Roads on other levels, so that `made` is needed less.

After step 3 the trial decides. The same agent task, done the old way and with a plan, is compared on: faults that the checks find, metres of slit, tool calls and time, and
triangles. When the plan is not clearly better, it stops there.

## Open

- **Paving of yards.** The BGT does not know it, and it is much of what one sees. The colour of the aerial photo gives a guess; an agent has to look.
- **Old ground.** In tiles from before, ground and buildings are sometimes one model. Taking the ground out is the riskiest part of moving a tile over.
- **Kerb heights.** 10 cm is an assumption. A place that differs needs a correction by hand.
- **The BGT can be out of date.** `paint` repairs that, but somebody has to notice.
