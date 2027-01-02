//! A version of a tile as it is stored: the list of all that is in it, and what may be in one, see `docs/server.md`.
//!
//! Tiles go to everybody, so [`Manifest::check`] says what is allowed, not what is forbidden: each kind of thing has its own fields, and nothing
//! else. The server writes such a list too, when it converts one of [`crate::old`].

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::{Blob, LARGEST_BLOB, Sha};
use crate::grid::Place;
use crate::signs;

pub const FORMAT: &str = "groningen-tile-4";
/// Of a list, unpacked.
pub const LARGEST_LIST: u64 = 64 << 20;
/// Bytes in a field.
const LONGEST_TEXT: usize = 300;
/// Texts in a field that is a list of them.
const MOST_TEXTS: usize = 32;
/// What a tile may bring along.
pub const PICTURES: [&str; 4] = ["dds", "png", "jpg", "jpeg"];
/// Models in it are automatic ground, which every program lays itself.
pub const AUTOMATIC: &str = "art/automatic_ground/";
/// The same for the models of signs and their materials: every program makes them from the designs that it knows.
pub const AUTOMATIC_SIGNS: &str = "art/automatic_signs/";
/// Detail number of hidden collision geometry.
pub const COLLISION_DETAIL: i32 = -1;
/// The parking places, among the JSON files of the map.
pub const PARKING: &str = "parking.json";
/// The names in the streets, among the same.
pub const LABELS: &str = "labels.json";
const MOST_PLANS: usize = 8;
const LONGEST_PLAN_NAME: usize = 32;

pub type Fields = Map<String, Value>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub tile: Place,
    /// For other programs; this one computes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<[[f64; 2]; 4]>,
    pub packs: BTreeMap<Sha, Pack>,
    pub objects: Vec<Item>,
    pub shapes: BTreeMap<Arc<str>, Model>,
    pub materials: BTreeMap<Arc<str>, Fields>,
    /// Path in the map -> picture.
    pub files: BTreeMap<String, Stored>,
    /// Name of a JSON file of the map -> the part of it that lies here.
    pub loose: BTreeMap<String, Value>,
    /// What parts of the tile were made from, by name: the models that came out of it are in the tile too.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plans: Plans,
}

pub type Plans = BTreeMap<String, Plan>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pack {
    pub size: u64,
    /// Unpacked.
    pub raw: u64,
    /// Other tiles use it too, so it stays as it is when this one uses little of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: u64,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "str::is_empty")]
    pub group: Arc<str>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub pos: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rot: Option<[f64; 9]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<Arc<str>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<[f64; 4]>,
    pub fields: Fields,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub blob: Sha,
    pub at: u64,
    pub vertices: u32,
    pub indices: u32,
    pub parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
}

/// Triangles of one material inside one node of a model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub node: String,
    /// The part is drawn when the model covers at least this many pixels.
    pub detail: i32,
    pub material: String,
    pub first_vertex: u32,
    pub vertex_count: u32,
    pub first_index: u32,
    pub index_count: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stored {
    pub blob: Sha,
    pub size: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zstd: bool,
}

/// Its content is not looked at here: which program knows a format decides that itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub format: String,
    pub blob: Sha,
    pub size: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zstd: bool,
}

/// What a thing in the map is. Saved projects have the number of each in this list, so new ones go at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Model,
    /// Where cars drive: a line with a width, that is not drawn.
    Road,
    Water,
    SpotLight,
    PointLight,
    /// Where one who opens the map begins.
    Start,
    /// Says something about all things of that group.
    Group,
    Sky,
    Sun,
    Fog,
    Clouds,
    /// Flat ground without end.
    Plane,
    /// What a traffic light means for traffic: where it stands, which way it faces and where one stops for it.
    Signal,
    /// A sign: which design it has is on the server, see [`crate::signs`].
    Sign,
}

