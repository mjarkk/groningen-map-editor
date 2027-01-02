# Signs

A sign has two parts. Its **design** says what such a sign looks like and what differs from one to the next: the name of a street, which way an arrow points. All designs are one
list on the server. The **sign** itself is an object in a tile, that names its design and has its own values. So a better design shows at once on every sign that was made with it,
and no tile changes for it.

`shared/src/signs/` is all of this in code: `mod.rs` the design and what may be in it, `draw.rs` what it becomes, `starters/` the designs that a server begins with. Every
editor draws signs itself, with the same `draw`. Designs are made in the editor only, by agents with the MCP tool `signs`, which also draws one that is not saved yet; the
web page has nothing about signs. [server.md](server.md) says how the list is kept.

## A sign in a tile

An object of the kind `sign`:

```
{"kind": "sign", "pos": [12.5, -40.2, 1.02], "fields": {"design": "direction-cycle", "values": {"place": "Haren", "distance": "6", "to": "left"}}}
```

| Field | |
|---|---|
| `design` | Name of the design: 1 to 48 small letters, digits and `-` |
| `values` | At most 16 numbers and texts of up to 120 characters, by the names of the inputs of the design |
| `posts` | `design`, as when it is left out: the posts of the design. `none`: no posts, because it hangs on something |
| `height` | Metres from the ground to the lower edge of the sheet. Goes before the height in the design |

- The y axis of the object points to who reads the front.
- With posts, `pos` is on the ground, in the middle between them. Without, it is the middle of the back of the sheet; but when there is a `height`, it is the ground below that again.
- A value that the design does not have is left out. One that is missing or does not fit gives the default of its input: nothing refuses a tile because a design changed. A
  design that is not there or cannot be read is for each program to handle.

## A design

```json
{
  "title": "Direction for cars",
  "about": "Ends in a point on the side that it points to.",
  "group": "Directions",
  "size": [1000, 200],
  "grow": 1400,
  "depth": 24,
  "sheet": {"shape": "pointer", "tip": 100, "radius": 12},
  "color": "#005b8c",
  "back": "same",
  "mirrored_by": "to",
  "posts": {"count": 1, "height": 2200, "width": 60, "color": "#8f8f8c"},
  "inputs": [
    {"name": "place", "title": "Place", "takes": {"kind": "text", "default": "Centrum"}},
    {"name": "to", "title": "Points to the", "takes": {"kind": "side", "default": "right"}},
    {"name": "kind", "title": "Symbol", "takes": {"kind": "choice", "default": "none", "options": ["none", "parking"]}}
  ],
  "layers": [
    {"area": [10, 10, 980, 180], "hold": "both", "color": "#ffffff", "draw": {"kind": "shape", "shape": {"shape": "pointer", "tip": 94, "radius": 6}, "line": 10}},
    {"area": [45, 0, 740, 200], "hold": "both", "color": "#ffffff", "draw": {"kind": "text", "text": "{place}", "height": 80, "align": "left"}},
    {"area": [800, 50, 100, 100], "hold": "right", "when": {"input": "kind", "is": ["parking"]}, "color": "#ffffff", "draw": {"kind": "text", "text": "P", "height": 90, "font": "bold"}}
  ]
}
```

**All sizes are millimetres. In a design x goes right and y goes down, from the top left corner of the sheet.** Turns are degrees clockwise as the reader sees them: 0 is up, 90 is
right. A colour is `#rrggbb` in small letters. Unknown fields are refused. What is marked with `?` may be left out.

| Field | |
|---|---|
| `title` | For people, up to 80 characters. The name that signs use is not in the design |
| `about`? | Up to 1000 characters |
| `group`? | The heading that it is listed under |
| `size` | Width and height of the sheet, each 20 to 20,000 |
| `grow`? | So much wider the sheet becomes at most, see below. 0 when left out |
| `depth`? | Thickness of the sheet, 1 to 500. 3 when left out. From 10 on, a sheet with a plain back has folded edges and rails |
| `sheet` | Its outline: a shape in a box of `size` |
| `color` | Of its front |
| `back`? | `plain`, bare metal, as when it is left out; or `same` |
| `mirrored_by`? | Name of an input that takes a side |
| `posts`? | `count` 1 (in the middle) or 2 (near the sides), `height` from the ground to the lower edge of the sheet, `width` of a post, `color`. They stand behind the sheet; with `back: same` they would hide what that shows, so there the sheet stands on top of them. Without `posts`, the sign hangs on something |
| `inputs`? | At most 16 |
| `layers` | At most 64. Each lies over those before it, and nothing shows outside the sheet |

