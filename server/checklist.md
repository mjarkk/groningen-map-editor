# Checklist before you publish a tile

Common pitfalls, all of them made in this map before. What you publish becomes the version that everybody gets.

How to use it:

1. Go through the categories and pick those that fit what you changed. *Always* goes for everyone.
2. Ask of every point in them: could this be in my work? Then check it in the map, with the tools. Do not answer from memory.
3. Repair what is wrong, and look again. Tell your person what you leave as it is, and what you could not check.

`check` finds many of these, but not all: no findings does not mean that all is good.

## Always

- [ ] **You looked at the result after your last change**, not only before it, and at every place that you changed.
- [ ] **You looked from eye height**, 1.2 to 3 m above the ground, from two opposite sides. Ledges, cracks, floating pieces and sky under an edge do not show from above.
- [ ] **You looked at what is around it.** A cut or a new surface can damage the neighbour: `check` the area, with `since` for your own changes.
- [ ] **The same fault is not elsewhere in the tile.** What is wrong once is often wrong in the whole street: search for it, and repair it in one go.
- [ ] **It is like reality.** Compare with an aerial photo, the BGT or a street photo. What looks like a mistake can be right: some traffic islands really are solid white.
- [ ] **What you guessed, you call a guess**, in your report and in the note: windows, materials, heights.

## Ground, streets and paving

*When you made, cut, moved or replaced ground.*

- [ ] **No bare backdrop.** Where a blurry surface shows (`grn_grn_ring_far_land`, `grn_grn_ring_land`), ground is missing. Look along kerbs, behind houses, at the edges of the tile
      and under trees: from above, crowns hide holes.
- [ ] **No slits between surfaces.** `heights` across the joint with a `step` of 0.1 shows a narrow drop. Slits of 10 cm along straight lines come from ground that was made in pieces.
- [ ] **No ledges or upright edges** where two pieces of your own ground meet. Their heights must be the same at the joint.
- [ ] **No steps in a road.** More than about 3 cm across a lane is felt in a car. A raised table needs ramps; a kerb is about 12 cm.
- [ ] **No two surfaces at the same height.** They flicker, or show teeth along the edge. Take the old surface away where the new one lies.
- [ ] **Outlines are smooth.** Edges that follow a grid look like a saw from the driver's seat.

## Can a car drive on it

*When you made or cut ground, or placed something near a road.*

- [ ] **Everything that is drawn as ground is solid.** A car once fell through paving that was only drawn, because the solid backdrop under it had been cut away.
      Compare a picture with one in `mode: "collision"`: ground that is missing there is not solid.
- [ ] **Nothing solid that one does not see**, on or above a road.
- [ ] **Nothing stands in a lane**: no lamp, tree, sign, hedge or loose slab on a carriageway, a cycle path or a parking place, unless it is so in reality.
- [ ] **The lines that traffic follows still lie on the road** after you changed it, and `check` finds no holes, bumps or obstacles in them.

## Trees and plants

*When you placed or moved plants, or changed the ground below them.*

- [ ] **The trunk stands in grass, soil or a tree pit**, not on asphalt, on a path or in water.
- [ ] **It is not in a building**, and the crown does not go through walls or a glass roof.
- [ ] **It stands on the ground.** Do not trust a height that was measured from above a tree: that is the crown. Use `heights` with a `z` close to the ground.
- [ ] **It is still there in reality.** Older data has trees that were felled: look at the newest aerial photo.

## Buildings

*When you made, changed or cut a building.*

- [ ] **It exists**, and is no courtyard, car park or demolished house. Compare its outline and height with BAG and AHN.
- [ ] **It is closed**: no missing walls, no gap between two houses, no roof that hangs loose.
- [ ] **Nothing floats** above a roof or beside a wall: chimneys, boxes and details that stayed behind when something under them was changed.
- [ ] **No plain boxes and blank walls** where the real building has windows and doors.
- [ ] **No planes in the same place.** A slab in the same plane as a roof flickers.

## Water

*When you made or changed a ditch, pond or canal, or the ground beside it.*

- [ ] **The bank is closed all round**, from the grass down to below the water, and there is a bed under it.
- [ ] **The water reaches the bank** and does not stick out through it or float above it.
- [ ] **It goes on where it should**: no wall of earth across a ditch, and the same level on both sides of a joint.
- [ ] **Old painted water and old beds are gone** where you made new ones.

## Lamps, lines and parking places

*When you placed, moved or removed them, or changed the road below them.*

- [ ] **A lamp took its light along.** They are two objects: look with `show: ["lights"]`.
- [ ] **Lines lie on the road**, do not float or sink into it, and are where the aerial photo has them.
- [ ] **A traffic light has its `signal` object**, with a stop point on the stop line, and `check` finds nothing between it and its road.
- [ ] **Parking places fit the ground that you changed.** Their entries are in `parking.json`: look with `show: ["roads"]`.

## Borders with other tiles

*When you changed anything within some metres of a border.*

- [ ] **Ground, water and lines meet those of the neighbour**, in place and in height: `heights` along a line across the border.
- [ ] **What crosses the border is right on both sides.** If the neighbour is not yours, leave feedback there instead of building over it.
- [ ] **Two tiles that need each other go out together.**

## Weight

*When you made models or textures.*

- [ ] **No more triangles than one can see.** A flat surface needs only its outline, not a grid. Compare the numbers of `shapes` with those of its neighbours.
- [ ] **Copies of one model** instead of many that are alike, and materials that exist already.

## The moment of publishing

- [ ] **Your person said that you may publish**, for this tile or in general.
- [ ] **Nobody has unfinished work in the tile.** Publishing sends all that was changed in it, also by other agents. See who with `history`, and ask them.
- [ ] **Nothing of your own is half done**: no tests, no leftovers, no old version beside the new one.
- [ ] **The `rules` are kept**: no cars, no labels for small places, nothing that is not there in reality.
- [ ] **The note says what is new**, and names the sources of the data that you used.
- [ ] **Afterwards: resolve the feedback** that this repaired, with a note. What you found but did not repair becomes new feedback.