impl Kind {
    pub const ALL: [Self; 14] = [
        Self::Model,
        Self::Road,
        Self::Water,
        Self::SpotLight,
        Self::PointLight,
        Self::Start,
        Self::Group,
        Self::Sky,
        Self::Sun,
        Self::Fog,
        Self::Clouds,
        Self::Plane,
        Self::Signal,
        Self::Sign,
    ];
    /// The others are only in `base`.
    pub const IN_TILES: [Self; 8] =
        [Self::Model, Self::Road, Self::Water, Self::SpotLight, Self::PointLight, Self::Start, Self::Signal, Self::Sign];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Road => "road",
            Self::Water => "water",
            Self::SpotLight => "spot_light",
            Self::PointLight => "point_light",
            Self::Start => "start",
            Self::Group => "group",
            Self::Sky => "sky",
            Self::Sun => "sun",
            Self::Fog => "fog",
            Self::Clouds => "clouds",
            Self::Plane => "plane",
            Self::Signal => "signal",
            Self::Sign => "sign",
        }
    }

    pub fn fields(self) -> &'static [Field] {
        use Holds::*;
        match self {
            Self::Model => const {
                &[
                    KEY,
                    field("collision", One(&["none", "simple", "mesh"])),
                    field("night_glow", Numbers(3)),
                    field("signal", Text),
                    field("color", Numbers(3)),
                    field("color_2", Numbers(3)),
                    field("color_3", Numbers(3)),
                ]
            }
            Self::Road => const {
                &[
                    KEY,
                    field("drivability", Number),
                    field("speed_limit", Number),
                    field("lanes_left", Number),
                    field("lanes_right", Number),
                    field("one_way", Flag),
                    field("gated", Flag),
                    field("material", Text),
                    field("signals", Texts),
                ]
            }
            Self::Signal => const {
                &[KEY, field("signal", Text), field("stop", Numbers(3)), field("road", Text)]
            }
            Self::Sign => const {
                &[
                    KEY,
                    field("design", Design),
                    field("values", Values),
                    field("posts", One(&["design", "none"])),
                    field("height", Number),
                ]
            }
            Self::Water => const {
                &[
                    KEY,
                    field("color", Numbers(3)),
                    field("underwater_color", Numbers(3)),
                    field("clarity", Number),
                    field("waves", Number),
                    field("ripples", Number),
                    field("foam", Number),
                    field("reflectivity", Number),
                ]
            }
            Self::SpotLight => const {
                &[
                    KEY,
                    field("color", Numbers(3)),
                    field("brightness", Number),
                    field("intensity", Number),
                    field("range", Number),
                    field("inner_angle", Number),
                    field("outer_angle", Number),
                    field("shadows", Flag),
                    ON,
                ]
            }
            Self::PointLight => const {
                &[
                    KEY,
                    field("color", Numbers(3)),
                    field("brightness", Number),
                    field("intensity", Number),
                    field("radius", Number),
                    field("shadows", Flag),
                    ON,
                ]
            }
            Self::Start => const { &[KEY] },
            Self::Group => const { &[KEY, field("automatic_ground", Text)] },
            Self::Sky => const {
                &[
                    KEY,
                    field("brightness", Number),
                    field("shadow_distance", Number),
                    field("scattering", Number),
                ]
            }
            Self::Sun => const {
                &[
                    KEY,
                    field("latitude", Number),
                    field("longitude", Number),
                    field("axis_tilt", Number),
                    field("time", Number),
                ]
            }
            Self::Fog => const {
                &[
                    KEY,
                    field("color", Numbers(3)),
                    field("density", Number),
                    field("height", Number),
                    field("visible_distance", Number),
                ]
            }
            Self::Clouds => const {
                &[
                    KEY,
                    field("color", Numbers(3)),
                    field("coverage", Number),
                    field("height", Number),
                    field("wind_speed", Number),
                ]
            }
            Self::Plane => const { &[KEY, field("material", Text), field("picture_size", Number)] },
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let found = Self::ALL.into_iter().find(|k| k.as_str() == text);
        found.ok_or_else(|| format!("there is no kind {text:?}; there are {}", names(Self::ALL.map(Self::as_str))))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub name: &'static str,
    pub holds: Holds,
}

#[derive(Clone, Copy, Debug)]
pub enum Holds {
    Number,
    Flag,
    /// So many numbers. Colours are red, green and blue from 0 to 1.
    Numbers(usize),
    One(&'static [&'static str]),
    Text,
    Texts,
    /// Path of one in the map.
    Picture,
    /// Name of a design of signs.
    Design,
    /// What a sign fills in, by the names of the inputs of its design.
    Values,
}

