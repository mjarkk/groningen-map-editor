//! The level itself: what the game loads at the start, and the lists from which its script loads the rest.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{Map as Json, Value, json};

use crate::build::{BOARDS, Built, FOLDER, GROUP, View, Work};
use crate::looks::NITS;
use crate::mesh::SCREEN;
use crate::pixels::{self, Kind};
use crate::solid;
use crate::split::{self, Bounds, CELL, Cell, Placed, Split, TINT, cell_of, corner, placed};
use crate::store::{LEVEL, Map, Object, Stored, stem};
use crate::trees;
use crate::view::numbers;
use crate::util::hash;

/// The game has 8192 places for materials: one for every material of every loaded model. Cars and traffic need some too.
const SLOTS: u32 = 6000;
/// The game has room for 90 million triangles.
const TRIANGLES: u32 = 55_000_000;
/// Metres. Every object costs the game time in every frame, also where it draws nothing of it.
const REACH: [f64; 7] = [128.0, 192.0, 256.0, 384.0, 512.0, 768.0, 1152.0];
const SIDES: [f64; 7] = [128.0, 128.0, 128.0, 128.0, 256.0, 256.0, 256.0];
/// Metres within which the model of a copy stays loaded. Copies are loaded up to 1,600 m away: the last of `REACH`, a square
/// further. The rest is time to read the models one by one while driving.
const KEEP: f64 = 2500.0;
const KEEP_SIDE: f64 = 1024.0;
/// A thing of a metre across is there from this far.
const SEEN: f64 = 250.0;
/// The game may keep a level a little longer than reckoned here.
const MARGIN: f64 = 1.3;
/// Water costs the game more than anything else that it draws, so further away there are only the views, with water in them.
/// This is as far as the far corner of a near square can be, which has none: see `MOST` in stream.lua.
const WET: f64 = 960.0;
const WET_SIDE: f64 = 128.0;
/// Square kilometres from which a named area is a neighbourhood, and shown on the map of the game.
const NAMED: f64 = 0.25;
/// The sun's shadows reach this far. They are drawn four times, and most of the work is in the last part.
const SHADOWS: f64 = 400.0;
/// The script puts everything it loads in this folder of the scene.
const HOME: &str = "map_stream_loaded";
const OWN: &str = "map_stream";

const STREAM: &str = include_str!("stream.lua");
const MAIN: &str = include_str!("mainLevel.lua");

