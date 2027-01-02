//! Turns a design and the values of one sign into coloured areas. The editor makes models and pictures of them. The same goes in, the same comes
//! out, on every computer.

use serde::{Deserialize, Serialize};

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay::{IntOverlayOptions, Overlay, ShapeType};
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::i_float::int::point::IntPoint;

use super::letters::{self, Line};
use super::outline::{self, Contour, Point, add, scale};
use super::{Align, Color, Design, Draw, Given, Hold, LONGEST_VALUE, Layer, Piece, Shape, Side, Takes, Turn, Values, is_text, path, pieces};

/// Of a millimetre. Areas are joined and clipped in whole numbers of it.
const STEPS: f64 = 100.0;
/// Curves are at most so many millimetres off, or that part of the thing they belong to, when that is more.
const OFF: f64 = 0.2;
const OFF_LETTERS: f64 = 1.0 / 250.0;
const OFF_SHAPES: f64 = 1.0 / 1500.0;
/// On one side of a sign. What comes after is not drawn: nobody can read it, and it would be points without end.
const MOST_LETTERS: usize = 2000;

/// A sign, ready to be drawn. Points are millimetres from the middle of the sheet, x to the right and y **up**, as one sees them who looks at that side.
/// Rounded to 0.01.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Drawn {
    /// Width and height of the sheet, after it grew.
    pub size: [f64; 2],
    /// The outline of the sheet as seen from the front, counterclockwise.
    pub sheet: Vec<[f64; 2]>,
    /// First the sheet itself, and then each layer over what came before it.
    pub front: Vec<Paint>,
    /// The same for who stands behind it. Empty when the back is plain.
    pub back: Vec<Paint>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paint {
    pub color: Color,
    /// They do not overlap.
    pub areas: Vec<Area>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Area {
    /// Counterclockwise. The last point is not the first one again.
    pub outer: Vec<[f64; 2]>,
    /// Clockwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<Vec<[f64; 2]>>,
}

/// `design` must have passed [`Design::check`]. Values that the design does not know are left out, and for those that are missing or do not fit it takes the
/// default: there is always something to draw. A number for a text or a choice is read as it is written, so `30` is the option `"30"`.
pub fn draw(design: &Design, values: &Values) -> Drawn {
    let front = Face::new(design, values, false);
    let back = (design.back == super::Back::Same).then(|| Face::new(design, values, true));
    // Both sides belong to one sheet, also when they have other texts.
    let grown = back.iter().map(Face::excess).fold(front.excess(), f64::max);
    let size = [design.size[0] + grown, design.size[1]];
    let (sheet, paints) = front.draw(size);
    Drawn { size: size.map(rounded), sheet, front: paints, back: back.map_or(vec![], |b| b.draw(size).1) }
}

/// Whether the `d` of a path can be drawn.
pub fn check_path(d: &str) -> Result<(), String> {
    path::check(d)
}

fn rounded(v: f64) -> f64 {
    (v * STEPS).round() / STEPS
}

/// What a sign has for an input.
enum Value {
    Text(String),
    Turn(f64),
    Side(Side),
}

fn value(takes: &Takes, given: Option<&Given>) -> Value {
    let text = || match given? {
        Given::Text(t) => Some(t.clone()),
        Given::Number(n) => Some(n.to_string()),
    };
    match takes {
        Takes::Text { default } => Value::Text(text().filter(|t| is_text(t, LONGEST_VALUE)).unwrap_or_else(|| default.clone())),
        Takes::Choice { default, options } => Value::Text(text().filter(|t| options.contains(t)).unwrap_or_else(|| default.clone())),
        Takes::Turn { default } => Value::Turn(match given {
            Some(Given::Number(n)) if n.is_finite() => *n,
            _ => *default,
        }),
        Takes::Side { default } => Value::Side(match given {
            Some(Given::Text(t)) if t == "left" => Side::Left,
            Some(Given::Text(t)) if t == "right" => Side::Right,
            _ => *default,
        }),
    }
}

/// One side of a sign.
struct Face<'a> {
    design: &'a Design,
    values: Vec<(&'a str, Value)>,
    /// What points to the right in the design points to the left here.
    mirrored: bool,
    /// The layers lie mirrored too.
    places_mirrored: bool,
    /// Those that are there, with their text.
    layers: Vec<(&'a Layer, Option<Line>)>,
}

impl<'a> Face<'a> {
    fn new(design: &'a Design, values: &Values, back: bool) -> Self {
        let resolve = |takes: &Takes, name: &str| match value(takes, values.get(name)) {
            // For who stands behind it, left is right.
            Value::Side(Side::Left) if back => Value::Side(Side::Right),
            Value::Side(Side::Right) if back => Value::Side(Side::Left),
            Value::Turn(t) if back => Value::Turn(-t),
            other => other,
        };
        let values = design.inputs.iter().map(|i| (i.name.as_str(), resolve(&i.takes, &i.name))).collect();
        let mut face = Self { design, values, mirrored: false, places_mirrored: false, layers: vec![] };
        let to_left = design.mirrored_by.as_ref().map(|name| matches!(face.value(name), Some(Value::Side(Side::Left))));
        let mut left = MOST_LETTERS;
        let mut layers = vec![];
        for layer in design.layers.iter().filter(|l| face.shows(l)) {
            let line = match &layer.draw {
                Draw::Text { text, height, font, .. } => {
                    let line = letters::line(&face.text(text), *font, *height);
                    if line.letters() > left {
                        continue;
                    }
                    left -= line.letters();
                    Some(line)
                }
                _ => None,
            };
            layers.push((layer, line));
        }
        face.layers = layers;
        let pointer = |s: &Shape| matches!(s, Shape::Pointer { .. });
        let points = pointer(&design.sheet) || face.layers.iter().any(|(l, _)| matches!(&l.draw, Draw::Shape { shape, .. } if pointer(shape)));
        face.mirrored = to_left.unwrap_or(back);
        // A back where nothing has a side reads from left to right as the front does.
        face.places_mirrored = to_left.unwrap_or(back && points);
        face
    }

    fn value(&self, name: &str) -> Option<&Value> {
        self.values.iter().find(|(n, _)| *n == name).map(|(_, v)| v)
    }

    fn shows(&self, layer: &Layer) -> bool {
        let Some(when) = &layer.when else { return true };
        let now = match self.value(&when.input) {
            Some(Value::Text(t)) => t,
            Some(Value::Side(Side::Left)) => "left",
            Some(Value::Side(Side::Right)) => "right",
            _ => return false,
        };
        when.is.iter().any(|i| i == now)
    }

    fn text(&self, text: &str) -> String {
        let part = |p| match p {
            Piece::Plain(t) => t,
            Piece::Input(name) => match self.value(name) {
                Some(Value::Text(t)) => t.as_str(),
                _ => "",
            },
        };
        let all = pieces(text).unwrap_or_default().into_iter().map(part);
        all.flat_map(str::chars).take(LONGEST_VALUE).collect()
    }

    fn turn(&self, turn: &Turn) -> f64 {
        match turn {
            Turn::By(degrees) => *degrees,
            Turn::Input(name) => match self.value(name) {
                Some(Value::Turn(degrees)) => *degrees,
                _ => 0.0,
            },
        }
    }

    /// How much wider the sheet must be for its texts, as far as it may.
    fn excess(&self) -> f64 {
        let texts = self.layers.iter().filter(|(l, _)| l.hold == Hold::Both);
        let most = texts.filter_map(|(l, line)| Some(line.as_ref()?.width - l.area[2])).fold(0.0, f64::max);
        // Up to a whole step, so that the text really fits.
        ((most * STEPS).ceil() / STEPS).min(self.design.grow)
    }

    /// The outline of the sheet, and what is on it.
    fn draw(&self, size: [f64; 2]) -> (Vec<[f64; 2]>, Vec<Paint>) {
        let middle = scale(size, 0.5);
        // From the corner of a box to the middle of the sheet, with y up.
        let place = |contours: Vec<Contour>, [x, y, w, _]: [f64; 4], flip: bool| -> Vec<Vec<IntPoint<i32>>> {
            let x = if self.places_mirrored { size[0] - x - w } else { x };
            let at = |p: Point| {
                let p = if flip { [w - p[0], p[1]] } else { p };
                [x + p[0] - middle[0], middle[1] - y - p[1]]
            };
            let whole = |p: &Point| IntPoint::new((p[0] * STEPS).round() as i32, (p[1] * STEPS).round() as i32);
            let near = [middle[0] + 1.0, middle[1] + 1.0];
            let contours = contours.into_iter().map(|c| outline::within(&c.into_iter().map(at).collect::<Vec<_>>(), near));
            contours.map(|c| c.iter().map(whole).collect()).collect()
        };
        let off = |size: f64, part: f64| OFF.max(size * part);
        let whole = [0.0, 0.0, size[0], size[1]];
        let sheet = outline::shape(self.design.sheet, size, None, off(size[0].max(size[1]), OFF_SHAPES));
        let sheet = place(sheet, whole, self.mirrored);
        let areas = self::areas(&sheet, &sheet, FillRule::NonZero);
        let outline = areas.first().map(|a| a.outer.clone()).unwrap_or_default();
        let mut paints = vec![Paint { color: self.design.color.clone(), areas }];
        for (layer, line) in &self.layers {
            let area = self.grown(layer, size[0] - self.design.size[0]);
            let [_, _, w, h] = area;
            let mut rule = FillRule::EvenOdd;
            let mut flip = false;
            let contours = match &layer.draw {
                Draw::Shape { shape, line } => {
                    flip = self.mirrored;
                    outline::shape(*shape, [w, h], *line, off(w.max(h), OFF_SHAPES))
                }
                Draw::Text { height, align, .. } => {
                    let Some(line) = line.as_ref().filter(|l| l.width > 0.0) else { continue };
                    rule = FillRule::NonZero;
                    let narrow = (w / line.width).min(1.0);
                    let room = w - line.width * narrow;
                    let x = match (align, self.places_mirrored) {
                        (Align::Middle, _) => room / 2.0,
                        (Align::Left, false) | (Align::Right, true) => 0.0,
                        _ => room,
                    };
                    moved(line.contours(narrow, off(*height, OFF_LETTERS)), [x, (h + height) / 2.0])
                }
                Draw::Arrow { turn, shaft } => {
                    let degrees = match turn {
                        // Said for this sign, or already turned over for its back.
                        Turn::Input(_) => self.turn(turn),
                        Turn::By(d) if self.mirrored => -d,
                        Turn::By(d) => *d,
                    };
                    let turn = outline::sine(degrees);
                    let arrow = outline::arrow(w.min(h), *shaft).into_iter().map(|p| outline::turned(p, turn)).collect();
                    moved(vec![arrow], [w / 2.0, h / 2.0])
                }
                Draw::Path { view, d, turn } => {
                    let by = (w / view[0]).min(h / view[1]);
                    let turn = outline::sine(self.turn(turn));
                    let Ok(mut all) = path::contours(d, off(w.min(h), OFF_SHAPES) / by) else { continue };
                    for p in all.iter_mut().flatten() {
                        *p = outline::turned(scale([p[0] - view[0] / 2.0, p[1] - view[1] / 2.0], by), turn);
                    }
                    moved(all, [w / 2.0, h / 2.0])
                }
            };
            let areas = self::areas(&place(contours, area, flip), &sheet, rule);
            if !areas.is_empty() {
                paints.push(Paint { color: layer.color.clone(), areas });
            }
        }
        (outline, paints)
    }

    /// The box of a layer in a sheet that grew `by` so much.
    fn grown(&self, layer: &Layer, by: f64) -> [f64; 4] {
        let [x, y, w, h] = layer.area;
        match layer.hold {
            Hold::Left => [x, y, w, h],
            Hold::Middle => [x + by / 2.0, y, w, h],
            Hold::Right => [x + by, y, w, h],
            Hold::Both => [x, y, w + by, h],
        }
    }
}

fn moved(mut contours: Vec<Contour>, by: Point) -> Vec<Contour> {
    contours.iter_mut().flatten().for_each(|p| *p = add(*p, by));
    contours
}

/// What the contours fill of the sheet, without overlaps.
fn areas(contours: &[Vec<IntPoint<i32>>], sheet: &[Vec<IntPoint<i32>>], rule: FillRule) -> Vec<Area> {
    let mut overlay = Overlay::new_custom(contours.iter().map(Vec::len).sum(), IntOverlayOptions::ogc(), Default::default());
    overlay.add_source(contours, ShapeType::Subject);
    overlay.add_source(sheet, ShapeType::Clip);
    let shapes = overlay.overlay(OverlayRule::Intersect, rule);
    // The same order each time, whatever way the library found them in.
    let first = |contour: Vec<IntPoint<i32>>| {
        let mut all: Vec<[i32; 2]> = contour.iter().map(|p| [p.x, p.y]).collect();
        let begin = (0..all.len()).min_by_key(|i| all[*i]).unwrap_or(0);
        all.rotate_left(begin);
        all
    };
    let mut shapes: Vec<Vec<Vec<[i32; 2]>>> = shapes.into_iter().map(|s| s.into_iter().map(first).collect()).collect();
    for shape in &mut shapes {
        shape[1..].sort_unstable();
    }
    shapes.sort_unstable();
    let real = |c: Vec<[i32; 2]>| c.into_iter().map(|p| p.map(|v| f64::from(v) / STEPS)).collect::<Vec<_>>();
    let area = |shape: Vec<Vec<[i32; 2]>>| {
        let mut contours = shape.into_iter().map(real);
        Area { outer: contours.next().unwrap_or_default(), holes: contours.collect() }
    };
    shapes.into_iter().map(area).collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::{Value as Json, json};

    use super::*;
    use crate::signs::{MOST_LAYERS, starters};

    fn design(json: Json) -> Design {
        Design::read(&json).unwrap()
    }

    fn values(json: Json) -> Values {
        serde_json::from_value(json).unwrap()
    }

    fn rect(size: [f64; 2], layers: Json) -> Json {
        json!({"title": "x", "size": size, "sheet": {"shape": "rect"}, "color": "#ffffff", "layers": layers})
    }

    /// Twice the area of a contour, above zero when it goes counterclockwise.
    fn double(contour: &[[f64; 2]]) -> f64 {
        (0..contour.len()).map(|i| outline::cross(contour[i], contour[(i + 1) % contour.len()])).sum()
    }

    fn total(area: &Area) -> f64 {
        double(&area.outer) + area.holes.iter().map(|h| double(h)).sum::<f64>()
    }

    /// As the editor does it. Gives twice the area of the triangles.
    fn triangles(area: &Area) -> f64 {
        let mut flat: Vec<f64> = area.outer.concat();
        let mut holes = vec![];
        for hole in &area.holes {
            holes.push(flat.len() / 2);
            flat.extend(hole.concat());
        }
        let point = |i: usize| [flat[2 * i], flat[2 * i + 1]];
        let found = earcutr::earcut(&flat, &holes, 2).unwrap();
        found.chunks(3).map(|t| double(&[point(t[0]), point(t[1]), point(t[2])]).abs()).sum()
    }

    fn points(drawn: &Drawn) -> usize {
        let areas = drawn.front.iter().chain(&drawn.back).flat_map(|p| &p.areas);
        areas.map(|a| a.outer.len() + a.holes.iter().map(Vec::len).sum::<usize>()).sum()
    }

    fn check(what: &str, drawn: &Drawn) {
        assert!(double(&drawn.sheet) > 0.0, "{what}");
        for paint in drawn.front.iter().chain(&drawn.back) {
            let whole = |p: &[f64; 2]| IntPoint::new((p[0] * STEPS).round() as i32, (p[1] * STEPS).round() as i32);
            let mut all: Vec<Vec<IntPoint<i32>>> = vec![];
            for area in &paint.areas {
                assert!(double(&area.outer) > 0.0 && area.holes.iter().all(|h| double(h) < 0.0), "{what}: a direction");
                for contour in std::iter::once(&area.outer).chain(&area.holes) {
                    assert!(contour.len() > 2 && contour[0] != contour[contour.len() - 1], "{what}");
                    for p in contour {
                        assert!(p.iter().all(|v| (v * STEPS).round() / STEPS == *v), "{what}: {p:?} is not rounded");
                        assert!(p[0].abs() <= drawn.size[0] / 2.0 + 0.01 && p[1].abs() <= drawn.size[1] / 2.0 + 0.01, "{what}: {p:?} is outside");
                    }
                    all.push(contour.iter().map(whole).collect());
                }
                let (cut, real) = (triangles(area), total(area));
                assert!((cut - real).abs() < 0.001 * real + 1.0, "{what}: triangles of {cut} for {real}");
            }
            // Overlaps would count once in the whole.
            let sum: f64 = paint.areas.iter().map(total).sum();
            let once: f64 = areas(&all, &all, FillRule::NonZero).iter().map(total).sum();
            assert!((sum - once).abs() < 0.001 * sum + 1.0, "{what}: areas of {sum} cover {once}");
        }
    }

    #[test]
    fn every_starter_is_drawn_whatever_its_values_are() {
        let long = "W".repeat(LONGEST_VALUE);
        for (name, design) in starters::all() {
            let plain = draw(&design, &Values::new());
            check(name, &plain);
            assert!(plain.front.len() > 1, "{name} shows nothing");
            assert!(points(&plain) < 2500, "{name} has {} points", points(&plain));
            assert_eq!(draw(&design, &Values::new()), plain, "{name}");
            for odd in [json!(""), json!(" "), json!("left"), json!("2"), json!(30), json!(-1234.5), json!("Oude Ebbingestraat"), json!("ĳ€漢\u{301}{}"), json!(long)] {
                let given: Values = design.inputs.iter().map(|i| (i.name.clone(), serde_json::from_value(odd.clone()).unwrap())).collect();
                crate::signs::check_values(&given).unwrap();
                let drawn = draw(&design, &given);
                check(&format!("{name} with {odd}"), &drawn);
                assert!(drawn.size[0] <= design.size[0] + design.grow);
            }
        }
    }

    #[test]
    fn values_that_do_not_fit_give_the_default() {
        let design = design(json!({
            "title": "x", "size": [600, 200], "sheet": {"shape": "rect"}, "color": "#ffffff",
            "inputs": [
                {"name": "speed", "takes": {"kind": "choice", "default": "50", "options": ["30", "50"]}},
                {"name": "way", "takes": {"kind": "turn", "default": 90}}
            ],
            "layers": [
                {"area": [0, 0, 300, 200], "color": "#000000", "draw": {"kind": "text", "text": "{speed}", "height": 100}},
                {"area": [300, 0, 300, 200], "color": "#000000", "draw": {"kind": "arrow", "turn": "way"}}
            ]
        }));
        let with = |v: Json| draw(&design, &values(v));
        let plain = with(json!({}));
        assert_eq!(with(json!({"speed": "40", "way": "up", "other": 3})), plain);
        assert_eq!(with(json!({"speed": "50", "way": 90})), plain);
        assert_eq!(with(json!({"way": 450})), plain);
        assert_ne!(with(json!({"way": 89})), plain);
        // As people and agents write a speed.
        assert_ne!(with(json!({"speed": 30})), plain);
        assert_eq!(with(json!({"speed": 30})), with(json!({"speed": "30"})));
    }

    #[test]
    fn a_long_text_makes_the_sheet_wider_and_then_itself_narrower() {
        let all = starters::all();
        let (_, design) = all.iter().find(|(name, _)| *name == "direction-road").unwrap();
        let with = |place: &str| draw(design, &values(json!({"place": place})));
        assert_eq!(with("Haren").size, design.size);
        let wide = with("Universitair Medisch Centrum");
        assert!(wide.size[0] > design.size[0] && wide.size[0] < design.size[0] + design.grow);
        assert_eq!(with(&"Groningen ".repeat(12)).size[0], design.size[0] + design.grow);
        // The point keeps its length: it begins at the last corner on the upper edge.
        let tip = |d: &Drawn| {
            let upper = d.sheet.iter().filter(|p| p[1] == d.size[1] / 2.0).map(|p| p[0]).fold(f64::MIN, f64::max);
            d.size[0] / 2.0 - upper
        };
        assert!((tip(&wide) - tip(&with("Haren"))).abs() < 0.02, "{} {}", tip(&wide), tip(&with("Haren")));
    }

    #[test]
    fn boxes_hold_on_to_the_side_they_name() {
        let layer = |hold: &str, x: f64| json!({"area": [x, 80, 10, 10], "hold": hold, "color": "#000000", "draw": {"kind": "shape", "shape": {"shape": "rect"}}});
        let text = json!({"area": [10, 0, 180, 50], "hold": "both", "color": "#000000", "draw": {"kind": "text", "text": "a long text here", "height": 40}});
        let mut design = rect([200.0, 100.0], json!([text, layer("left", 5.0), layer("middle", 95.0), layer("right", 185.0), layer("both", 5.0)]));
        design["grow"] = json!(1000);
        let drawn = draw(&self::design(design), &Values::new());
        let [w, _] = drawn.size;
        assert!(w > 250.0, "{w}");
        let sides = |i: usize| {
            let xs = drawn.front[i].areas.iter().flat_map(|a| &a.outer).map(|p| p[0]);
            [xs.clone().fold(f64::MAX, f64::min) + w / 2.0, w / 2.0 - xs.fold(f64::MIN, f64::max)]
        };
        for (i, [left, right]) in [[10.0, 10.0], [5.0, w - 15.0], [(w - 10.0) / 2.0, (w - 10.0) / 2.0], [w - 15.0, 5.0], [5.0, 185.0]].iter().enumerate() {
            let [l, r] = sides(i + 1);
            assert!((l - left).abs() < 0.03 && (r - right).abs() < 0.03, "{i}: {l} {r}, not {left} {right}");
        }
    }

    /// As it looks in a mirror, with the same first point as `areas` gives.
    fn mirror(contour: &[[f64; 2]]) -> Vec<[f64; 2]> {
        let mut all: Vec<[f64; 2]> = contour.iter().rev().map(|p| [0.0 - p[0], p[1]]).collect();
        let first = (0..all.len()).min_by(|a, b| all[*a].partial_cmp(&all[*b]).unwrap()).unwrap();
        all.rotate_left(first);
        all
    }

    #[test]
    fn a_sign_to_the_left_is_mirrored_but_can_be_read() {
        let design = design(json!({
            "title": "x", "size": [900, 200], "sheet": {"shape": "pointer", "tip": 100, "radius": 10}, "color": "#ffffff", "mirrored_by": "to", "back": "same",
            "inputs": [{"name": "to", "takes": {"kind": "side", "default": "right"}}, {"name": "way", "takes": {"kind": "turn", "default": 30}}],
            "layers": [
                {"area": [20, 20, 300, 160], "color": "#000000", "draw": {"kind": "text", "text": "FR", "height": 80, "align": "left"}},
                {"area": [400, 20, 160, 160], "color": "#000000", "draw": {"kind": "arrow", "turn": 90}},
                {"area": [600, 20, 160, 160], "color": "#000000", "draw": {"kind": "arrow", "turn": "way"}},
                {"area": [600, 20, 160, 160], "color": "#000000", "when": {"input": "to", "is": ["left"]}, "draw": {"kind": "shape", "shape": {"shape": "ellipse"}}}
            ]
        }));
        let right = draw(&design, &values(json!({"to": "right"})));
        let left = draw(&design, &values(json!({"to": "left"})));
        assert_eq!(left.sheet, mirror(&right.sheet));
        assert_ne!(left.sheet, right.sheet);
        let outer = |p: &Paint| p.areas[0].outer.clone();
        assert_eq!(outer(&left.front[2]), mirror(&outer(&right.front[2])), "a fixed arrow points the other way");
        // The letters only move, and so does the arrow that was given a direction.
        let size = |c: Vec<[f64; 2]>| {
            let low = c.iter().fold([f64::MAX; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
            c.iter().map(|p| [rounded(p[0] - low[0]), rounded(p[1] - low[1])]).collect::<Vec<_>>()
        };
        assert_eq!(left.front[1].areas.len(), 2);
        let close = |a: Vec<[f64; 2]>, b: Vec<[f64; 2]>| a.len() == b.len() && a.iter().zip(&b).all(|(p, q)| outline::length(outline::sub(*p, *q)) < 0.05);
        assert!(close(size(outer(&left.front[3])), size(outer(&right.front[3]))));
        for letter in 0..2 {
            let of = |d: &Drawn| size(d.front[1].areas[letter].outer.clone());
            assert!(close(of(&left), of(&right)));
        }
        assert_eq!((left.front.len(), right.front.len()), (5, 4));

        // Who stands behind a sign to the right sees one to the left, and its arrow turned over.
        assert_eq!(right.back[0].areas[0].outer, mirror(&right.sheet));
        let behind = draw(&design, &values(json!({"to": "left", "way": -30})));
        assert_eq!(right.back, behind.front);
        assert_eq!(right.back.len(), 5);
    }

    #[test]
    fn a_back_without_sides_reads_as_the_front_does() {
        let mut design = rect([600.0, 200.0], json!([
            {"area": [20, 20, 160, 160], "color": "#000000", "draw": {"kind": "arrow", "turn": 90}},
            {"area": [200, 20, 380, 160], "color": "#000000", "draw": {"kind": "text", "text": "Haren", "height": 80, "align": "left"}}
        ]));
        assert!(draw(&self::design(design.clone()), &Values::new()).back.is_empty());
        design["back"] = json!("same");
        let drawn = draw(&self::design(design), &Values::new());
        assert_eq!(drawn.back[2], drawn.front[2]);
        // The arrow still points at the same place in the city.
        let tip = |p: &Paint| p.areas[0].outer.iter().find(|p| p[1] == 0.0).unwrap()[0];
        let (front, back) = (tip(&drawn.front[1]), tip(&drawn.back[1]));
        assert!(front > -125.0 && back < -275.0 && front + back == -400.0, "{front} {back}");
    }

    #[test]
    fn nothing_shows_outside_the_sheet() {
        let drawn = draw(
            &design(rect([100.0, 100.0], json!([
                {"area": [50, 50, 20000, 20000], "color": "#000000", "draw": {"kind": "shape", "shape": {"shape": "rect"}}},
                {"area": [200, 200, 50, 50], "color": "#000000", "draw": {"kind": "shape", "shape": {"shape": "ellipse"}}},
                {"area": [0, 0, 100, 100], "color": "#000000", "draw": {"kind": "path", "view": [0.1, 0.1], "d": "M-999999 -999999H999999V999999H-999999Z"}}
            ]))),
            &Values::new(),
        );
        assert_eq!(drawn.front.len(), 3);
        assert_eq!(drawn.front[1].areas, [Area { outer: vec![[0.0, -50.0], [50.0, -50.0], [50.0, 0.0], [0.0, 0.0]], holes: vec![] }]);
        assert_eq!(drawn.front[2].areas[0].outer, drawn.sheet);
    }

    #[test]
    fn the_largest_designs_are_drawn_in_time() {
        // As many letters as fit, and paths full of lines.
        let text = json!({"area": [0, 0, 500, 100], "color": "#000000", "draw": {"kind": "text", "text": "{t}".repeat(40), "height": 90}});
        let mut letters = rect([500.0, 100.0], Json::Array(vec![text; MOST_LAYERS]));
        letters["inputs"] = json!([{"name": "t", "takes": {"kind": "text", "default": "@".repeat(LONGEST_VALUE)}}]);
        letters["back"] = json!("same");
        let waves = format!("M0 90V50{}V90Z", "q1 9 2 0t2 0".repeat(900));
        let lines = rect([500.0, 100.0], json!([{"area": [0, 0, 500, 100], "color": "#000000", "draw": {"kind": "path", "view": [4000, 100], "d": waves}}]));
        for json in [letters, lines] {
            let begin = Instant::now();
            let drawn = draw(&design(json), &Values::new());
            assert!(begin.elapsed() < Duration::from_secs(10), "{:?}", begin.elapsed());
            assert!(points(&drawn) < 400_000, "{}", points(&drawn));
        }
    }
}