const fn field(name: &'static str, holds: Holds) -> Field {
    Field { name, holds }
}

/// Which thing this is for the build file that made it: a next build of the same file finds it again.
pub const KEY_FIELD: &str = "key";
const KEY: Field = field(KEY_FIELD, Holds::Text);
const ON: Field = field("on", Holds::One(&["night", "always", "never"]));

pub const MATERIAL: &[Field] = {
    use Holds::*;
    &[
        field("color", Numbers(4)),
        field("opacity", Number),
        field("color_map", Picture),
        field("opacity_map", Picture),
        field("normal_map", Picture),
        field("normal_strength", Number),
        field("roughness", Number),
        field("roughness_map", Picture),
        field("metallic", Number),
        field("metallic_map", Picture),
        field("coat", Number),
        field("coat_roughness", Number),
        field("coat_map", Picture),
        field("detail_scale", Numbers(2)),
        field("detail_color_map", Picture),
        field("detail_color_strength", Number),
        field("detail_normal_map", Picture),
        field("detail_normal_strength", Number),
        field("detail_roughness_map", Picture),
        field("detail_roughness_strength", Number),
        field("detail_opacity_map", Picture),
        field("detail_opacity_strength", Number),
        field("cutoff", Number),
        field("blend", One(&["alpha", "premultiplied", "add"])),
        field("depth_write", Flag),
        field("two_sided", Flag),
        field("shadows", Flag),
        field("mirrors_sky", Flag),
        field("surface", Text),
        field("glow", Flag),
        field("glow_color", Numbers(3)),
        field("glow_nits", Number),
        field("glow_map", Picture),
        field("glow_by_object", Flag),
        field("color_by_object", Flag),
        field("color_by_object_map", Picture),
    ]
};

fn names(list: impl IntoIterator<Item = &'static str>) -> String {
    list.into_iter().collect::<Vec<_>>().join(", ")
}

impl Holds {
    fn fits(self, v: &Value) -> bool {
        let number = |v: &Value| v.as_f64().is_some_and(|n| n.abs() < 1e7);
        let text = |v: &Value| {
            let good = |s: &str| s.len() <= LONGEST_TEXT && !s.chars().any(char::is_control);
            v.as_str().is_some_and(good)
        };
        match self {
            Self::Number => number(v),
            Self::Flag => v.is_boolean(),
            Self::Numbers(n) => v.as_array().is_some_and(|a| a.len() == n && a.iter().all(number)),
            Self::One(of) => v.as_str().is_some_and(|s| of.contains(&s)),
            Self::Text => text(v),
            Self::Texts => v.as_array().is_some_and(|a| a.len() <= MOST_TEXTS && a.iter().all(text)),
            Self::Picture => text(v) && v.as_str().is_some_and(is_picture),
            Self::Design => v.as_str().is_some_and(|s| signs::check_name(s).is_ok()),
            Self::Values => signs::Values::deserialize(v).is_ok_and(|v| signs::check_values(&v).is_ok()),
        }
    }
}

impl fmt::Display for Holds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number => f.write_str("a number"),
            Self::Flag => f.write_str("true or false"),
            Self::Numbers(n) => write!(f, "a list of {n} numbers"),
            Self::One(of) => write!(f, "one of {}", names(of.iter().copied())),
            Self::Text => write!(f, "a text of at most {LONGEST_TEXT} bytes"),
            Self::Texts => write!(f, "a list of at most {MOST_TEXTS} texts of at most {LONGEST_TEXT} bytes"),
            Self::Picture => f.write_str("the path of a picture in the map, such as art/generated/tex/brick.png"),
            Self::Design => f.write_str("the name of a design of signs, such as street-name"),
            Self::Values => write!(
                f,
                "at most {} numbers or texts of at most {} characters, by the names of the inputs of the design",
                signs::MOST_INPUTS,
                signs::LONGEST_VALUE
            ),
        }
    }
}

