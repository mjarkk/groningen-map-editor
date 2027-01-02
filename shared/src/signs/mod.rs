//! Signs. A **design** says what a kind of sign looks like, and what differs from sign to sign: a street name, which way an arrow points. All
//! designs are in one list on the server. A sign in a tile is an object that only names its design and has its own values, so a better design
//! shows at once on every sign that was made with it. See `docs/signs.md`.
//!
//! Designs come from other people, as tiles do: nothing uses one before [`Design::check`] passed.
//!
//! All sizes are millimetres. In a design x goes right and y goes down from the top left corner of the sheet, as in a drawing program.

pub mod draw;
mod letters;
mod outline;
mod path;
pub mod starters;

pub use outline::inset;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Of a design as JSON.
pub const LARGEST_DESIGN: usize = 64 << 10;
/// On the server, also those that are retired.
pub const MOST_DESIGNS: usize = 2000;
pub const LONGEST_NAME: usize = 48;
/// Characters of a title, a group or an option.
pub const LONGEST_TITLE: usize = 80;
pub const LONGEST_ABOUT: usize = 1000;
/// Characters of a value, and of the text of a layer.
pub const LONGEST_VALUE: usize = 120;
pub const MOST_INPUTS: usize = 16;
pub const MOST_OPTIONS: usize = 32;
pub const MOST_LAYERS: usize = 64;
/// Bytes of the line of one `path`.
pub const LONGEST_PATH: usize = 16 << 10;
/// Millimetres.
const SIZES: std::ops::RangeInclusive<f64> = 20.0..=20_000.0;