fn id(of: &str) -> String {
    let h = format!("{:016x}{:016x}", hash(of.as_bytes()), hash(format!("{of}/").as_bytes()));
    format!("{}-{}-5{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..])
}

fn number(v: f64) -> f64 {
    (v * 1e4).round() / 1e4 + 0.0
}

/// A line of a level file, as the editor's own export writes it.
fn line(o: &Object, shape: Option<&str>) -> Json<String, Value> {
    let mut f = o.fields.clone();
    f.insert("class".into(), o.class.clone().into());
    if !o.name.is_empty() {
        f.insert("name".into(), o.name.clone().into());
    }
    if let Some((_, parent)) = o.group.rsplit_once('/') {
        f.entry("__parent").or_insert_with(|| parent.into());
    }
    if f.remove("_no_position").is_none() {
        f.insert("position".into(), json!(o.pos.to_array()));
    }
    if let Some(r) = o.rot {
        f.insert("rotationMatrix".into(), json!(r));
    }
    if let Some(s) = o.scale {
        f.insert("scale".into(), json!(s));
    }
    if let Some(s) = shape {
        f.insert("shapeName".into(), format!("{LEVEL}{s}").into());
    }
    if !o.nodes.is_empty() {
        f.insert("nodes".into(), json!(o.nodes));
    }
    if let Some(d) = f.get_mut("shadowDistance").filter(|_| o.class == "ScatterSky") {
        *d = d.as_f64().unwrap_or(SHADOWS).min(SHADOWS).into();
    }
    f.entry("persistentId").or_insert_with(|| id(&format!("{} {:?} {}", o.group, o.pos, o.name)).into());
    f
}

/// An object that the script makes. It shows something and nothing else.
fn streamed(shape: &str, at: [f64; 3], more: Json<String, Value>) -> Value {
    let mut f = more;
    f.insert("class".into(), "TSStatic".into());
    f.insert("__parent".into(), HOME.into());
    f.insert("position".into(), json!(at.map(number)));
    f.insert("shapeName".into(), format!("{LEVEL}{shape}").into());
    f.insert("collisionType".into(), "None".into());
    f.insert("decalType".into(), "None".into());
    Value::Object(f)
}

fn view_line(v: &View, at: [f64; 3]) -> String {
    let mut more = Json::new();
    if v.glow {
        more.insert("useInstanceRenderData".into(), true.into());
        more.insert("instanceColor".into(), json!([0, 0, 0, 1]));
        more.insert("nightEmissive".into(), "1".into());
        more.insert("nightEmissiveColor".into(), "255 255 255".into());
    }
    streamed(&v.model(), at, more).to_string()
}

fn material(name: &str, more: Value, stage: Value) -> Value {
    let mut m = json!({
        "name": name,
        "mapTo": name,
        "class": "Material",
        "version": 1.5,
        "persistentId": id(name),
        "translucentBlendOp": "None",
        "Stages": [stage, {}, {}, {}],
    });
    if let (Some(m), Value::Object(more)) = (m.as_object_mut(), more) {
        m.extend(more);
    }
    m
}

/// How a picture is asked for: the game finds the .dds.
fn asked(file: &str) -> String {
    format!("{LEVEL}{}.png", stem(file))
}

/// Sign faces without gloss: with a low sun behind the driver a glossy one mirrors it, far brighter than its own colours,
/// and is blank white in the game.
fn matt(json: &mut Json<String, Value>) {
    const LEAST: f64 = 0.8;
    json.remove("dynamicCubemap");
    for stage in json.get_mut("Stages").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
        let number = |k: &str| stage.get(k).and_then(Value::as_f64);
        if stage.contains_key("baseColorMap")
            && !stage.contains_key("roughnessMap")
            && number("metallicFactor").unwrap_or(0.0) < 0.5
            && number("roughnessFactor").is_some_and(|r| r < LEAST)
        {
            stage.insert("roughnessFactor".into(), LEAST.into());
        }
    }
}

/// With `PreMulAlpha` the game adds the colour as it is, so glass that lets most through would be as bright as a white wall:
/// its colour has to be as faint as the glass.
fn thin(json: &mut Json<String, Value>) {
    if json.get("translucent") != Some(&Value::Bool(true)) || json.get("translucentBlendOp").and_then(Value::as_str) != Some("PreMulAlpha") {
        return;
    }
    for stage in json.get_mut("Stages").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
        let Some(part) = stage.get("opacityFactor").and_then(Value::as_f64).filter(|o| *o < 1.0) else { continue };
        let own = stage.get("baseColorFactor").map(numbers).filter(|c| c.len() == 4).unwrap_or(vec![1.0; 4]);
        stage.insert("baseColorFactor".into(), json!([own[0] * part, own[1] * part, own[2] * part, own[3]]));
    }
}

/// The picture of colours that a material with holes takes those from, when it has no other for them. The game does not look
/// there: it gets a picture of its own, see [`trees::holes`].
fn holed(json: &Json<String, Value>) -> Option<&str> {
    let stage = json.get("Stages")?.get(0)?;
    let is_set = stage.get("opacityMap").and_then(Value::as_str).is_some_and(|p| !p.is_empty());
    if json.get("alphaTest") != Some(&Value::Bool(true)) || is_set {
        return None;
    }
    stage.get("baseColorMap")?.as_str()?.strip_prefix(LEVEL)
}

fn holes_of(path: &str) -> String {
    format!("{}.holes.data.dds", stem(path))
}