fn check_fields(known: &[Field], fields: &Fields, what: &str) -> Result<(), String> {
    for (key, value) in fields {
        let Some(field) = known.iter().find(|f| f.name == key) else {
            return Err(format!("{what} has no field {key:?}; it has {}", names(known.iter().map(|f| f.name))));
        };
        if !field.holds.fits(value) {
            return Err(format!("the field {key} of {what} is {}", field.holds));
        }
    }
    Ok(())
}

/// Whether a thing may be in this tile.
pub fn check_object(place: Place, kind: Kind, name: &str, fields: &Fields) -> Result<(), String> {
    if place != Place::Base && !Kind::IN_TILES.contains(&kind) {
        return Err(format!("a tile holds no {kind}; only {}", names(Kind::IN_TILES.map(Kind::as_str))));
    }
    check_name(name)?;
    check_fields(kind.fields(), fields, &format!("a {kind}"))
}

pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let plain = |c: char| c.is_alphanumeric() || " _-.".contains(c);
    match name.chars().all(plain) {
        true => Ok(()),
        false => Err("a name holds letters, digits, spaces, `_`, `-` and `.`".into()),
    }
}

pub fn check_material(name: &str, fields: &Fields) -> Result<(), String> {
    check_fields(MATERIAL, fields, "a material").map_err(|e| format!("material {name}: {e}"))
}

/// A path that stays in the map and names a picture.
pub fn is_picture(name: &str) -> bool {
    let plain = |p: &str| !p.is_empty() && !p.starts_with('.') && !p.contains(['\\', ':', '\0']);
    let end = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    name.split('/').all(plain) && end.is_some_and(|e| PICTURES.contains(&&*e))
}

/// Whether a path in the map is one of its JSON files. Hidden ones are notes of a program.
pub fn is_loose(name: &str) -> bool {
    name.ends_with(".json") && !name.starts_with('.') && !name.contains(['/', '\\', ':'])
}

/// The format of a list, whether this program knows it or not. None when it is no list.
pub fn format_of(list: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Head {
        format: String,
    }
    serde_json::from_slice(list).map(|h: Head| h.format).ok()
}

impl Manifest {
    /// Reads and checks one. `place` is the tile it was given out as.
    pub fn read(list: &[u8], place: Place) -> Result<Self, String> {
        match format_of(list) {
            Some(f) if f != FORMAT => return Err(format!("it has the format {f:?}; a newer version of this program may read it")),
            _ => {}
        }
        let m: Self = serde_json::from_slice(list).map_err(|e| format!("its list cannot be read: {e}"))?;
        m.check(place)?;
        Ok(m)
    }

    /// All files it needs.
    pub fn blobs(&self) -> Vec<Blob> {
        let packs = self.packs.iter().map(|(s, p)| (s, p.size));
        let files = self.files.values().map(|f| (&f.blob, f.size));
        let plans = self.plans.values().map(|p| (&p.blob, p.size));
        let all: BTreeMap<&Sha, u64> = packs.chain(files).chain(plans).collect();
        let blob = |(s, size): (&Sha, u64)| Blob { sha256: s.clone(), size };
        all.into_iter().map(blob).collect()
    }