As JSON a design has at most 64 KB.

### Inputs

`name` is 1 to 32 small letters, digits and `_`; `title`? is for people. `takes` is one of:

| `kind` | Value | |
|---|---|---|
| `text` | Text | `default` |
| `choice` | One of the `options` | `default`, and at most 32 `options` |
| `turn` | Number, degrees | `default` |
| `side` | `left` or `right` | `default` |

A number for a `text` or a `choice` is read as it is written: 30 is `"30"`.

### Layers

| Field | |
|---|---|
| `area` | Left, top, width and height of its box, in a sheet that did not grow |
| `hold`? | What the box does when the sheet grows: stay at the `left` (when left out), the `middle` or the `right`, or `both` to grow along |
| `when`? | `{"input", "is": [..]}`: it is only there when that choice or side is one of these |
| `color` | |
| `draw` | One of the four below |

- `{"kind": "shape", "shape": {..}, "line"?}` fills the box with a shape. With `line`, only a line of that width along the inside of its edge.
- `{"kind": "text", "text", "height", "font"?, "align"?}` is one line of text; `{name}` in it is the value of that input. `height` is that of a capital letter, and a capital stands in
  the middle of the height of the box: tails as of g hang below. `font` is `regular` or `bold`, `align` is `left`, `middle` (when left out) or `right`. What one layer shows ends after
  120 characters.
- `{"kind": "arrow", "turn"?, "shaft"?}` is an arrow in the middle of the box, no longer than the smaller side of it, so that it fits in every direction. `shaft` is the width
  of the shaft as a part of its length, 0.02 to 0.6; 0.16 when left out.
- `{"kind": "path", "view": [width, height], "d", "turn"?}` draws the `d` of an SVG path, filled by the rule `evenodd`. `view` is the area that it was drawn in, from 0, 0; that is
  made as large as fits in the box without other proportions, in the middle of it, and then turned. All commands of SVG are known. Parts that overlap make a hole, so join them
  first or use two layers. Refused are more than 16 KB, numbers above a million, curves that need more than 8000 points, and lines that cross each other more than 2000 times.

`turn` is a number from -360 to 360 or the name of an input that takes a turn.

### Shapes

They fill their box. With a `radius` the corners are round; that is cut off them, so a triangle with round corners does not reach its box any more. A radius that does not fit becomes
as large as fits.

| `shape` | |
|---|---|
| `rect` | `radius`? |
| `ellipse` | |
| `triangle` | `radius`?, `down`?: with its point at the bottom when `true` |
| `diamond` | `radius`?. Stands on a corner |
| `octagon` | All sides are equally long when the box is a square |
| `pointer` | `tip`, `radius`?. A rectangle that ends in a point on the right, which begins `tip` before the end |

## Growing

When the text of a layer with `hold: both` is wider than its box, the sheet becomes wider by what is missing, at most by `grow`. The layer that misses most decides, on either side of
the sign. The height stays, and so does the point of a `pointer`. What does not fit then is made narrower, and so is every other text that is too wide for its box.

## Left and right

Draw a design with a `mirrored_by` as it is for `right`. For `left` are mirrored: the sheet, the places of all layers, the shapes in them, `align`, and arrows with a fixed `turn`. Texts
and paths are not, so they can be read; an arrow whose `turn` is an input points where that says.

With `back: same` the back shows what the front does, but what points somewhere points at the same place in the city. For who stands behind the sign:

- every input that takes a side has the other side, also for `when`, and every input that takes a turn has the opposite turn;
- the outline is that of the front seen from behind, and shapes and arrows with a fixed `turn` are mirrored too;
- the places of the layers and `align` are mirrored when the design has a `mirrored_by`, or when a `pointer` is in it. In all other designs they are as on the front, so that an arrow
  before a name stays before it.

## What is drawn

`draw` gives flat areas, `Drawn`:

```
{"size": [1000, 200], "sheet": [[x, y], ..], "front": [{"color": "#005b8c", "areas": [{"outer": [[x, y], ..], "holes"?: [[[x, y], ..], ..]}, ..]}, ..], "back": [..]}
```

- **Here points are millimetres from the middle of the sheet, x to the right and y up**, as one sees them who looks at that side. So a point of the back at x is at -x of the front.
- `size` is that after growing, and `sheet` the outline, seen from the front.
- `front` begins with the sheet itself; then comes each layer that is there, over what came before. `back` is the same for the other side, and empty when that is plain.
- `outer` goes counterclockwise and `holes` go clockwise. The last point is not the first again. Areas of one layer do not overlap and no line crosses another, so that any program can
  cut them in triangles. A hole may touch a line in one point.
- All numbers are rounded to 0.01. The same design and values give the same on every computer: areas are joined and clipped in whole numbers, and sines come from the program itself.
- A curve is off by at most 0.2 mm, or 1/1500 of the size of its shape and 1/250 of the height of its letters when that is more. A street name has some hundred triangles.
- A side has at most 2000 letters; a text layer that goes over it is not drawn.

Letters are [Overpass](https://github.com/RedHatOfficial/Overpass), under the SIL Open Font License (`shared/src/signs/font/OFL.txt`). It was made after Highway Gothic, as the letters of Dutch traffic
signs (ANWB-Ee and ANWB-Uu) once were; those themselves are not free. In the program it is without what signs do not need: it has Latin letters with all accents of western and
central Europe. Another character shows as a box.

## What a program adds

The editor makes more than the sheet from close by, all of it from the sheet and the posts, so a design says nothing about it: folded edges, one or two rails behind the sheet, clamps with
bolts around each post, and a cap on it. With `back: same` the sheet stands in a holder that covers at most 5 mm of its lower edge: keep a margin of 6 mm there. Do not draw bolts or posts in a
design.

## The designs that a server begins with

Everything about these can be changed on the server, and a program that is newer does not change them there.

What is known:

- Sizes of traffic signs: NEN 3381, as given in the *Handboek Verkeersborden* of Rijkswaterstaat (1994). Type I, for roads up to 50 km/h: round 600, triangle 700 along a side, square
  600, rectangle 400 x 600, octagon 700. Smaller ones, type 0 (round and square 400), are common on cycle paths: make a second design for those.
- What the traffic signs look like: the same book. Their symbols, borders and proportions are those of the drawings at Wikimedia Commons, `Nederlands verkeersbord <code>.svg`, which are
  in the public domain: A1, B1, B3 to B7, C1 to C3, D1, D2, E1, E2, E4, G7, G11, G12a, H1, L2, L3b and L8. Take these for a new one as well, as a `path` with the `viewBox` as its `view`.
- Colours: `#0e518d` blue, `#c1121c` red, `#f0ca00` yellow, `#f7fbf5` white and `#2a2d2f` black, as in those drawings. Use the same, so that signs beside each other match.
- Posts: 2.20 m below the sheet within a town, from a table of a supplier of signs. 1.20 m is enough on a traffic island.
- Street names: 150 high with capitals of about 60, blue with a white line along the edge, from the rules that the city of Amersfoort has for its signs.
- Place names (H1): 340 high with capitals of 140, at least 940 wide.

What could not be confirmed:

- What Groningen asks for its street name signs: letters, size, colour and border. Compare them with photos.
- The sizes of direction signs for cars and for cyclists, and of the plate at a bus stop. Those in the designs are estimates, and the plate is not that of a real company.
- The size of a sign for a zone: 530 x 670 is what Amersfoort names beside others.
- The exact colours. Reflecting foil looks lighter than paint.
- The thickness of the sheets: 20 mm for a folded edge.