fn materials(map: &Map, split: &Split, built: &Built) -> (Json<String, Value>, Json<String, Value>) {
    let mut original = Json::new();
    // Objects other than models ask for a material by the name that it has in the map.
    let asked_for: BTreeSet<&str> = split.fixed.iter().filter_map(|o| o.text("material")).collect();
    for m in &map.materials {
        let plain = asked_for.contains(m.plain.as_str()).then_some(&m.plain);
        for name in [Some(&m.name), Some(&m.shown), plain].into_iter().flatten() {
            let mut json = m.json.clone();
            if name.contains("sign") {
                matt(&mut json);
            }
            thin(&mut json);
            if let Some(file) = holed(&json).map(holes_of) {
                json["Stages"][0]["opacityMap"] = asked(&file).into();
            }
            json.insert("name".into(), name.clone().into());
            json.insert("mapTo".into(), name.clone().into());
            json.insert("persistentId".into(), id(name).into());
            if !m.ground.is_empty() && name != &m.shown {
                json.insert("groundType".into(), m.ground.clone().into());
            }
            original.entry(name.clone()).or_insert(Value::Object(json));
        }
    }
    let mut own = Json::new();
    let mut add = |m: Value| {
        if let Some(name) = m["name"].as_str() {
            own.insert(name.to_owned(), m.clone());
        }
    };
    add(material(solid::UNSEEN, json!({}), json!({})));
    let grounds: BTreeSet<&str> = map.materials.iter().map(|m| m.ground.as_str()).collect();
    for g in grounds {
        let kind = if g.is_empty() { json!({}) } else { json!({"groundType": g}) };
        add(material(&solid::material(g), kind, json!({"baseColorFactor": [0.5, 0.5, 0.5, 1]})));
    }
    if let Some(p) = &built.boards {
        let more = json!({"alphaTest": true, "alphaRef": trees::CUT});
        add(material(BOARDS, more, json!({"baseColorMap": asked(p), "opacityMap": asked(&trees::holes(p)), "roughnessFactor": 1.0, "metallicFactor": 0.0})));
    }
    for v in built.middle.values().chain(built.coarse.values()).flatten() {
        let mut stage = json!({
            "baseColorMap": asked(&v.colour()),
            "roughnessMap": asked(&v.rough()),
            "roughnessFactor": 1.0,
            "metallicFactor": 0.0,
        });
        if v.glow {
            stage["emissive"] = true.into();
            stage["emissiveMap"] = asked(&v.glow()).into();
            stage["emissiveFactor"] = json!([1, 1, 1]);
            stage["emissiveIntensityNits"] = NITS.into();
            stage["instanceEmissive"] = true.into();
        }
        add(material(&v.material(), json!({}), stage));
    }
    (original, own)
}

/// The parts that the tiles have of one JSON file, as one.
fn together(parts: &[Value]) -> Value {
    const SPOTS: &str = "parkingSpots";
    let mut whole = parts.iter().find(|p| p.as_object().is_some_and(|o| o.len() > 1)).unwrap_or(&parts[0]).clone();
    if whole.is_array() {
        return parts.iter().filter_map(Value::as_array).flatten().cloned().collect::<Vec<_>>().into();
    }
    if parts.iter().any(|p| p[SPOTS].is_array()) {
        let mut all = parts.iter().filter_map(|p| p[SPOTS].as_array()).flatten().cloned().collect::<Vec<_>>();
        all.iter_mut().enumerate().for_each(|(i, s)| s["oldId"] = (i + 1).into());
        whole[SPOTS] = all.into();
    }
    whole
}

struct Unit {
    around: [f64; 4],
    lines: String,
    count: usize,
}

impl Default for Unit {
    fn default() -> Self {
        Self { around: [f64::MAX, f64::MAX, f64::MIN, f64::MIN], lines: String::new(), count: 0 }
    }
}

impl Unit {
    fn widen(&mut self, r: [f64; 4]) {
        let a = &mut self.around;
        *a = [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])];
    }
    fn add(&mut self, r: [f64; 4], line: &Value) {
        self.widen(r);
        self.lines += &format!("{line}\n");
        self.count += 1;
    }
    fn around(&self) -> [f64; 4] {
        self.around.map(|v| v.round())
    }
}

/// Most labels are notes about work.
fn is_neighbourhood(label: &Value) -> bool {
    let around: Vec<Vec<f64>> = serde_json::from_value(label["area"]["around"].clone()).unwrap_or_default();
    let next = around.iter().cycle().skip(1);
    let twice: f64 = around.iter().zip(next).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum();
    twice.abs() / 2e6 >= NAMED && label["name"].as_str().is_some_and(|n| !n.contains('(') && !n.contains("being built"))
}