    /// Whether it holds nothing that a tile may not have. `place` is the tile it was given out as.
    pub fn check(&self, place: Place) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("it has the format {:?}", self.format));
        }
        if self.tile != place {
            return Err(format!("it is the list of {}", self.tile));
        }
        if let Some(f) = self.files.keys().find(|f| !is_picture(f)) {
            return Err(format!("the file {f:?} is not a picture of the map"));
        }
        for (name, model) in &self.shapes {
            if name.starts_with(AUTOMATIC) {
                return Err(format!("the model {name} is automatic ground, which belongs to no tile"));
            }
            let materials = model.parts.iter().map(|p| &*p.material);
            if let Some(name) = materials.chain([&**name]).find(|n| n.starts_with(AUTOMATIC_SIGNS)) {
                return Err(format!("{name} is of a sign, which the program makes itself: it belongs to no tile"));
            }
            if !self.packs.contains_key(&model.blob) {
                return Err(format!("the model {name} is in no pack"));
            }
        }
        for o in &self.objects {
            self.check_item(place, o).map_err(|e| format!("object {}: {e}", o.id))?;
        }
        for (name, material) in &self.materials {
            if name.starts_with(AUTOMATIC_SIGNS) {
                return Err(format!("the material {name} is of a sign, which the program makes itself: it belongs to no tile"));
            }
            check_material(name, material)?;
        }
        for (name, part) in &self.loose {
            if !is_loose(name) {
                return Err(format!("the file {name:?} does not belong in a map"));
            }
            if [PARKING, LABELS].contains(&&**name) && !part.is_array() {
                return Err(format!("{name} is no list"));
            }
        }
        self.check_plans()
    }

    fn check_item(&self, place: Place, o: &Item) -> Result<(), String> {
        let numbers = o.pos.iter().chain(o.rot.iter().flatten()).chain(o.scale.iter().flatten());
        let mut numbers = numbers.chain(o.nodes.iter().flatten());
        if !numbers.all(|n| n.is_finite() && n.abs() < 1e7) {
            return Err("it has impossible numbers".into());
        }
        if o.kind == Kind::Sign && o.shape.is_some() {
            return Err("it is a sign with a model, but every program makes that itself".into());
        }
        if let Some(name) = o.shape.as_ref().filter(|s| !self.shapes.contains_key(*s)) {
            return Err(format!("its model {name} is not in the tile"));
        }
        check_object(place, o.kind, &o.name, &o.fields)
    }

    fn check_plans(&self) -> Result<(), String> {
        if self.plans.len() > MOST_PLANS {
            return Err(format!("it has more than {MOST_PLANS} plans"));
        }
        let plain = |s: &str| {
            let fits = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b);
            (1..=LONGEST_PLAN_NAME).contains(&s.len()) && s.bytes().all(fits)
        };
        for (name, plan) in &self.plans {
            if !plain(name) || !plain(&plan.format) {
                return Err(format!("the plan {name:?} of the format {:?} has an odd name", plan.format));
            }
            if !(1..=LARGEST_BLOB).contains(&plan.size) {
                return Err(format!("the plan {name} has an impossible size"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fields(v: Value) -> Fields {
        v.as_object().unwrap().clone()
    }

    fn list() -> Value {
        json!({"format": FORMAT, "tile": "16984-10641", "packs": {}, "objects": [], "shapes": {}, "materials": {}, "files": {}, "loose": {}})
    }

    fn check(list: Value) -> Result<(), String> {
        let place: Place = "16984-10641".parse().unwrap();
        let m: Manifest = serde_json::from_str(&list.to_string()).map_err(|e| e.to_string())?;
        m.check(place)
    }

    #[test]
    fn every_kind_is_called_what_it_is_written_as() {
        for kind in Kind::ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
            assert_eq!(kind.as_str().parse(), Ok(kind));
        }
        assert!("Model".parse::<Kind>().unwrap_err().contains("spot_light"));
    }

    #[test]
    fn a_thing_has_only_its_own_fields_with_values_that_fit() {
        let place: Place = "16984-10641".parse().unwrap();
        let ok = |kind, name, v| check_object(place, kind, name, &fields(v));
        ok(Kind::Model, "post 1", json!({"collision": "none", "night_glow": [1, 0.5, 0], "key": "a"})).unwrap();
        ok(Kind::Sign, "", json!({"design": "street-name", "values": {"street": "Herestraat", "way": 90}, "posts": "none"})).unwrap();
        for (kind, name, v) in [
            (Kind::Model, "", json!({"script": "x"})),
            (Kind::Model, "", json!({"Collision": "none"})),
            (Kind::Model, "", json!({"collision": "maybe"})),
            (Kind::Model, "", json!({"night_glow": [1, 2]})),
            (Kind::Model, "", json!({"key": "a\nb"})),
            (Kind::Model, "a\"}) os.exit()", json!({})),
            (Kind::Road, "", json!({"one_way": 1})),
            (Kind::SpotLight, "", json!({"range": "12"})),
            (Kind::SpotLight, "", json!({"range": 1e300})),
            (Kind::Sky, "", json!({})),
            (Kind::Road, "", json!({"signals": "a"})),
            (Kind::Road, "", json!({"signals": [1]})),
            (Kind::Signal, "", json!({"stop": [1, 2]})),
            (Kind::Sign, "", json!({"design": "Street Name"})),
            (Kind::Sign, "", json!({"design": "../street"})),
            (Kind::Sign, "", json!({"values": {"street": ["a"]}})),
            (Kind::Sign, "", json!({"values": {"street": "a\nb"}})),
            (Kind::Sign, "", json!({"values": "a"})),
        ] {
            assert!(ok(kind, name, v.clone()).is_err(), "{kind} {name} {v}");
        }
        assert!(check_object(Place::Base, Kind::Sky, "", &Fields::new()).is_ok());
    }

    #[test]
    fn a_material_names_only_pictures_of_the_map() {
        let ok = |v| check_material("m", &fields(v));
        ok(json!({"color_map": "art/a.color.png", "two_sided": true})).unwrap();
        for path in ["/levels/l/art/a.png", "../a.png", "art/../../a.png", "art//a.png", "C:/a.png", "art/a.lua", "art/.a.png", ""] {
            assert!(ok(json!({"color_map": path})).is_err(), "{path}");
        }
        assert!(ok(json!({"class": "Material"})).is_err());
    }

    #[test]
    fn what_a_program_makes_of_a_sign_is_in_no_tile() {
        let sha = "a".repeat(64);
        let sign = |shape: Value| json!({"id": 1, "kind": "sign", "pos": [0, 0, 0], "rot": null, "scale": null, "shape": shape, "nodes": [], "fields": {}, "group": "", "name": ""});
        let with = |name: &str, material: &str, shape: Value| {
            let mut l = list();
            l["packs"] = json!({sha.clone(): {"raw": 9, "size": 9, "shared": false}});
            let part = json!({"node": "a_a2", "detail": 2, "material": material, "first_vertex": 0, "vertex_count": 3, "first_index": 0, "index_count": 3});
            l["shapes"] = json!({name: {"blob": sha, "at": 0, "vertices": 3, "indices": 3, "parts": [part]}});
            l["objects"] = json!([sign(shape)]);
            check(l)
        };
        let own = format!("{AUTOMATIC_SIGNS}a");
        with("a.dae", "iron", Value::Null).unwrap();
        assert!(with(&own, "iron", Value::Null).unwrap_err().contains("sign"));
        assert!(with("a.dae", &own, Value::Null).unwrap_err().contains("sign"));
        assert!(with("a.dae", "iron", "a.dae".into()).unwrap_err().contains("model"));
        let mut l = list();
        l["materials"] = json!({own: {}});
        assert!(check(l).unwrap_err().contains("sign"));
    }

    #[test]
    fn plans_are_optional_and_have_plain_names_and_sizes() {
        let sha = "a".repeat(64);
        let with = |plans: Value| {
            let mut l = list();
            l["plans"] = plans;
            l
        };
        let good = json!({"ground": {"format": "ground-1", "blob": sha, "size": 9, "zstd": true}});
        check(with(good.clone())).unwrap();
        let m: Manifest = serde_json::from_str(&with(good.clone()).to_string()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap()["plans"], good);
        assert_eq!(m.blobs().len(), 1, "it is a file like the others");

        let none: Manifest = serde_json::from_str(&list().to_string()).unwrap();
        assert!(!serde_json::to_string(&none).unwrap().contains("plans"));
        let many: Fields = (0..=MOST_PLANS).map(|i| (format!("p{i}"), good["ground"].clone())).collect();
        for wrong in [
            json!({"../x": good["ground"]}),
            json!({"": good["ground"]}),
            json!({"x".repeat(33): good["ground"]}),
            json!({"ground": {"format": "Ground 1", "blob": sha, "size": 9}}),
            json!({"ground": {"format": "ground-1", "blob": sha, "size": 0}}),
            json!({"ground": {"format": "ground-1", "blob": sha, "size": LARGEST_BLOB + 1}}),
            json!({"ground": {"format": "ground-1", "blob": "x", "size": 9}}),
            json!({"ground": {"format": "ground-1", "blob": sha, "size": 9, "run": "x"}}),
            json!({"ground": {"blob": sha, "size": 9}}),
            json!([]),
            Value::Object(many),
        ] {
            assert!(check(with(wrong.clone())).is_err(), "{wrong}");
        }
    }
}
