//! The format of before `groningen-tile-2`, when the map was one for the game BeamNG, and what its names are called now. All those names are
//! here and nowhere else.
//!
//! The server converts lists of tiles with it, and the editor project folders. The same goes in, the same comes out: the list that the server
//! makes of a tile is the one that an editor writes that had the tile before.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Number, Value, json};

use crate::api::Sha;
use crate::grid::Place;
use crate::tile::{Fields, Item, KEY_FIELD, Kind, LABELS, Manifest, Model, PARKING, Pack, Part, Stored, check_name, is_picture};

pub const FORMAT: &str = "groningen-tile-1";
/// Name of the map in the paths of its pictures.
pub const LEVEL: &str = "groningen";
/// Files that have another name now.
const OLD_PARKING: &str = "city.sites.json";
const OLD_ABOUT: &str = "info.json";
/// What the map is called and who made it.
pub const ABOUT: &str = "about.json";

/// What one of the JSON files of the map is called now.
pub fn file_name(old: &str) -> &str {
    match old {
        OLD_PARKING => PARKING,
        OLD_ABOUT => ABOUT,
        other => other,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldManifest {
    format: String,
    tile: Place,
    outline: Option<[[f64; 2]; 4]>,
    packs: BTreeMap<Sha, Pack>,
    objects: Vec<OldItem>,
    shapes: BTreeMap<Arc<str>, OldModel>,
    materials: BTreeMap<Arc<str>, Value>,
    files: BTreeMap<String, Stored>,
    loose: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldItem {
    id: u64,
    class: String,
    group: String,
    #[serde(default)]
    name: String,
    pos: [f64; 3],
    rot: Option<[f64; 9]>,
    scale: Option<[f64; 3]>,
    shape: Option<Arc<str>>,
    #[serde(default)]
    nodes: Vec<[f64; 4]>,
    fields: Fields,
}

/// Whether it has collision geometry follows from its parts, and the distant picture was a node of the game.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OldModel {
    blob: Sha,
    at: u64,
    vertices: u32,
    indices: u32,
    parts: Vec<Part>,
    #[serde(default, rename = "collision_node")]
    _collision_node: bool,
    #[serde(default)]
    billboard: Option<String>,
    script: Option<String>,
}

impl From<OldModel> for Model {
    fn from(m: OldModel) -> Self {
        let OldModel { blob, at, vertices, indices, parts, script, .. } = m;
        Self { blob, at, vertices, indices, parts, script }
    }
}

const CLASSES: [&str; 9] =
    ["TSStatic", "DecalRoad", "River", "MeshRoad", "WaterBlock", "WaterPlane", "SpotLight", "PointLight", "SpawnSphere"];
/// Parts of the names of fields that hold code, or say what is spawned or read. In `base`, which admins make, only the first four.
const NOT_FIELDS: [&str; 7] = ["script", "command", "function", "lua", "class", "spawn", "file"];
const LARGEST_FIELDS: usize = 16 << 10;

fn no_code(key: &str, words: &[&str]) -> Result<(), String> {
    let low = key.to_ascii_lowercase();
    match words.iter().any(|w| low.contains(w)) {
        true => Err(format!("the field {key} cannot be used: the game may run it, or read a file by it")),
        false => Ok(()),
    }
}

/// What a tile could hold. Looked at before anything is translated, so that what was refused then does not become something harmless now.
fn harmless(place: Place, o: &OldItem) -> Result<(), String> {
    let words = match place {
        Place::Base => &NOT_FIELDS[..4],
        Place::At(_) => &NOT_FIELDS[..],
    };
    if place != Place::Base && !CLASSES.contains(&&*o.class) {
        return Err(format!("a tile holds no {}; only {}", o.class, CLASSES.join(", ")));
    }
    check_name(&o.name)?;
    o.fields.keys().try_for_each(|k| no_code(k, words))?;
    if serde_json::to_string(&o.fields).map_or(usize::MAX, |t| t.len()) > LARGEST_FIELDS {
        return Err(format!("it has more than {} KB of fields", LARGEST_FIELDS >> 10));
    }
    Ok(())
}

fn harmless_material(name: &str, material: &Value) -> Result<(), String> {
    let fields = material.as_object().ok_or_else(|| format!("the material {name} is no object"))?;
    if fields.get("class").is_some_and(|c| c != "Material") {
        return Err(format!("the material {name} is not of the class Material"));
    }
    fields.keys().try_for_each(|k| no_code(k, &NOT_FIELDS[..4])).map_err(|e| format!("material {name}: {e}"))
}

/// What did not go along, and how often.
#[derive(Debug, Default, PartialEq)]
pub struct Left {
    /// Only the game did something with it: nothing here ever looked different by it.
    pub meaningless: BTreeMap<String, usize>,
    /// Nobody knows here what it is.
    pub unknown: BTreeMap<String, usize>,
}

impl Left {
    fn meaningless(&mut self, what: impl Into<String>) {
        *self.meaningless.entry(what.into()).or_default() += 1;
    }

    fn unknown(&mut self, what: impl Into<String>) {
        *self.unknown.entry(what.into()).or_default() += 1;
    }

    pub fn add(&mut self, other: Self) {
        for (to, from) in [(&mut self.meaningless, other.meaningless), (&mut self.unknown, other.unknown)] {
            from.into_iter().for_each(|(what, n)| *to.entry(what).or_default() += n);
        }
    }
}

/// `a, b (3 times) and 4 more`
pub fn listed(what: &BTreeMap<String, usize>) -> String {
    const MOST: usize = 12;
    let one = |(what, n): (&String, &usize)| if *n == 1 { what.clone() } else { format!("{what} ({n} times)") };
    let mut all = what.iter().take(MOST).map(one).collect::<Vec<_>>().join(", ");
    if what.len() > MOST {
        all += &format!(" and {} more", what.len() - MOST);
    }
    all
}

/// The format after that one: as the current one, but without signs, signals and the list of them on a road.
pub const SECOND: &str = "groningen-tile-2";

/// The one after that: without signs.
pub const THIRD: &str = "groningen-tile-3";

/// Reads a list in any format of before and gives it in the current one. `place` is the tile it was given out as.
pub fn any(list: &[u8], place: Place) -> Result<(Manifest, Left), String> {
    match crate::tile::format_of(list).as_deref() {
        Some(format @ (SECOND | THIRD)) => same(list, place, format == SECOND).map(|m| (m, Left::default())),
        _ => tile(list, place),
    }
}

/// Later formats only added something.
fn same(list: &[u8], place: Place, second: bool) -> Result<Manifest, String> {
    let mut m: Manifest = serde_json::from_slice(list).map_err(|e| format!("it cannot be read: {e}"))?;
    let newer = |o: &Item| o.kind == Kind::Sign || second && (o.kind == Kind::Signal || o.fields.contains_key("signals"));
    if let Some(o) = m.objects.iter().find(|o| newer(o)) {
        return Err(format!("object {} has what its format did not have yet", o.id));
    }
    m.format = crate::tile::FORMAT.into();
    m.check(place)?;
    Ok(m)
}

/// Reads a list in the old format and gives it in the new one, as far as [`Left`] says. `place` is the tile it was given out as.
pub fn tile(list: &[u8], place: Place) -> Result<(Manifest, Left), String> {
    let old: OldManifest = serde_json::from_slice(list).map_err(|e| format!("it cannot be read: {e}"))?;
    if old.format != FORMAT {
        return Err(format!("it has the format {:?}", old.format));
    }
    if old.tile != place {
        return Err(format!("it is the list of {}", old.tile));
    }
    for o in &old.objects {
        harmless(place, o).map_err(|e| format!("object {}: {e}", o.id))?;
    }
    for (name, material) in &old.materials {
        harmless_material(name, material)?;
    }
    let mut now = Translation::of(LEVEL);
    let mut objects = Vec::with_capacity(old.objects.len());
    for o in old.objects {
        let Some(new) = now.object(&o.class, &o.group, &o.name, o.fields) else { continue };
        let OldItem { id, pos, rot, scale, shape, nodes, .. } = o;
        let Thing { kind, group, name, fields } = new;
        objects.push(Item { id, kind, group: group.into(), name, pos, rot, scale, shape, nodes, fields });
    }
    for _ in old.shapes.values().filter(|m| m.billboard.is_some()) {
        now.left.meaningless("the distant picture of a model");
    }
    let materials = old.materials.iter().map(|(k, m)| (k.clone(), now.material(m))).collect();
    let loose = old.loose.iter().filter_map(|(k, v)| now.loose(k, v)).collect();
    let new = Manifest {
        format: crate::tile::FORMAT.into(),
        tile: old.tile,
        outline: old.outline,
        packs: old.packs,
        objects,
        shapes: old.shapes.into_iter().map(|(k, m)| (k, m.into())).collect(),
        materials,
        files: old.files,
        loose,
        plans: BTreeMap::new(),
    };
    new.check(place)?;
    Ok((new, now.left))
}

/// An object under its new names.
#[derive(Debug, PartialEq)]
pub struct Thing {
    pub kind: Kind,
    pub group: String,
    pub name: String,
    pub fields: Fields,
}

/// Where a field goes.
enum To {
    Is(&'static str, Value),
    /// Did nothing outside the game.
    Nothing,
    Unknown,
}

fn is(name: &'static str, v: Option<Value>) -> To {
    v.map_or(To::Unknown, |v| To::Is(name, v))
}

/// Some were written as text.
fn number(v: &Value) -> Option<Value> {
    match v {
        Value::Number(_) => Some(v.clone()),
        Value::String(s) => Some(Value::Number(s.trim().parse::<Number>().ok()?)),
        _ => None,
    }
}

fn truth(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match &*s.to_ascii_lowercase() {
            "1" | "true" => Some(true),
            "0" | "false" | "" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_f64().map(|n| n != 0.0),
        _ => None,
    }
}

fn flag(v: &Value) -> Option<Value> {
    truth(v).map(Value::Bool)
}

fn text(v: &Value) -> Option<Value> {
    v.is_string().then(|| v.clone())
}

fn round(v: f64, per: f64) -> f64 {
    // Without a minus in front of zero.
    (v * per).round() / per + 0.0
}

/// A list of numbers, or a text with them.
fn numbers(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Array(a) => a.iter().map(|n| n.is_number().then(|| n.clone())).collect(),
        Value::String(s) => s.split_whitespace().map(|n| Some(Value::Number(n.parse().ok()?))).collect(),
        _ => None,
    }
}

/// Without a fourth number, how opaque it is.
fn colour(v: &Value) -> Option<Value> {
    let mut all = numbers(v).filter(|n| (3..=4).contains(&n.len()))?;
    all.truncate(3);
    Some(all.into())
}

/// The same for one that counts to 255.
fn colour_of_bytes(v: &Value) -> Option<Value> {
    let all = numbers(v).filter(|n| (3..=4).contains(&n.len()))?;
    let part = |n: &Value| Some(json!(round(n.as_f64()? / 255.0, 1e6)));
    all[..3].iter().map(part).collect::<Option<Vec<_>>>().map(Value::from)
}

const TOP: &str = "main/MissionGroup";

fn group(old: &str) -> String {
    let below = |of: &str| old.strip_prefix(of).filter(|r| r.is_empty() || r.starts_with('/'));
    if below("main/MissionGroup/PlayerDropPoints").is_some_and(str::is_empty) {
        return "start".into();
    }
    let rest = below("main/MissionGroup/generated").or_else(|| below(TOP)).or_else(|| below("main"));
    rest.map_or(old, |r| r.trim_start_matches('/')).to_owned()
}

/// Fields that every object could have.
const OF_ALL: [&str; 7] = ["_no_position", "__parent", "enabled", "annotation", "canSave", "canSaveDynamicFields", "dynamic"];
const OF_SKY: [&str; 19] = [
    "nightCubemap",
    "flareType",
    "flareScale",
    "ambientScaleGradientFile",
    "colorizeGradientFile",
    "fogScaleGradientFile",
    "nightFogGradientFile",
    "nightGradientFile",
    "sunScaleGradientFile",
    "texSize",
    "moonMat",
    "moonEnabled",
    "moonScale",
    "sunSize",
    "exposure",
    "rayleighScattering",
    "shadowSoftness",
    "logWeight",
    "overDarkFactor",
];
const OF_ROAD: [&str; 12] = [
    "improvedSpline",
    "overObjects",
    "autoLanes",
    "useSubdivisions",
    "breakAngle",
    "textureLength",
    "renderPriority",
    "startEndFade",
    "smoothness",
    "detail",
    "decalBias",
    "distanceFade",
];
const OF_WATER: [&str; 14] = [
    "wetDepth",
    "viscosity",
    "wetDarkening",
    "waterFogDensity",
    "waterFogDensityOffset",
    "gridSize",
    "depthGradientMax",
    "depthGradientTex",
    "rippleTex",
    "foamTex",
    "fullReflect",
    "fresnelBias",
    "fresnelPower",
    "specularPower",
];
const OF_ABOUT: [&str; 15] = [
    "previews",
    "size",
    "biome",
    "roads",
    "suitablefor",
    "features",
    "supportsTraffic",
    "supportsTimeOfDay",
    "defaultSpawnPointName",
    "spawnPoints",
    "country",
    "length",
    "width",
    "isAuxiliary",
    "localUnits",
];

fn field(kind: Kind, key: &str, v: &Value) -> To {
    let meaningless = |list: &[&str]| if list.contains(&key) { To::Nothing } else { To::Unknown };
    if key == "persistentId" {
        return is(KEY_FIELD, text(v));
    }
    if OF_ALL.contains(&key) {
        return To::Nothing;
    }
    match (kind, key) {
        // `Collision Mesh` is the geometry that a model has for this, the others are what one sees of it.
        (Kind::Model, "collisionType") => match v.as_str() {
            Some("None") => To::Is("collision", "none".into()),
            Some("Collision Mesh") => To::Is("collision", "simple".into()),
            Some("Visible Mesh" | "Visible Mesh Final") => To::Is("collision", "mesh".into()),
            _ => To::Unknown,
        },
        (Kind::Model, "signalInstance") => is("signal", text(v)),
        (Kind::Model, "instanceColor" | "instanceColor1" | "instanceColor2") => {
            let new = match key {
                "instanceColor" => "color",
                "instanceColor1" => "color_2",
                _ => "color_3",
            };
            match colour(v) {
                Some(c) if c.as_array().is_some_and(|c| c.iter().all(|n| n.as_f64() == Some(0.0))) => To::Nothing,
                c => is(new, c),
            }
        }
        (Kind::Model, _) => meaningless(&["useInstanceRenderData", "decalType", "allowPlayerStep", "meshCulling", "originSort"]),

        (Kind::Road, "material") if v == "road_invisible" => To::Nothing,
        (Kind::Road | Kind::Plane, "material") => is("material", text(v)),
        (Kind::Road, "drivability") => is("drivability", number(v)),
        (Kind::Road, "speedLimit") => is("speed_limit", number(v)),
        (Kind::Road, "lanesLeft") => is("lanes_left", number(v)),
        (Kind::Road, "lanesRight") => is("lanes_right", number(v)),
        (Kind::Road, "oneWay") => is("one_way", flag(v)),
        (Kind::Road, "gatedRoad") => is("gated", flag(v)),
        (Kind::Road, _) => meaningless(&OF_ROAD),

        (Kind::Water, "baseColor") => is("color", colour_of_bytes(v)),
        (Kind::Water, "underwaterColor") => is("underwater_color", colour_of_bytes(v)),
        (Kind::Water, "clarity") => is("clarity", number(v)),
        (Kind::Water, "overallWaveMagnitude") => is("waves", number(v)),
        (Kind::Water, "overallRippleMagnitude") => is("ripples", number(v)),
        (Kind::Water, "overallFoamOpacity") => is("foam", number(v)),
        (Kind::Water, "reflectivity") => is("reflectivity", number(v)),
        (Kind::Water, _) => meaningless(&OF_WATER),

        (Kind::SpotLight, "innerAngle") => is("inner_angle", number(v)),
        (Kind::SpotLight, "outerAngle") => is("outer_angle", number(v)),
        (Kind::SpotLight, "range") => is("range", number(v)),
        (Kind::PointLight, "radius") => is("radius", number(v)),
        (Kind::SpotLight | Kind::PointLight, "color") => is("color", colour(v)),
        (Kind::SpotLight | Kind::PointLight, "brightness") => is("brightness", number(v)),
        (Kind::SpotLight | Kind::PointLight, "intensity") => is("intensity", number(v)),
        (Kind::SpotLight | Kind::PointLight, "castShadows") => is("shadows", flag(v)),
        (Kind::SpotLight | Kind::PointLight, _) => {
            meaningless(&["flareType", "flareScale", "attenuationRatio", "shadowType", "texSize", "priority"])
        }

        (Kind::Start, _) => meaningless(&["spawnDatablock", "spawnClass", "sphereWeight", "dataBlock", "radius", "autoSpawn"]),
        (Kind::Group, "automaticGround") => is("automatic_ground", text(v)),
        (Kind::Group, _) => To::Unknown,

        (Kind::Sky, "skyBrightness") => is("brightness", number(v)),
        (Kind::Sky, "shadowDistance") => is("shadow_distance", number(v)),
        (Kind::Sky, "mieScattering") => is("scattering", number(v)),
        (Kind::Sky, _) => meaningless(&OF_SKY),
        (Kind::Sun, "latitude") => is("latitude", number(v)),
        (Kind::Sun, "longitude") => is("longitude", number(v)),
        (Kind::Sun, "axisTilt") => is("axis_tilt", number(v)),
        (Kind::Sun, "time") => is("time", number(v)),
        (Kind::Sun, _) => meaningless(&["version", "play", "startTime", "dayScale", "nightScale", "dayLength"]),
        (Kind::Fog, "fogColor") => is("color", colour(v)),
        (Kind::Fog, "fogDensity") => is("density", number(v)),
        (Kind::Fog, "fogAtmosphereHeight") => is("height", number(v)),
        (Kind::Fog, "visibleDistance") => is("visible_distance", number(v)),
        (Kind::Fog, _) => meaningless(&["canvasClearColor", "globalEnviromentMap", "gravity", "nearClip", "fogDensityOffset"]),
        (Kind::Clouds, "baseColor") => is("color", colour(v)),
        (Kind::Clouds, "coverage") => is("coverage", number(v)),
        (Kind::Clouds, "height") => is("height", number(v)),
        (Kind::Clouds, "windSpeed") => is("wind_speed", number(v)),
        (Kind::Clouds, _) => meaningless(&["Textures", "texture", "exposure"]),
        (Kind::Plane | Kind::Signal | Kind::Sign, _) => To::Unknown,
    }
}

/// Of a material as a whole.
const OF_MATERIAL: [&str; 9] =
    ["name", "mapTo", "internalName", "class", "version", "annotation", "persistentId", "activeLayers", "materialTag0"];

enum Holds {
    Number,
    Flag,
    Colour,
    Pair,
    Picture,
}

const OF_STAGE: [(&str, &str, Holds); 29] = [
    ("opacityFactor", "opacity", Holds::Number),
    ("baseColorMap", "color_map", Holds::Picture),
    ("opacityMap", "opacity_map", Holds::Picture),
    ("normalMap", "normal_map", Holds::Picture),
    ("normalMapStrength", "normal_strength", Holds::Number),
    ("roughnessFactor", "roughness", Holds::Number),
    ("roughnessMap", "roughness_map", Holds::Picture),
    ("metallicFactor", "metallic", Holds::Number),
    ("metallicMap", "metallic_map", Holds::Picture),
    ("clearCoatFactor", "coat", Holds::Number),
    ("clearCoatRoughnessFactor", "coat_roughness", Holds::Number),
    ("clearCoatMap", "coat_map", Holds::Picture),
    ("detailScale", "detail_scale", Holds::Pair),
    ("detailMap", "detail_color_map", Holds::Picture),
    ("detailBaseColorMapStrength", "detail_color_strength", Holds::Number),
    ("detailNormalMap", "detail_normal_map", Holds::Picture),
    ("detailNormalMapStrength", "detail_normal_strength", Holds::Number),
    ("roughnessDetailMap", "detail_roughness_map", Holds::Picture),
    ("detailRoughnessMapStrength", "detail_roughness_strength", Holds::Number),
    ("opacityDetailMap", "detail_opacity_map", Holds::Picture),
    ("detailOpacityMapStrength", "detail_opacity_strength", Holds::Number),
    ("emissive", "glow", Holds::Flag),
    ("emissiveFactor", "glow_color", Holds::Colour),
    ("emissiveIntensityNits", "glow_nits", Holds::Number),
    ("emissiveMap", "glow_map", Holds::Picture),
    ("instanceEmissive", "glow_by_object", Holds::Flag),
    ("instanceDiffuse", "color_by_object", Holds::Flag),
    ("colorPaletteMap", "color_by_object_map", Holds::Picture),
    ("useAnisotropic", "", Holds::Flag),
];

/// The class of a model and of a road, for what is no object yet.
pub const MODEL: &str = "TSStatic";
pub const ROAD: &str = "DecalRoad";

/// What a kind was called.
pub fn class_of(kind: Kind) -> &'static str {
    KINDS.iter().find(|c| c.1 == kind).map_or("", |c| c.0)
}

const KINDS: [(&str, Kind); 12] = [
    (MODEL, Kind::Model),
    (ROAD, Kind::Road),
    ("WaterBlock", Kind::Water),
    ("SpotLight", Kind::SpotLight),
    ("PointLight", Kind::PointLight),
    ("SpawnSphere", Kind::Start),
    ("SimGroup", Kind::Group),
    ("ScatterSky", Kind::Sky),
    ("TimeOfDay", Kind::Sun),
    ("LevelInfo", Kind::Fog),
    ("CloudLayer", Kind::Clouds),
    ("GroundPlane", Kind::Plane),
];

/// Turns things of the old format into those of the new one, and remembers what it had to leave out.
pub struct Translation {
    /// `levels/<name>/`; none when the pictures of any level mean those of the map.
    level: Option<String>,
    pub left: Left,
}

impl Translation {
    pub fn of(level: &str) -> Self {
        Self { level: Some(format!("levels/{level}/")), left: Left::default() }
    }

    pub fn of_any_level() -> Self {
        Self { level: None, left: Left::default() }
    }

    fn put(&mut self, of: &str, key: &str, v: &Value, to: To, fields: &mut Fields) {
        match to {
            To::Is(name, v) => drop(fields.insert(name.into(), v)),
            To::Nothing => self.left.meaningless(format!("{key} of a {of}")),
            To::Unknown => {
                let mut v = v.to_string();
                if let Some((cut, _)) = v.char_indices().nth(40) {
                    v.truncate(cut);
                }
                self.left.unknown(format!("{key} = {v} of a {of}"));
            }
        }
    }

    /// None when there is no such thing any more.
    pub fn object(&mut self, class: &str, old_group: &str, name: &str, mut old: Fields) -> Option<Thing> {
        let Some((_, kind)) = KINDS.into_iter().find(|c| c.0 == class) else {
            self.left.unknown(format!("a {class}"));
            return None;
        };
        let (mut group_now, mut name) = (group(old_group), name.to_owned());
        if kind == Kind::Group {
            let whole = format!("{old_group}/{name}");
            let now = group(&whole);
            if now.is_empty() && !old.contains_key("automaticGround") {
                self.left.meaningless(format!("the group {whole}"));
                return None;
            }
            let (above, own) = now.rsplit_once('/').unwrap_or(("", &now));
            (group_now, name) = (above.to_owned(), own.to_owned());
        }
        let mut fields = Fields::new();
        match kind {
            Kind::Model => self.night_glow(&mut old, &mut fields),
            Kind::SpotLight | Kind::PointLight => self.when_on(&mut old, &mut fields),
            Kind::Plane => self.picture_size(&mut old, &mut fields),
            _ => {}
        }
        for (key, v) in &old {
            self.put(class, key, v, field(kind, key, v), &mut fields);
        }
        Some(Thing { kind, group: group_now, name, fields })
    }

    fn night_glow(&mut self, old: &mut Fields, new: &mut Fields) {
        let (on, of) = (old.remove("nightEmissive"), old.remove("nightEmissiveColor"));
        if on.is_none() && of.is_none() {
            return;
        }
        let glows = on.as_ref().map_or(Some(false), truth);
        let to = match glows {
            Some(true) => is("night_glow", of.as_ref().map_or(Some(json!([1, 1, 1])), colour_of_bytes)),
            Some(false) => To::Nothing,
            None => To::Unknown,
        };
        self.put("TSStatic", "nightEmissive", &json!([on, of]), to, new);
    }

    fn when_on(&mut self, old: &mut Fields, new: &mut Fields) {
        let (on, night) = (old.remove("isEnabled"), old.remove("nightLight"));
        if on.is_none() && night.is_none() {
            return;
        }
        let truth_of = |v: &Option<Value>, or: bool| v.as_ref().map_or(Some(or), truth);
        let when = match (truth_of(&night, false), truth_of(&on, true)) {
            (Some(true), Some(_)) => Some("night"),
            (Some(false), Some(true)) => Some("always"),
            (Some(false), Some(false)) => Some("never"),
            _ => None,
        };
        self.put("light", "isEnabled and nightLight", &json!([on, night]), is("on", when.map(Value::from)), new);
    }

    fn picture_size(&mut self, old: &mut Fields, new: &mut Fields) {
        let all = ["squareSize", "scaleU", "scaleV"].map(|k| old.remove(k));
        if all.iter().all(Option::is_none) {
            return;
        }
        let of = |i: usize, or: f64| all[i].as_ref().map_or(Some(or), Value::as_f64);
        let size = || {
            let (side, u, v) = (of(0, 128.0)?, of(1, 1.0)?, of(2, 1.0)?);
            (u == v && u > 0.0).then(|| json!(round(side / u, 1e4)))
        };
        let to = is("picture_size", size());
        self.put("GroundPlane", "squareSize, scaleU and scaleV", &json!(all), to, new);
    }

    pub fn material(&mut self, old: &Value) -> Fields {
        const OF: &str = "Material";
        let mut new = Fields::new();
        let Some(old) = old.as_object() else {
            self.left.unknown("a material that is no object");
            return new;
        };
        let on = |key: &str| old.get(key).is_some_and(|v| truth(v) == Some(true));
        for (key, v) in old {
            let to = match &**key {
                "Stages" => {
                    self.stages(v, &mut new);
                    continue;
                }
                "groundType" => is("surface", v.as_str().map(|s| s.to_lowercase().into())),
                "translucent" if on(key) => match old.get("translucentBlendOp").and_then(Value::as_str) {
                    None | Some("None" | "LerpAlpha") => To::Is("blend", "alpha".into()),
                    Some("PreMulAlpha") => To::Is("blend", "premultiplied".into()),
                    Some("Add" | "AddAlpha") => To::Is("blend", "add".into()),
                    Some(_) => To::Unknown,
                },
                "translucentBlendOp" if on("translucent") => continue,
                "translucentZWrite" if on(key) => To::Is("depth_write", true.into()),
                "translucent" | "translucentBlendOp" | "translucentZWrite" => continue,
                "alphaTest" if on(key) => is("cutoff", old.get("alphaRef").map_or(Some(json!(127)), number)),
                "alphaRef" if on("alphaTest") => continue,
                "alphaTest" => continue,
                "alphaRef" => To::Nothing,
                "doubleSided" if on(key) => To::Is("two_sided", true.into()),
                "doubleSided" => continue,
                "castShadows" if truth(v) == Some(false) => To::Is("shadows", false.into()),
                "castShadows" => continue,
                "dynamicCubemap" if on(key) => To::Is("mirrors_sky", true.into()),
                "dynamicCubemap" => continue,
                "cubemap" if v.is_string() => To::Is("mirrors_sky", true.into()),
                k if OF_MATERIAL.contains(&k) => continue,
                _ => To::Unknown,
            };
            self.put(OF, key, v, to, &mut new);
        }
        new
    }

    fn stages(&mut self, all: &Value, new: &mut Fields) {
        const OF: &str = "Material";
        let Some(all) = all.as_array() else {
            return self.left.unknown("a Material of which Stages is no list");
        };
        let used = |v: &Value| v.as_object().is_none_or(|o| !o.is_empty());
        if all.iter().skip(1).any(used) {
            self.left.unknown("a second layer of a Material");
        }
        let Some(first) = all.first() else { return };
        let Some(first) = first.as_object() else {
            return self.left.unknown("a layer of a Material that is no object");
        };
        for (key, v) in first {
            if key == "baseColorFactor" {
                let colour = numbers(v).filter(|n| (3..=4).contains(&n.len())).map(|mut n| {
                    n.resize(4, json!(1));
                    Value::from(n)
                });
                self.put(OF, key, v, is("color", colour), new);
                continue;
            }
            let Some((_, name, holds)) = OF_STAGE.iter().find(|(old, ..)| old == key) else {
                self.put(OF, key, v, To::Unknown, new);
                continue;
            };
            let to = match holds {
                _ if name.is_empty() => To::Nothing,
                Holds::Number => is(name, number(v)),
                Holds::Flag => match truth(v) {
                    Some(true) => To::Is(name, true.into()),
                    Some(false) => continue,
                    None => To::Unknown,
                },
                Holds::Colour => is(name, colour(v)),
                Holds::Pair => is(name, numbers(v).filter(|n| n.len() == 2).map(Value::from)),
                Holds::Picture => match v.as_str().map(|p| self.picture(p)) {
                    None => To::Unknown,
                    Some(Some(path)) => To::Is(name, path.into()),
                    Some(None) => {
                        self.left.meaningless(format!("{key} of a Material, a picture outside the map"));
                        continue;
                    }
                },
            };
            self.put(OF, key, v, to, new);
        }
    }

    /// The path in the map. None for the game's own pictures, and for anything that leads out of the map: these were never shown.
    fn picture(&self, path: &str) -> Option<String> {
        let rest = path.trim_start_matches('/');
        let local = match rest.strip_prefix("levels/") {
            Some(path) => match &self.level {
                Some(level) => rest.strip_prefix(level)?,
                None => path.split_once('/')?.1,
            },
            None => (!path.starts_with('/')).then_some(path)?,
        };
        is_picture(local).then(|| local.to_owned())
    }

    /// One of the JSON files of the map, or the part of it that lies in a tile. None when nothing of it is left.
    pub fn loose(&mut self, name: &str, old: &Value) -> Option<(String, Value)> {
        match name {
            OLD_PARKING => {
                let places = self.parking(old);
                (!places.is_empty()).then(|| (PARKING.into(), places.into()))
            }
            OLD_ABOUT => {
                let mut new = Fields::new();
                for (key, v) in old.as_object().into_iter().flatten() {
                    match &**key {
                        "title" | "description" | "authors" => drop(new.insert(key.clone(), v.clone())),
                        k if OF_ABOUT.contains(&k) => self.left.meaningless(format!("{key} in {name}")),
                        _ => self.left.unknown(format!("{key} in {name}")),
                    }
                }
                (!new.is_empty()).then(|| (ABOUT.into(), new.into()))
            }
            LABELS | PARKING if !old.is_array() => {
                self.left.unknown(format!("{name}, which is no list"));
                None
            }
            _ => {
                let mut new = old.clone();
                // By which script of the game it was made.
                if new.as_object_mut().is_some_and(|o| o.remove("_doc").is_some()) {
                    self.left.meaningless(format!("_doc in {name}"));
                }
                Some((name.to_owned(), new))
            }
        }
    }

    fn parking(&mut self, old: &Value) -> Vec<Value> {
        let mut places = vec![];
        let Some(old) = old.as_object() else {
            self.left.unknown(format!("{OLD_PARKING}, which is no object"));
            return places;
        };
        for (key, v) in old {
            match (&**key, v) {
                ("parkingSpots", Value::Array(all)) => {
                    for one in all {
                        match one.as_object().and_then(|o| self.place(o)) {
                            Some(p) => places.push(p),
                            None => self.left.unknown("a parking place that is none"),
                        }
                    }
                }
                ("name" | "description" | "dir" | "filename", _) => {}
                ("locations" | "zones", Value::Array(none)) if none.is_empty() => {}
                _ => self.left.unknown(format!("{key} in {OLD_PARKING}")),
            }
        }
        places
    }

    fn place(&mut self, old: &Fields) -> Option<Value> {
        let all = |key: &str, n: usize| numbers(old.get(key)?).filter(|v| v.len() == n);
        let (pos, size) = (all("pos", 3)?, all("scl", 3)?);
        let turn: Vec<f64> = all("rot", 4)?.iter().filter_map(Value::as_f64).collect();
        let [x, y, z, w] = turn[..] else { return None };
        if x.hypot(y) > 1e-3 || z.hypot(w) < 1e-3 {
            return None;
        }
        let mut new = Fields::new();
        if let Some(name) = old.get("name") {
            new.insert("name".into(), name.clone());
        }
        // The file had the inverse of the turn from the place to the world.
        let yaw = round(2.0 * (-z).atan2(w).to_degrees(), 1e4);
        let yaw = if yaw > 180.0 { yaw - 360.0 } else if yaw <= -180.0 { yaw + 360.0 } else { yaw };
        new.extend([("pos".into(), pos.into()), ("size".into(), size.into()), ("yaw".into(), json!(round(yaw, 1e4)))]);
        for (key, v) in old {
            match &**key {
                "name" | "pos" | "scl" | "rot" => {}
                "color" | "oldId" | "spotAmount" | "spotDirection" | "spotOffset" | "spotRotation" => {
                    self.left.meaningless(format!("{key} of a parking place"));
                }
                "isMultiSpot" if v == false => self.left.meaningless(format!("{key} of a parking place")),
                "customFields" => {
                    for (key, v) in v["values"].as_object().into_iter().flatten() {
                        match key == "probability" && v.is_number() {
                            true => drop(new.insert("chance".into(), v.clone())),
                            false => self.left.unknown(format!("{key} of a parking place")),
                        }
                    }
                }
                _ => self.left.unknown(format!("{key} of a parking place")),
            }
        }
        Some(new.into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_tile_of_a_format_in_between_only_gets_the_new_name() {
        let place: Place = "16984-10641".parse().unwrap();
        let list = |format: &str, fields: Value| {
            let road = json!({"id": 1, "kind": "road", "pos": [0, 0, 0], "rot": null, "scale": null, "shape": null, "nodes": [], "fields": fields});
            json!({"format": format, "tile": "16984-10641", "packs": {}, "objects": [road], "shapes": {}, "materials": {}, "files": {}, "loose": {}}).to_string()
        };
        let (new, left) = any(list(SECOND, json!({"one_way": true})).as_bytes(), place).unwrap();
        assert_eq!(new.format, crate::tile::FORMAT);
        assert!(left.unknown.is_empty() && new.objects[0].fields.contains_key("one_way"));
        assert!(any(list(SECOND, json!({"signals": ["a"]})).as_bytes(), place).is_err());

        let (new, _) = any(list(THIRD, json!({"signals": ["a"]})).as_bytes(), place).unwrap();
        assert_eq!(new.format, crate::tile::FORMAT);
        let sign = list(THIRD, json!({})).replace("\"road\"", "\"sign\"");
        assert!(any(sign.as_bytes(), place).is_err(), "its format had no signs yet");
    }

    use super::*;

    fn object(class: &str, group: &str, name: &str, fields: Value) -> (Option<Thing>, Left) {
        let mut t = Translation::of("l");
        let new = t.object(class, group, name, fields.as_object().unwrap().clone());
        (new, t.left)
    }

    /// The new fields, when nothing was unknown.
    fn fields(class: &str, old: Value) -> Value {
        let (new, left) = object(class, "main/MissionGroup/generated/x", "", old);
        assert!(left.unknown.is_empty(), "{left:?}");
        new.unwrap().fields.into()
    }

    fn material(old: Value) -> (Value, Left) {
        let mut t = Translation::of("l");
        let new = t.material(&old);
        (new.into(), t.left)
    }

    fn list(objects: Value) -> Value {
        json!({"format": FORMAT, "tile": "16984-10641", "packs": {}, "objects": objects, "shapes": {}, "materials": {}, "files": {}, "loose": {}})
    }

    fn read(list: &Value) -> Result<(Manifest, Left), String> {
        tile(list.to_string().as_bytes(), "16984-10641".parse().unwrap())
    }

    #[test]
    fn things_get_their_new_names() {
        let model = json!({
            "persistentId": "a-b", "collisionType": "Collision Mesh", "decalType": "None", "useInstanceRenderData": true,
            "nightEmissive": "1", "nightEmissiveColor": "255 214 160", "instanceColor": [0, 0, 0, 1], "signalInstance": "north"
        });
        assert_eq!(
            fields("TSStatic", model),
            json!({"key": "a-b", "collision": "simple", "night_glow": [1.0, 0.839216, 0.627451], "signal": "north"})
        );
        assert_eq!(fields("TSStatic", json!({"collisionType": "None"})), json!({"collision": "none"}));
        assert_eq!(fields("TSStatic", json!({"collisionType": "Visible Mesh Final"})), json!({"collision": "mesh"}));
        assert_eq!(fields("TSStatic", json!({"instanceColor1": [1, 0, 0, 1]})), json!({"color_2": [1, 0, 0]}));
        let road = json!({"material": "road_invisible", "drivability": 1, "speedLimit": "8.33", "lanesLeft": 1, "oneWay": true, "gatedRoad": false});
        assert_eq!(fields("DecalRoad", road), json!({"drivability": 1, "speed_limit": 8.33, "lanes_left": 1, "one_way": true, "gated": false}));
        let lamp = json!({"range": 24, "innerAngle": 60, "outerAngle": 130, "color": [1, 0.84, 0.63, 1], "castShadows": false, "isEnabled": false, "nightLight": "1"});
        assert_eq!(
            fields("SpotLight", lamp),
            json!({"range": 24, "inner_angle": 60, "outer_angle": 130, "color": [1, 0.84, 0.63], "shadows": false, "on": "night"})
        );
        assert_eq!(fields("PointLight", json!({"radius": "5", "isEnabled": true})), json!({"radius": 5, "on": "always"}));
        assert_eq!(fields("WaterBlock", json!({"baseColor": [22, 38, 30, 255], "gridSize": 5})), json!({"color": [0.086275, 0.14902, 0.117647]}));
        assert_eq!(fields("GroundPlane", json!({"squareSize": 128, "scaleU": 8, "scaleV": 8})), json!({"picture_size": 16.0}));
    }

    #[test]
    fn groups_lose_what_the_game_wanted_above_them() {
        for (old, new) in [
            ("main/MissionGroup/generated/ai_roads", "ai_roads"),
            ("main/MissionGroup/generated", ""),
            ("main/MissionGroup/manual/a", "manual/a"),
            ("main/MissionGroup/generated_x", "generated_x"),
            ("main/MissionGroup/PlayerDropPoints", "start"),
            ("main", ""),
            ("mainland", "mainland"),
            ("umcg_s_props", "umcg_s_props"),
        ] {
            assert_eq!(group(old), new, "{old}");
        }
        let (ground, _) = object("SimGroup", "main/MissionGroup/generated", "outer", json!({"automaticGround": "grass"}));
        let ground = ground.unwrap();
        assert_eq!((&*ground.group, &*ground.name, &ground.fields["automatic_ground"]), ("", "outer", &json!("grass")));
        assert!(object("SimGroup", "main", "MissionGroup", json!({"enabled": "1"})).0.is_none());
        assert!(object("SimGroup", "main", "MissionGroup", json!({"automaticGround": "grass"})).0.is_some());
    }

    #[test]
    fn materials_are_flat_and_name_pictures_by_their_path_in_the_map() {
        let old = json!({
            "name": "m", "mapTo": "m", "class": "Material", "version": 1.5, "groundType": "ASPHALT",
            "translucent": true, "translucentBlendOp": "LerpAlpha", "alphaTest": true, "alphaRef": 80, "doubleSided": false,
            "castShadows": false, "dynamicCubemap": true,
            "Stages": [{
                "baseColorFactor": [0.5, 0.5, 0.5], "baseColorMap": "/levels/l/art/a.png", "normalMap": "art/b.png",
                "emissive": true, "emissiveMap": "/assets/materials/utility/x.png", "roughnessMap": "/levels/l/../../x.png"
            }, {}, {}, {}]
        });
        let (new, left) = material(old);
        assert_eq!(
            new,
            json!({
                "surface": "asphalt", "blend": "alpha", "cutoff": 80, "shadows": false, "mirrors_sky": true, "glow": true,
                "color": [0.5, 0.5, 0.5, 1], "color_map": "art/a.png", "normal_map": "art/b.png"
            })
        );
        assert!(left.unknown.is_empty() && left.meaningless.len() == 2, "{left:?}");
        assert_eq!(material(json!({"alphaTest": true})).0, json!({"cutoff": 127}));
        for odd in [json!({"Stages": [{}, {"baseColorMap": "art/a.png"}]}), json!({"Stages": [{"shader": 1}]}), json!({"x": 1}), json!(3)] {
            assert_eq!(material(odd.clone()).1.unknown.len(), 1, "{odd}");
        }
    }

    #[test]
    fn parking_places_have_a_size_and_a_direction() {
        let spot = |degrees: f64| {
            let (s, c) = (degrees.to_radians() / 2.0).sin_cos();
            json!({
                "name": "row_1", "pos": [10, 20.5, 3], "rot": [0, 0, -s, c], "scl": [2.6, 5, 3], "color": [1, 1, 1], "oldId": 5, "isMultiSpot": false,
                "customFields": {"names": ["probability"], "tags": {}, "types": {}, "values": {"probability": 0.45}}
            })
        };
        let mut t = Translation::of("l");
        let old = json!({"name": "city.sites.json", "zones": [], "parkingSpots": [spot(0.0), spot(30.0), spot(-90.0), spot(200.0)]});
        let (name, new) = t.loose(OLD_PARKING, &old).unwrap();
        assert_eq!((name.as_str(), t.left.unknown.len()), (PARKING, 0));
        assert_eq!(new[1], json!({"name": "row_1", "pos": [10, 20.5, 3], "size": [2.6, 5, 3], "yaw": 30.0, "chance": 0.45}));
        let yaws: Vec<f64> = new.as_array().unwrap().iter().map(|p| p["yaw"].as_f64().unwrap()).collect();
        assert_eq!(yaws, [0.0, 30.0, -90.0, -160.0]);
        assert!(t.loose(OLD_PARKING, &json!({"parkingSpots": []})).is_none());
        t.loose(OLD_PARKING, &json!({"parkingSpots": [{"pos": [0, 0, 0]}, 3], "zones": [1]}));
        assert_eq!(t.left.unknown.values().sum::<usize>(), 3);
    }

    #[test]
    fn who_made_the_map_stays_in_it() {
        let mut t = Translation::of("l");
        let old = json!({"title": "G", "description": "Map data (c) OpenStreetMap", "authors": "sam", "biome": "city", "spawnPoints": []});
        let new = t.loose(OLD_ABOUT, &old).unwrap();
        assert_eq!(new, (ABOUT.into(), json!({"title": "G", "description": "Map data (c) OpenStreetMap", "authors": "sam"})));
        assert_eq!(t.left.meaningless.len(), 2);
        assert_eq!(t.loose("signals.json", &json!({"a": 1})), Some(("signals.json".into(), json!({"a": 1}))));
    }

    #[test]
    fn what_was_refused_before_it_was_translated_still_is() {
        let thing = |class: &str, name: &str, fields: Value| list(json!([{"id": 1, "class": class, "group": "main", "name": name, "pos": [0, 0, 0], "fields": fields}]));
        assert!(read(&thing("TSStatic", "post 1", json!({"collisionType": "None"}))).is_ok());
        for bad in [
            thing("BeamNGTrigger", "", json!({"luaFunction": "x"})),
            thing("SpawnSphere", "", json!({"spawnScript": "echo(1);"})),
            thing("TSStatic", "", json!({"LuaFunction": "x"})),
            thing("TSStatic", "a\"}) os.exit()", json!({})),
            thing("TSStatic", "", json!({"note": "x".repeat(20_000)})),
            thing("ScatterSky", "", json!({})),
        ] {
            assert!(read(&bad).is_err(), "{bad}");
        }
        let with = |key: &str, v: Value| {
            let mut l = list(json!([]));
            l[key] = v;
            l
        };
        for bad in [
            with("materials", json!({"odd": {"class": "Prefab"}})),
            with("materials", json!({"odd": {"luaCommand": "x"}})),
            with("files", json!({"main.lua": {"blob": "a".repeat(64), "size": 1}})),
            with("loose", json!({"../x.json": {}})),
            with("plans", json!({})),
            with("tile", json!("16985-10641")),
            with("format", json!("groningen-tile-2")),
            json!([]),
        ] {
            assert!(read(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_nobody_knows_is_told_and_not_just_gone() {
        let things = json!([
            {"id": 1, "class": "River", "group": "main", "pos": [0, 0, 0], "fields": {}},
            {"id": 2, "class": "TSStatic", "group": "main", "pos": [0, 0, 0], "fields": {"hidden": true, "collisionType": 3}},
        ]);
        let (new, left) = read(&list(things)).unwrap();
        assert_eq!(new.objects.len(), 1);
        assert_eq!(left.unknown.keys().collect::<Vec<_>>(), ["a River", "collisionType = 3 of a TSStatic", "hidden = true of a TSStatic"]);
        assert_eq!(listed(&left.unknown), "a River, collisionType = 3 of a TSStatic, hidden = true of a TSStatic");
    }
}