/// Writes all but the geometry, and returns the names of all files of the level.
pub fn write(map: &Map, split: &Split, bounds: &[Bounds], built: &Built, work: &Work) -> Result<BTreeSet<String>> {
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut files = built.files();

    // What scripts of the game look for, and collision.
    let mut groups: BTreeMap<String, String> = BTreeMap::new();
    let known: BTreeSet<String> = map
        .objects
        .iter()
        .filter(|o| o.class == "SimGroup")
        .map(|o| format!("{}/{}", o.group, o.name))
        .collect();
    let own = format!("main/MissionGroup/{OWN}");
    // A road over the edge of a tile is in both.
    let mut seen = BTreeSet::new();
    let mut ids = BTreeSet::new();
    // The game knows objects and groups by name, and does not load a second one with the same.
    let folders = split.fixed.iter().flat_map(|o| o.group.split('/')).chain(known.iter().flat_map(|k| k.split('/')));
    let mut taken: BTreeSet<String> = folders.map(str::to_lowercase).collect();
    let filled: BTreeSet<&str> = split.fixed.iter().filter(|o| o.class != "SimGroup").map(|o| o.group.as_str()).collect();
    for o in &split.fixed {
        if o.class == "SimGroup" && o.group.contains("/generated") {
            let path = format!("{}/{}", o.group, o.name);
            let inside = |g: &&str| g.strip_prefix(&path).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            if !filled.iter().any(|g| inside(&g)) {
                continue;
            }
        }
        let shape = o.shape.and_then(|s| built.props.get(&(s, true)));
        let mut own = line(o, shape.map(|p| p.file.as_str()));
        let mut text = own.clone();
        text.remove("persistentId");
        let text = Value::Object(text).to_string();
        if !seen.insert(hash(text.as_bytes())) {
            continue;
        }
        if let Some(known) = own.get("persistentId").and_then(Value::as_str).map(str::to_owned)
            && !ids.insert(known.clone())
        {
            own.insert("persistentId".into(), id(&format!("{known} {text}")).into());
        }
        if o.class != "SimGroup" && !o.name.is_empty() && !taken.insert(o.name.to_lowercase()) {
            let free = (2..).map(|n| format!("{}_n{n}", o.name)).find(|n| taken.insert(n.to_lowercase()));
            own.insert("name".into(), free.into());
        }
        *groups.entry(o.group.clone()).or_default() += &format!("{}\n", Value::Object(own));
    }
    groups.entry(own.clone()).or_default();
    let (mut names, mut probes) = (vec![], vec![]);
    for (cell, s) in &built.solids {
        let Some(s) = s else { continue };
        let at = corner(*cell, solid::SIDE);
        let name = format!("map_solid_{}_{}", cell.0, cell.1);
        let own_line = json!({
            "class": "TSStatic",
            "name": name,
            "__parent": OWN,
            "persistentId": id(&name),
            "position": at.to_array(),
            "shapeName": format!("{LEVEL}{}", s.file),
            "collisionType": "Collision Mesh",
            "decalType": "None",
        });
        *groups.entry(own.clone()).or_default() += &format!("{own_line}\n");
        if let Some(p) = s.probe {
            probes.push([0, 1, 2].map(|i| number(f64::from(p[i]) + at[i])));
        }
        names.push(own_line);
    }
    // Height keeps the ground plane under the map from answering for them.
    probes.sort_by(|a, b| b[2].total_cmp(&a[2]));
    probes.truncate(4);
    for group in groups.keys().cloned().collect::<Vec<_>>() {
        let mut path = group.as_str();
        while let Some((above, name)) = path.rsplit_once('/') {
            if above == "main" || known.contains(path) {
                break;
            }
            let parent = above.rsplit('/').next().unwrap_or("");
            let own = json!({"name": name, "class": "SimGroup", "__parent": parent, "persistentId": id(path)});
            let own = format!("{own}\n");
            let list = groups.entry(above.to_owned()).or_default();
            if !list.contains(&own) {
                list.push_str(&own);
            }
            path = above;
        }
    }
    for (group, text) in groups {
        texts.insert(format!("{group}/items.level.json"), text);
    }

    let repeated = |p: &Placed| {
        let mut more = Json::new();
        for (k, v) in &p.object.fields {
            if TINT.contains(&k.as_str()) || k == "useInstanceRenderData" {
                more.insert(k.clone(), v.clone());
            }
        }
        if let Some(rot) = p.object.rot {
            more.insert("rotationMatrix".into(), json!(rot));
        }
        if let Some(scale) = p.object.scale {
            more.insert("scale".into(), json!(scale));
        }
        let own = streamed(&built.props[&(p.shape, false)].file, p.object.pos.to_array(), more);
        (placed(&bounds[p.shape], &p.at), own)
    };
    let is_tree = |p: &Placed| built.props[&(p.shape, false)].board;

    // Squares near the camera, with their trees: from further away those are part of the view.
    let mut trees: BTreeMap<Cell, Vec<&Placed>> = BTreeMap::new();
    for p in split.props.iter().filter(|p| is_tree(p)) {
        trees.entry(cell_of(p.at.translation.x, p.at.translation.y, CELL)).or_default().push(p);
    }
    let mut near = vec![];
    let cells: BTreeSet<Cell> = built.near.keys().chain(trees.keys()).copied().collect();
    for cell in cells {
        let at = corner(cell, CELL);
        let pieces = built.near.get(&cell).map_or(&[][..], |p| p);
        let mut unit = Unit::default();
        for p in pieces {
            let mut more = Json::new();
            if let Ok(Value::Object(tint)) = serde_json::from_str(&p.tint) {
                more = tint;
                more.insert("useInstanceRenderData".into(), true.into());
            }
            let r = [p.low[0], p.low[1], p.high[0], p.high[1]].map(f64::from);
            unit.add([r[0] + at.x, r[1] + at.y, r[2] + at.x, r[3] + at.y], &streamed(&p.file, at.to_array(), more));
        }
        for (r, own) in trees.get(&cell).into_iter().flatten().map(|p| repeated(p)) {
            unit.add(r, &own);
        }
        if unit.count == 0 {
            continue;
        }
        let file = format!("{FOLDER}/units/near_{}_{}.txt", cell.0, cell.1);
        near.push(json!({
            "x": cell.0,
            "y": cell.1,
            "box": unit.around(),
            "count": unit.count,
            "slots": pieces.iter().map(|p| p.slots).sum::<u32>(),
            "triangles": pieces.iter().map(|p| p.triangles).sum::<u32>(),
            "file": file,
        }));
        texts.insert(file, unit.lines);
    }
    let views = |all: &BTreeMap<Cell, Option<View>>, large: bool| -> Vec<Value> {
        let side = if large { CELL * f64::from(GROUP) } else { CELL };
        let forests = built.forests.keys().filter(|(l, _)| *l == large).map(|(_, c)| c);
        let cells: BTreeSet<&Cell> = all.keys().chain(forests).collect();
        let own = cells.into_iter().filter_map(|c| {
            let at = corner(*c, side).to_array();
            let (view, forest) = (all.get(c).and_then(Option::as_ref), built.forests.get(&(large, *c)));
            let triangles = view.map_or(0, |v| v.triangles) + forest.map_or(0, |f| f.triangles);
            let forest = forest.map(|f| streamed(&f.file, at, Json::new()).to_string());
            let objects: Vec<String> = view.map(|v| view_line(v, at)).into_iter().chain(forest).collect();
            (!objects.is_empty()).then(|| json!({"x": c.0, "y": c.1, "objects": objects, "triangles": triangles}))
        });
        own.collect()
    };

    // Repeated models, by how far they are seen.
    let mut units: BTreeMap<(usize, Cell), Unit> = BTreeMap::new();
    let mut used: BTreeMap<usize, BTreeMap<Cell, Unit>> = BTreeMap::new();
    for p in &split.props {
        let model = &built.props[&(p.shape, false)];
        let (r, own) = repeated(p);
        let place = |side| cell_of(p.at.translation.x, p.at.translation.y, side);
        used.entry(p.shape).or_default().entry(place(KEEP_SIDE)).or_default().widen(r);
        if is_tree(p) {
            continue;
        }
        let b = &bounds[p.shape];
        let size = (b.max - b.min).as_dvec3() * p.at.matrix3.x_axis.length().max(p.at.matrix3.z_axis.length());
        let gone = f64::from(SCREEN) * size.length() / 2.0 / f64::from(model.least.max(1)) * MARGIN;
        let mut size = size.to_array();
        size.sort_by(f64::total_cmp);
        let far = gone.min(SEEN * (size[1] * size[2]).sqrt());
        let class = REACH.iter().position(|v| far <= *v).unwrap_or(REACH.len() - 1);
        units.entry((class, place(SIDES[class]))).or_default().add(r, &own);
    }
    for w in &split.water {
        let mut own = line(w, None);
        ["name", "persistentId"].iter().for_each(|k| _ = own.remove(*k));
        own.insert("__parent".into(), HOME.into());
        let cell = cell_of(w.pos.x, w.pos.y, WET_SIDE);
        units.entry((REACH.len(), cell)).or_default().add(split::wet(w), &Value::Object(own));
    }
    let mut classes: Vec<Vec<Value>> = vec![vec![]; REACH.len() + 1];
    for ((class, cell), unit) in units {
        let file = format!("{FOLDER}/units/prop_{class}_{}_{}.txt", cell.0, cell.1);
        classes[class].push(json!({"box": unit.around(), "count": unit.count, "file": file}));
        texts.insert(file, unit.lines);
    }
    let reach = REACH.into_iter().map(|r| (r, false)).chain([(WET, true)]);
    let classes: Vec<Value> = classes
        .into_iter()
        .zip(reach)
        .map(|(units, (reach, always))| json!({"reach": reach, "always": always, "units": units}))
        .collect();

    let pins = used.iter().map(|(shape, cells)| {
        let model = &built.props[&(*shape, false)];
        let boxes: Vec<_> = cells.values().map(Unit::around).collect();
        let object = streamed(&model.file, [0.0, 0.0, -900.0], Json::new()).to_string();
        json!({"objects": [object], "slots": model.slots, "triangles": model.triangles, "boxes": boxes})
    });
    let pins: Vec<Value> = pins.collect();

    // What is always there: signals and the far views.
    let coarse = built.coarse.values().flatten();
    // Each view has the trees beside it.
    let slots = 2 * (coarse.clone().count() as u32 + 9 * (GROUP * GROUP) as u32);
    let triangles = coarse.map(|v| v.triangles).sum::<u32>() + 4_000_000;
    let index = json!({
        "version": 2,
        "side": CELL,
        "group": GROUP,
        "home": HOME,
        "budget": {"slots": SLOTS, "triangles": TRIANGLES},
        "fixed": {"slots": slots, "triangles": triangles},
        "solids": names,
        "probes": probes,
        "near": near,
        "middle": views(&built.middle, false),
        "coarse": views(&built.coarse, true),
        "classes": classes,
        "keep": KEEP,
        "pins": pins,
    });
    texts.insert(format!("{FOLDER}/stream.json"), index.to_string());
    texts.insert(format!("{FOLDER}/stream.lua"), STREAM.into());
    texts.insert("mainLevel.lua".into(), MAIN.into());
    let (original, own) = materials(map, split, built);
    texts.insert("art/generated/main.materials.json".into(), serde_json::to_string_pretty(&original)?);
    texts.insert(format!("{FOLDER}/main.materials.json"), serde_json::to_string_pretty(&own)?);
    for (name, parts) in &map.loose {
        let mut all = together(parts);
        if let (true, Value::Array(labels)) = (name == "labels.json", &mut all) {
            labels.retain(is_neighbourhood);
        }
        texts.insert(name.clone(), serde_json::to_string_pretty(&all)?);
    }

    // Unchanged files keep their time, so that the game and the installer need not look at them again.
    texts.par_iter().try_for_each(|(file, text)| -> Result<()> {
        let there = std::fs::read(work.out.join(file));
        if there.is_ok_and(|t| t == text.as_bytes()) { Ok(()) } else { work.write(file, text.as_bytes()) }
    })?;
    files.extend(texts.into_keys());
    Ok(files)
}