/// What one sign fills in, by the name of the input.
pub type Values = BTreeMap<String, Given>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Given {
    Number(f64),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Design {
    /// For people. The name by which signs ask for it is beside the design, not in it.
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    /// Under which heading it is listed, such as `Street names`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// Width and height of the sheet.
    pub size: [f64; 2],
    /// So much wider the sheet becomes at most, for a text that does not fit otherwise.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub grow: f64,
    /// Thickness of the sheet.
    #[serde(default = "thin")]
    pub depth: f64,
    pub sheet: Shape,
    /// Of the sheet on its front.
    pub color: Color,
    #[serde(default, skip_serializing_if = "Back::is_plain")]
    pub back: Back,
    /// An input that takes a `side`. The design is drawn for `right`; for `left` the sheet and the places of all layers are mirrored, but
    /// not the texts and paths themselves, so they stay readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrored_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posts: Option<Posts>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Input>,
    /// What is drawn later lies over what came before. Nothing shows outside the sheet.
    pub layers: Vec<Layer>,
}

fn thin() -> f64 {
    3.0
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// `#rrggbb` in small letters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Color(pub String);

impl Color {
    /// None when it is no colour.
    pub fn rgb(&self) -> Option<[u8; 3]> {
        let digits = self.0.strip_prefix('#')?;
        let fits = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if digits.len() != 6 || !digits.bytes().all(fits) {
            return None;
        }
        let part = |i: usize| u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).ok();
        Some([part(0)?, part(1)?, part(2)?])
    }
}

/// Fills the box that it is given. A round corner is cut off what would be there without a radius.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case", deny_unknown_fields)]
pub enum Shape {
    Rect {
        #[serde(default)]
        radius: f64,
    },
    Ellipse {},
    /// With a point at the top, or at the bottom when `down`.
    Triangle {
        #[serde(default)]
        radius: f64,
        #[serde(default)]
        down: bool,
    },
    /// Stands on a corner.
    Diamond {
        #[serde(default)]
        radius: f64,
    },
    Octagon {},
    /// A rectangle that ends in a point on the right, which begins `tip` before the end.
    Pointer {
        tip: f64,
        #[serde(default)]
        radius: f64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Back {
    /// Bare metal.
    #[default]
    Plain,
    /// The same as the front. What points somewhere still points at the same place in the city: sides and arrows are mirrored there. So are the places of
    /// the layers, when the design has a side or a pointer.
    Same,
}

impl Back {
    fn is_plain(&self) -> bool {
        *self == Self::Plain
    }
}

/// On what it stands. Without it, it hangs on a wall or on something that is in the map already.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Posts {
    /// 1 in the middle, or 2 near the sides.
    pub count: u8,
    /// From the ground to the lower edge of the sheet.
    pub height: f64,
    /// How thick a post is.
    pub width: f64,
    pub color: Color,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// Small letters, digits and `_`.
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub takes: Takes,
}

/// What an input holds. A sign without a value, or with one that does not fit, shows the `default`. A number for a text or a choice is read as it is written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Takes {
    Text { default: String },
    Choice { default: String, options: Vec<String> },
    /// Degrees clockwise, as the reader sees it: 0 is up, which is straight on, and 90 is right.
    Turn { default: f64 },
    Side { default: Side },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    /// Left, top, width and height of its box in a sheet that did not grow.
    pub area: [f64; 4],
    /// What the box does when the sheet grows.
    #[serde(default)]
    pub hold: Hold,
    /// It is only there for some of the values of a choice or a side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
    pub color: Color,
    pub draw: Draw,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    #[default]
    Left,
    Middle,
    Right,
    /// Both sides: it grows along.
    Both,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct When {
    pub input: String,
    pub is: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Draw {
    Shape {
        shape: Shape,
        /// Only a line of this width along the inside of its edge, instead of all of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<f64>,
    },
    /// One line of text, in the middle of the height of its box. `{name}` in it is the value of that input. Too long a text first lets the sheet
    /// grow, when the box holds `both`, and becomes narrower then. It ends after [`LONGEST_VALUE`] characters, also when its inputs have more.
    Text {
        text: String,
        /// Of a capital letter.
        height: f64,
        #[serde(default)]
        font: Font,
        #[serde(default)]
        align: Align,
    },
    /// An arrow that fits in the box in every direction. It points up before it is turned.
    Arrow {
        #[serde(default)]
        turn: Turn,
        /// Width of its shaft as a part of its length.
        #[serde(default = "shaft")]
        shaft: f64,
    },
    /// What the `d` of an SVG path draws, filled by the rule `evenodd`, as large as fits in the box without changing its proportions.
    Path {
        /// Width and height of what `d` is drawn in.
        view: [f64; 2],
        d: String,
        #[serde(default)]
        turn: Turn,
    },
}

fn shaft() -> f64 {
    0.16
}

/// Degrees clockwise: always the same, or the value of an input that takes a `turn`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Turn {
    By(f64),
    Input(String),
}

impl Default for Turn {
    fn default() -> Self {
        Self::By(0.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Font {
    #[default]
    Regular,
    Bold,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Left,
    #[default]
    Middle,
    Right,
}

/// What a design is called: `street-name`.
pub fn check_name(name: &str) -> Result<(), String> {
    let fits = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    match (1..=LONGEST_NAME).contains(&name.len()) && name.bytes().all(fits) {
        true => Ok(()),
        false => Err(format!("the name of a sign design is 1 to {LONGEST_NAME} small letters, digits and `-`")),
    }
}

fn is_input(name: &str) -> bool {
    let fits = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    (1..=32).contains(&name.len()) && name.bytes().all(fits)
}

fn is_text(text: &str, most: usize) -> bool {
    text.chars().count() <= most && !text.chars().any(char::is_control)
}

/// What a sign in a tile may fill in. Whether its design has such inputs is not looked at: designs change, and tiles stay.
pub fn check_values(values: &Values) -> Result<(), String> {
    if values.len() > MOST_INPUTS {
        return Err(format!("a sign has at most {MOST_INPUTS} values"));
    }
    for (name, value) in values {
        let fits = match value {
            Given::Number(n) => n.abs() < 1e7,
            Given::Text(t) => is_text(t, LONGEST_VALUE),
        };
        if !is_input(name) || !fits {
            return Err(format!(
                "a value of a sign is a number or a text of at most {LONGEST_VALUE} characters, under a name of small letters, digits and `_`"
            ));
        }
    }
    Ok(())
}

/// A part of the text of a layer.
#[derive(Debug, PartialEq)]
pub enum Piece<'a> {
    Plain(&'a str),
    Input(&'a str),
}

/// None when a brace has no other one.
pub fn pieces(text: &str) -> Option<Vec<Piece<'_>>> {
    let mut all = vec![];
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        let (plain, name) = rest.split_at(at);
        let (name, after) = name.strip_prefix('{')?.split_once('}')?;
        if !plain.is_empty() {
            all.push(Piece::Plain(plain));
        }
        all.push(Piece::Input(name));
        rest = after;
    }
    if !rest.is_empty() {
        all.push(Piece::Plain(rest));
    }
    Some(all)
}

fn sized(what: &str, v: f64, from: f64, to: f64) -> Result<(), String> {
    match (from..=to).contains(&v) {
        true => Ok(()),
        false => Err(format!("{what} lies from {from} to {to}")),
    }
}

impl Shape {
    fn check(&self, [w, h]: [f64; 2]) -> Result<(), String> {
        let most = w.min(h) / 2.0;
        match *self {
            Self::Ellipse {} | Self::Octagon {} => Ok(()),
            Self::Rect { radius } | Self::Triangle { radius, .. } | Self::Diamond { radius } => sized("a radius", radius, 0.0, most),
            Self::Pointer { tip, radius } => {
                sized("a radius", radius, 0.0, most)?;
                sized("the tip of a pointer", tip, 0.0, w)
            }
        }
    }
}

impl Design {
    /// Reads and checks one that somebody else made.
    pub fn read(json: &serde_json::Value) -> Result<Self, String> {
        let design: Self = Deserialize::deserialize(json).map_err(|e| format!("the design cannot be read: {e}"))?;
        design.check()?;
        Ok(design)
    }

    pub fn input(&self, name: &str) -> Option<&Input> {
        self.inputs.iter().find(|i| i.name == name)
    }

    /// Whether it can be drawn, and is not larger than it may be. [`draw::draw`] needs this.
    pub fn check(&self) -> Result<(), String> {
        if serde_json::to_string(self).map_or(usize::MAX, |t| t.len()) > LARGEST_DESIGN {
            return Err(format!("a design has at most {} KB", LARGEST_DESIGN >> 10));
        }
        if self.title.trim().is_empty() || !is_text(&self.title, LONGEST_TITLE) || !is_text(&self.group, LONGEST_TITLE) {
            return Err(format!("a design has a title, and that and its group have at most {LONGEST_TITLE} characters"));
        }
        if self.about.chars().count() > LONGEST_ABOUT || self.about.chars().any(|c| c.is_control() && c != '\n') {
            return Err(format!("`about` has at most {LONGEST_ABOUT} characters"));
        }
        if !self.size.iter().all(|s| SIZES.contains(s)) {
            return Err(format!("the size of a sign is {} to {} mm", SIZES.start(), SIZES.end()));
        }
        sized("`grow`", self.grow, 0.0, *SIZES.end())?;
        sized("`depth`", self.depth, 1.0, 500.0)?;
        self.sheet.check(self.size).map_err(|e| format!("the sheet: {e}"))?;
        self.color.check()?;
        if let Some(p) = &self.posts {
            if !(1..=2).contains(&p.count) {
                return Err("a sign has 1 or 2 posts".into());
            }
            sized("the height of the posts", p.height, 0.0, 15_000.0)?;
            sized("the width of a post", p.width, 10.0, 1000.0)?;
            p.color.check()?;
        }
        self.check_inputs()?;
        if let Some(name) = &self.mirrored_by
            && !matches!(self.input(name), Some(Input { takes: Takes::Side { .. }, .. }))
        {
            return Err(format!("`mirrored_by` names {name:?}, which is no input that takes a side"));
        }
        if self.layers.len() > MOST_LAYERS {
            return Err(format!("a design has at most {MOST_LAYERS} layers"));
        }
        for (i, layer) in self.layers.iter().enumerate() {
            self.check_layer(layer).map_err(|e| format!("layer {}: {e}", i + 1))?;
        }
        Ok(())
    }

    fn check_inputs(&self) -> Result<(), String> {
        if self.inputs.len() > MOST_INPUTS {
            return Err(format!("a design has at most {MOST_INPUTS} inputs"));
        }
        let mut known = BTreeSet::new();
        for input in &self.inputs {
            let name = &input.name;
            if !is_input(name) || !is_text(&input.title, LONGEST_TITLE) {
                return Err(format!("the input {name:?} needs a name of 1 to 32 small letters, digits and `_`, and a title of at most {LONGEST_TITLE} characters"));
            }
            if !known.insert(name) {
                return Err(format!("there are two inputs {name:?}"));
            }
            let fits = match &input.takes {
                Takes::Text { default } => is_text(default, LONGEST_VALUE),
                Takes::Choice { default, options } => {
                    let good = |o: &String| !o.is_empty() && is_text(o, LONGEST_TITLE);
                    options.len() <= MOST_OPTIONS && options.iter().all(good) && options.contains(default)
                }
                Takes::Turn { default } => default.abs() <= 360.0,
                Takes::Side { .. } => true,
            };
            if !fits {
                return Err(format!("the input {name:?} has a default that it does not take, or too long or too many options"));
            }
        }
        Ok(())
    }

    fn check_turn(&self, turn: &Turn) -> Result<(), String> {
        match turn {
            Turn::By(d) => sized("`turn`", *d, -360.0, 360.0),
            Turn::Input(name) => match self.input(name) {
                Some(Input { takes: Takes::Turn { .. }, .. }) => Ok(()),
                _ => Err(format!("`turn` names {name:?}, which is no input that takes a turn")),
            },
        }
    }

    fn check_layer(&self, layer: &Layer) -> Result<(), String> {
        let [x, y, w, h] = layer.area;
        let most = *SIZES.end();
        for (v, least) in [(x, -most), (y, -most), (w, 0.1), (h, 0.1)] {
            sized("a number of `area`", v, least, most)?;
        }
        layer.color.check()?;
        if let Some(When { input, is }) = &layer.when {
            let options: &[String] = match self.input(input).map(|i| &i.takes) {
                Some(Takes::Choice { options, .. }) => options,
                Some(Takes::Side { .. }) => &["left".to_owned(), "right".to_owned()],
                _ => return Err(format!("`when` names {input:?}, which is no input that takes a choice or a side")),
            };
            if is.is_empty() || !is.iter().all(|v| options.contains(v)) {
                return Err(format!("`when` asks for something that {input:?} cannot be"));
            }
        }
        match &layer.draw {
            Draw::Shape { shape, line } => {
                shape.check([w, h])?;
                line.map_or(Ok(()), |l| sized("`line`", l, 0.1, w.min(h) / 2.0))
            }
            Draw::Text { text, height, .. } => {
                sized("the height of a text", *height, 1.0, 5000.0)?;
                if !is_text(text, LONGEST_VALUE) {
                    return Err(format!("a text has at most {LONGEST_VALUE} characters"));
                }
                let all = pieces(text).ok_or("a text has a `{` or `}` without the other one")?;
                let unknown = all.iter().find_map(|p| match p {
                    Piece::Input(name) if self.input(name).is_none_or(|i| !matches!(i.takes, Takes::Text { .. } | Takes::Choice { .. })) => Some(name),
                    _ => None,
                });
                unknown.map_or(Ok(()), |n| Err(format!("the text has {{{n}}}, which is no input that takes a text or a choice")))
            }
            Draw::Arrow { turn, shaft } => {
                sized("`shaft`", *shaft, 0.02, 0.6)?;
                self.check_turn(turn)
            }
            Draw::Path { view, d, turn } => {
                view.iter().try_for_each(|v| sized("a number of `view`", *v, 0.1, 1e5))?;
                self.check_turn(turn)?;
                if d.len() > LONGEST_PATH {
                    return Err(format!("a path has at most {} KB", LONGEST_PATH >> 10));
                }
                draw::check_path(d)
            }
        }
    }
}

impl Color {
    fn check(&self) -> Result<(), String> {
        self.rgb().map(drop).ok_or_else(|| "a colour is written as `#rrggbb`, in small letters".into())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn street() -> Value {
        json!({
            "title": "Street name", "size": [600, 150], "grow": 900, "sheet": {"shape": "rect", "radius": 10}, "color": "#1a3c8c",
            "inputs": [
                {"name": "street", "takes": {"kind": "text", "default": "Herestraat"}},
                {"name": "to", "takes": {"kind": "side", "default": "right"}},
                {"name": "way", "takes": {"kind": "turn", "default": 0}}
            ],
            "mirrored_by": "to",
            "layers": [
                {"area": [30, 20, 540, 110], "hold": "both", "color": "#ffffff", "draw": {"kind": "text", "text": "{street}", "height": 70}},
                {"area": [0, 0, 20, 20], "color": "#ffffff", "when": {"input": "to", "is": ["left"]}, "draw": {"kind": "arrow", "turn": "way"}}
            ]
        })
    }

    #[test]
    fn a_design_reads_back_as_it_was() {
        let design = Design::read(&street()).unwrap();
        let again = serde_json::to_value(&design).unwrap();
        assert_eq!(Design::read(&again).unwrap(), design);
    }

    #[test]
    fn the_design_in_the_docs_is_a_real_one() {
        let docs = include_str!("../../../docs/signs.md");
        let (_, example) = docs.split_once("```json\n").unwrap();
        let design = Design::read(&serde_json::from_str(example.split_once("```").unwrap().0).unwrap()).unwrap();
        let drawn = draw::draw(&design, &serde_json::from_value(json!({"kind": "parking"})).unwrap());
        assert_eq!((drawn.front.len(), drawn.back.len()), (4, 4));
    }

    #[test]
    fn what_cannot_be_drawn_is_refused() {
        let wrong: [(&str, Value); 13] = [
            ("/title", json!(" ")),
            ("/color", json!("red")),
            ("/color", json!("#FFFFFF")),
            ("/size/0", json!(1e9)),
            ("/size/0", json!(-5)),
            ("/sheet/radius", json!(400)),
            ("/mirrored_by", json!("street")),
            ("/inputs/1/name", json!("street")),
            ("/layers/0/draw/text", json!("{other}")),
            ("/layers/0/draw/text", json!("{street")),
            ("/layers/1/draw/turn", json!("street")),
            ("/layers/1/when/is", json!(["up"])),
            ("/layers/0/draw", json!({"kind": "script", "text": "x"})),
        ];
        for (at, value) in wrong {
            let mut design = street();
            *design.pointer_mut(at).unwrap() = value.clone();
            assert!(Design::read(&design).is_err(), "{at} {value}");
        }
        let mut design = street();
        design["script"] = json!("x");
        assert!(Design::read(&design).is_err());
    }

    #[test]
    fn a_text_falls_apart_in_pieces() {
        assert_eq!(pieces("a {b}c"), Some(vec![Piece::Plain("a "), Piece::Input("b"), Piece::Plain("c")]));
        assert_eq!(pieces(""), Some(vec![]));
        for wrong in ["{", "}", "{a", "a}b{c}", "{a}}"] {
            assert_eq!(pieces(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn values_are_short_and_plain() {
        let ok = |v: Value| check_values(&serde_json::from_value(v).unwrap());
        ok(json!({"street": "Oude Ebbingestraat", "way": -45})).unwrap();
        for wrong in [json!({"Street": "a"}), json!({"street": "a\nb"}), json!({"street": "x".repeat(200)}), json!({"way": 1e300})] {
            assert!(ok(wrong.clone()).is_err(), "{wrong}");
        }
    }
}