/// Writes the pictures of the map, and returns their names.
pub fn pictures(map: &Map, work: &Work) -> Result<Vec<String>> {
    let uses = uses(map);
    let one = |(path, stored): (&String, &Stored)| picture(map, path, stored, uses.get(stem(path)).copied(), work);
    let mut all: Vec<String> = map.files.par_iter().map(one).collect::<Result<_>>()?;
    let holed: BTreeSet<&str> = map.materials.iter().filter_map(|m| holed(&m.json)).collect();
    let holes = |path: &&str| -> Result<String> {
        let own = ["dds", "png", "jpg", "jpeg"].map(|e| format!("{}.{e}", stem(path)));
        let own = own.iter().find(|p| map.files.contains_key(*p)).with_context(|| format!("{path} is not there"))?;
        let mut mips = pixels::read(&map.file(own)?, 8192)?;
        if !mips[0].fits() {
            mips = mips.swap_remove(0).even().mips();
        }
        mips.iter_mut().flat_map(|p| &mut p.pixels).for_each(|p| p[0] = p[3]);
        let name = holes_of(path);
        work.write(&name, &pixels::write(&mips, Kind::Value))?;
        Ok(name)
    };
    all.extend(holed.par_iter().map(holes).collect::<Result<Vec<_>>>()?);
    Ok(all)
}

/// What the pictures of the map hold, by their paths without ending, from what the materials use them for: none for one with several uses, or one that is not known here.
fn uses(map: &Map) -> HashMap<&str, Option<Kind>> {
    let mut found: HashMap<&str, Option<Kind>> = HashMap::new();
    let stages = map.materials.iter().filter_map(|m| m.json.get("Stages")?.as_array()).flatten();
    for (key, v) in stages.filter_map(Value::as_object).flatten() {
        let Some(path) = v.as_str().and_then(|v| v.strip_prefix(LEVEL)).map(stem) else { continue };
        let kind = match key.as_str() {
            "baseColorMap" | "colorMap" | "diffuseMap" | "emissiveMap" => Some(Kind::Colour),
            "opacityMap" | "roughnessMap" | "metallicMap" | "ambientOcclusionMap" | "clearCoatMap" | "roughnessDetailMap" => {
                Some(Kind::Value)
            }
            "normalMap" | "detailNormalMap" => Some(Kind::Normal),
            _ => None,
        };
        found.entry(path).and_modify(|k| *k = k.filter(|k| Some(*k) == kind)).or_insert(kind);
    }
    found
}

/// Writes one picture of the map. The game converts a .png when it first meets it, and refuses most sizes, so both are done here.
fn picture(map: &Map, path: &str, stored: &Stored, used: Option<Option<Kind>>, work: &Work) -> Result<String> {
    // The name says what it holds; without that the game takes a guess, and the use decides.
    let kind = match &path[stem(path).len()..] {
        ".png" if path.ends_with(".color.png") => Some(Kind::Colour),
        ".png" => used.flatten(),
        // Materials ask for it as a .png, see [`Map::read`], so it cannot stay what it is.
        ".jpg" | ".jpeg" => used.map(|k| k.unwrap_or(Kind::Colour)),
        _ => None,
    };
    let note = work.state.join("pictures").join(format!("{:016x}", hash(path.as_bytes())));
    let print = format!("4 {kind:?} {}", stored.blob);
    let known = std::fs::read_to_string(&note).ok();
    if let Some((name, of)) = known.as_deref().and_then(|t| t.split_once('\n'))
        && of == print
        && (kind.is_none() || name.ends_with(".dds"))
        && work.out.join(name).is_file()
    {
        return Ok(name.to_owned());
    }
    let mut name = path.to_owned();
    let mut bytes = map.file(path)?;
    if let Some(kind) = kind {
        let mut mips = pixels::read(&bytes, 8192)?;
        if !mips[0].fits() {
            mips = mips.swap_remove(0).even().mips();
        }
        name = format!("{}.dds", stem(path));
        bytes = pixels::write(&mips, kind);
    }
    work.write(&name, &bytes)?;
    std::fs::create_dir_all(work.state.join("pictures"))?;
    std::fs::write(note, format!("{name}\n{print}"))?;
    Ok(name)
}
