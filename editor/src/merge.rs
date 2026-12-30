//! Adding a BeamNG level to the project that is open.
//!
//! [`read`] takes long and knows nothing of the project, [`plan`] compares with a frozen copy of the world, and only
//! [`Plan::commit`] needs the world itself, for as long as it takes to put the lists in.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use glam::Vec3;
use parking_lot::Mutex;
use rayon::prelude::*;
use serde_json::{Map, Value};

use crate::level::{Level, files, files_in, persistent_id, stem};
use crate::model::{Draft, Material, Object, Shape, World, bounds};
use crate::store::{Scratch, add_merged_files};

/// A scene has one of each, and the open project has its own.
const ONE_PER_SCENE: [&str; 10] = [
    "LevelInfo",
    "ScatterSky",
    "SkyBox",
    "Sun",
    "TimeOfDay",
    "CloudLayer",
    "BasicClouds",
    "GroundPlane",
    "SpawnSphere",
    "Precipitation",
];

pub struct Incoming {
    level: Level,
    shapes: Vec<Shape>,
}

/// What a merge adds, or would add.
#[derive(Clone, Debug, Default)]
pub struct Merged {
    /// Change number; 0 when only counted.
    pub rev: u64,
    pub level: String,
    /// Class -> number.
    pub objects: BTreeMap<String, usize>,
    pub groups: usize,
    pub skipped: BTreeMap<String, usize>,
    /// Shapes that neither side has, whose objects stay out.
    pub missing_shapes: BTreeSet<String>,
    /// Shapes the level names but does not contain, taken from the project.
    pub borrowed_shapes: BTreeSet<String>,
    pub shapes: Tally,
    pub materials: Tally,
    pub files: Tally,
    /// Files nothing refers to.
    pub left_files: Vec<String>,
    pub new_ids: usize,
    pub renamed_objects: usize,
    /// Of the new models, and of all placed copies.
    pub triangles: [u64; 2],
    pub slots: [usize; 2],
    pub min: Vec3,
    pub max: Vec3,
}

#[derive(Clone, Debug, Default)]
pub struct Tally {
    pub new: usize,
    pub reused: usize,
    /// Name in the level -> name in the project, because something else has that name.
    pub renamed: BTreeMap<String, String>,
}

impl Tally {
    fn note(&mut self, old: &str, new: &str, is_new: bool) {
        match is_new {
            true => self.new += 1,
            false => self.reused += 1,
        }
        if old != new {
            self.renamed.insert(old.to_owned(), new.to_owned());
        }
    }
}

pub fn read(from: &Path, dir: &Path, progress: &(dyn Fn(String) + Sync)) -> Result<Incoming> {
    progress("reading the scene".into());
    let level = Level::read(from)?;
    let scratch = Mutex::new(Scratch::create(dir)?);
    level.read_shapes(progress, |shape| scratch.lock().add(shape))?;
    let mut shapes = scratch.into_inner().finish()?;
    shapes.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(Incoming { level, shapes })
}

/// What a name stands for in the project.
enum Place {
    Free,
    Same,
    Other,
}

/// The first of `name`, `name_2`, `name_3`... that is free or already holds the same; true when it is free.
fn settle(
    name: &str,
    number: impl Fn(&str, usize) -> String,
    at: impl Fn(&str) -> Result<Place>,
) -> Result<(String, bool)> {
    let mut candidate = name.to_owned();
    let mut n = 1;
    loop {
        match at(&candidate)? {
            Place::Free => return Ok((candidate, true)),
            Place::Same => return Ok((candidate, false)),
            Place::Other => n += 1,
        }
        candidate = number(name, n);
    }
}

fn numbered(name: &str, n: usize) -> String {
    format!("{name}_{n}")
}

/// `a/b.color.png` -> `a/b_2.color.png`: the game reads the part between the dots.
fn numbered_file(name: &str, n: usize) -> String {
    let from = name.rfind('/').map_or(0, |s| s + 1);
    let dot = name[from..].find('.').map_or(name.len(), |d| from + d);
    format!("{}_{n}{}", &name[..dot], &name[dot..])
}

pub(crate) fn same_file(a: &Path, b: &Path) -> Result<bool> {
    let read = |p: &Path| fs::read(p).with_context(|| format!("cannot read {}", p.display()));
    Ok(fs::metadata(a)?.len() == fs::metadata(b)?.len() && read(a)? == read(b)?)
}

/// Turns names inside the level into those of the project.
struct Names<'a> {
    from: &'a str,
    to: &'a str,
    /// Without extension.
    files: HashMap<String, String>,
    materials: HashMap<String, String>,
}

impl Names<'_> {
    fn text(&self, key: &str, s: &str) -> Option<String> {
        let bare = s.trim_start_matches('/');
        let own = bare
            .strip_prefix("levels/")
            .and_then(|r| r.strip_prefix(self.from)?.strip_prefix('/'));
        let file = |local: &str| {
            let new = self.files.get(stem(local))?;
            Some(format!("{new}{}", &local[stem(local).len()..]))
        };
        if let Some(local) = own {
            let slashes = &s[..s.len() - bare.len()];
            let local = file(local).unwrap_or_else(|| local.to_owned());
            return Some(format!("{slashes}levels/{}/{local}", self.to));
        }
        if key == "cubemap" || key.to_lowercase().contains("material") {
            return self.materials.get(s).cloned();
        }
        match s.starts_with('/') {
            true => None,
            false => file(s),
        }
    }

    fn value(&self, key: &str, v: &mut Value) {
        match v {
            Value::String(s) => {
                if let Some(new) = self.text(key, s) {
                    *s = new;
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|v| self.value(key, v)),
            Value::Object(o) => o.iter_mut().for_each(|(k, v)| self.value(k, v)),
            _ => {}
        }
    }
}

/// Equal, where 1 and 1.0 are the same number.
fn alike(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| alike(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| alike(a, b)))
        }
        _ => a == b,
    }
}

const ID: &str = "persistentId";

/// Every persistentId an export of the project would write.
fn known_ids(world: &World) -> HashSet<String> {
    let of = |json: &str| {
        let v: Map<String, Value> = serde_json::from_str(json).ok()?;
        Some(v.get(ID)?.as_str()?.to_owned())
    };
    let objects = world.objects.par_iter().map(|(id, o)| {
        of(&o.extra).unwrap_or_else(|| persistent_id(&format!("{}/{id}", world.level)))
    });
    let mut all: HashSet<String> = objects.collect();
    let materials = world.materials.values();
    all.extend(
        materials
            .filter(|m| m.json.contains(ID))
            .filter_map(|m| of(&m.json)),
    );
    all
}

/// Gives `fields` an id of its own when somebody has it already; true when it had to change.
fn own_id(fields: &mut Map<String, Value>, known: &mut HashSet<String>) -> bool {
    let Some(old) = fields.get(ID).and_then(Value::as_str).map(str::to_owned) else {
        return false;
    };
    if known.insert(old.clone()) {
        return false;
    }
    let new = (0..)
        .map(|n| persistent_id(&format!("merge/{old}/{n}")))
        .find(|id| known.insert(id.clone()))
        .expect("endless");
    fields.insert(ID.into(), new.into());
    true
}

/// Work prepared on a frozen copy of the world, to be put in as one change.
pub trait Plan {
    type Done;

    fn count(self) -> Self::Done;

    /// Files for the `level/` folder of the project.
    fn copies(&self) -> &[(PathBuf, String)];

    fn why(&self) -> String;

    /// None, changing nothing, when somebody changed what the plan counts on; then make a new plan.
    fn commit(self, world: &mut World, by: &str, why: &str) -> Result<Option<Self::Done>>;
}

pub struct LevelPlan {
    objects: Vec<Object>,
    shapes: Vec<Shape>,
    materials: Vec<Material>,
    copies: Vec<(PathBuf, String)>,
    from: PathBuf,
    /// What must still be there, and the same, when it is put in.
    used_shapes: Vec<(Arc<str>, u64)>,
    used_materials: Vec<Arc<Material>>,
    report: Merged,
}

fn plan_files(
    dir: &Path,
    level: &Level,
    kept: &[&Object],
    report: &mut Merged,
) -> Result<(HashMap<String, String>, Vec<(PathBuf, String)>)> {
    let own = World {
        level: level.name.clone(),
        ..Default::default()
    };
    let json: Vec<String> = level.materials.values().map(Value::to_string).collect();
    let texts = json
        .iter()
        .map(String::as_str)
        .chain(kept.iter().map(|o| o.extra.as_str()));
    let wanted: HashSet<&str> = texts.flat_map(|t| files_in(&own, t)).collect();

    // All files of one picture (.png, .dds) keep one name between them.
    let mut incoming: BTreeMap<String, Vec<(String, &PathBuf)>> = BTreeMap::new();
    for p in &level.others {
        let name = level.relative(p);
        if wanted.contains(stem(&name)) {
            let list = incoming.entry(stem(&name).to_owned()).or_default();
            list.push((name, p));
        } else if name != "info.json" && !name.contains("preview") {
            report.left_files.push(name);
        }
    }
    let raw = dir.join("level");
    let mut there: HashSet<String> = HashSet::new();
    for p in files(&raw)? {
        let name = p.strip_prefix(&raw)?.to_string_lossy().into_owned();
        there.insert(stem(&name).to_owned());
    }
    let settled: Vec<(&String, String, bool)> = incoming
        .par_iter()
        .map(|(name, list)| {
            let (new, free) = settle(name, numbered_file, |candidate| {
                if candidate != name && incoming.contains_key(candidate) {
                    return Ok(Place::Other);
                }
                if !there.contains(candidate) {
                    return Ok(Place::Free);
                }
                for (file, path) in list {
                    let other = raw.join(format!("{candidate}{}", &file[name.len()..]));
                    if !other.is_file() || !same_file(path, &other)? {
                        return Ok(Place::Other);
                    }
                }
                Ok(Place::Same)
            })?;
            Ok((name, new, free))
        })
        .collect::<Result<_>>()?;
    let (mut renamed, mut copies) = (HashMap::new(), vec![]);
    for (name, new, free) in settled {
        report.files.note(name, &new, free);
        if free {
            for (file, path) in &incoming[name] {
                copies.push(((*path).clone(), format!("{new}{}", &file[name.len()..])));
            }
        }
        if new != *name {
            renamed.insert(name.clone(), new);
        }
    }
    Ok((renamed, copies))
}

/// Puts files in the `level/` folder of a project, which are exported as long as something uses them.
pub(crate) fn copy_files(dir: &Path, copies: &[(PathBuf, String)]) -> Result<()> {
    if copies.is_empty() {
        return Ok(());
    }
    add_merged_files(dir, copies.iter().map(|c| c.1.clone()))?;
    copies.par_iter().try_for_each(|(from, to)| {
        let to = dir.join("level").join(to);
        fs::create_dir_all(to.parent().context("no folder")?)?;
        fs::copy(from, &to).with_context(|| format!("cannot copy {}", from.display()))?;
        Ok(())
    })
}

/// Decides what goes in under which name. `dir` is the folder of the project.
pub fn plan(world: &World, dir: &Path, incoming: &Incoming) -> Result<LevelPlan> {
    let level = &incoming.level;
    let mut report = Merged {
        level: level.name.clone(),
        ..Default::default()
    };
    let own_shapes: HashSet<&str> = incoming.shapes.iter().map(|s| &*s.name).collect();
    let mut kept: Vec<&Object> = vec![];
    for o in level.objects.iter().filter(|o| &*o.class != "SimGroup") {
        if ONE_PER_SCENE.contains(&&*o.class) {
            *report.skipped.entry(o.class.to_string()).or_default() += 1;
            continue;
        }
        if let Some(s) = o.shape.as_deref().filter(|s| !own_shapes.contains(s)) {
            if !world.shapes.contains_key(s) {
                report.missing_shapes.insert(s.to_owned());
                continue;
            }
            report.borrowed_shapes.insert(s.to_owned());
        }
        kept.push(o);
    }

    let (file_names, copies) = plan_files(dir, level, &kept, &mut report)?;
    let mut names = Names {
        from: &level.name,
        to: &world.level,
        files: file_names,
        materials: HashMap::new(),
    };
    let mut ids = known_ids(world);

    let mut materials = vec![];
    let mut used_materials = vec![];
    // Reflections are named by other materials, so their own names must be known first.
    let mut order: Vec<(&String, &Value)> = level.materials.iter().collect();
    order.sort_by_key(|(_, m)| m.get("cubemap").is_some_and(Value::is_string));
    for (name, original) in order {
        let mut value = original.clone();
        value
            .as_object_mut()
            .with_context(|| format!("material {name} is not a JSON object"))?
            .iter_mut()
            .for_each(|(k, v)| names.value(k, v));
        let called = |new: &str| {
            let mut v = value.clone();
            for key in ["name", "mapTo", "internalName"] {
                if v[key] == **name {
                    v[key] = new.into();
                }
            }
            v
        };
        let (new, free) = settle(name, numbered, |candidate| {
            if candidate != name && level.materials.contains_key(candidate) {
                return Ok(Place::Other);
            }
            let Some(there) = world.materials.get(candidate) else {
                return Ok(Place::Free);
            };
            let (mut a, mut b) = (called(candidate), serde_json::from_str(&there.json)?);
            for v in [&mut a, &mut b] {
                v.as_object_mut().map(|o| o.remove(ID));
            }
            Ok(match alike(&a, &b) {
                true => Place::Same,
                false => Place::Other,
            })
        })?;
        report.materials.note(name, &new, free);
        if free {
            let mut v = called(&new);
            if let Some(f) = v.as_object_mut() {
                report.new_ids += own_id(f, &mut ids) as usize;
            }
            materials.push(Material::parse(&new, &v)?);
        } else {
            used_materials.push(world.materials[new.as_str()].clone());
        }
        if new != *name {
            names.materials.insert(name.clone(), new);
        }
    }

    let settled: Vec<(&Shape, Shape, bool)> = incoming
        .shapes
        .par_iter()
        .map(|s| {
            let new = s.renamed(s.name.clone(), &names.materials);
            let base = s.name.strip_suffix(".dae").unwrap_or(&s.name);
            let number = |_: &str, n| format!("{base}_{n}.dae");
            let (name, free) = settle(&s.name, number, |candidate| {
                if candidate != &*s.name && own_shapes.contains(candidate) {
                    return Ok(Place::Other);
                }
                Ok(match world.shapes.get(candidate) {
                    None => Place::Free,
                    Some(there) if there.same_content(&new) => Place::Same,
                    Some(_) => Place::Other,
                })
            })?;
            Ok((s, new.renamed(name.into(), &HashMap::new()), free))
        })
        .collect::<Result<_>>()?;
    let mut shapes = vec![];
    let mut used_shapes = vec![];
    // Name in the level -> name, triangles, middle and material slots in the project.
    let mut placed: HashMap<&str, (Arc<str>, u32, Vec3, usize)> = HashMap::new();
    for (old, new, free) in settled {
        report.shapes.note(&old.name, &new.name, free);
        let slots = new.materials().len();
        placed.insert(
            &old.name,
            (new.name.clone(), new.triangles(), new.center(), slots),
        );
        if free {
            report.triangles[0] += new.triangles() as u64;
            shapes.push(new);
        } else {
            used_shapes.push((new.name.clone(), world.shapes[&new.name].hash));
        }
    }
    for name in &report.borrowed_shapes {
        let (key, s) = world
            .shapes
            .get_key_value(name.as_str())
            .context("just seen")?;
        let about = (key.clone(), s.triangles(), s.center(), s.materials().len());
        placed.insert(key, about);
        used_shapes.push((key.clone(), s.hash));
    }

    let mut taken: HashSet<String> = world.objects.values().map(|o| o.name.clone()).collect();
    let own_names: HashSet<&str> = kept.iter().map(|o| o.name.as_str()).collect();
    let mut in_use: HashSet<Arc<str>> = world
        .objects
        .values()
        .filter_map(|o| o.shape.clone())
        .collect();
    let before = world.slots();
    report.slots = [before, before];
    let mut objects = vec![];
    let mut points = vec![];
    let mut filled: HashSet<&str> = HashSet::new();
    let mut adopt = |o: &Object| -> Result<Object> {
        let mut o = o.clone();
        let mut fields = o.fields();
        fields.iter_mut().for_each(|(k, v)| names.value(k, v));
        report.new_ids += own_id(&mut fields, &mut ids) as usize;
        o.extra = serde_json::to_string(&fields)?;
        Ok(o)
    };
    for old in &kept {
        let mut o = adopt(old)?;
        *report.objects.entry(o.class.to_string()).or_default() += 1;
        // The game finds AI roads by name: of two with the same name it would drive one twice.
        if !o.name.is_empty() && !taken.insert(o.name.clone()) {
            o.name = (2..)
                .map(|n| numbered(&old.name, n))
                .find(|n| !own_names.contains(n.as_str()) && taken.insert(n.clone()))
                .expect("endless");
            report.renamed_objects += 1;
        }
        let mut at = o.position();
        if let Some(s) = &old.shape {
            let (name, triangles, center, slots) = &placed[&**s];
            at = o.transform().transform_point3(*center);
            report.triangles[1] += *triangles as u64;
            if in_use.insert(name.clone()) {
                report.slots[1] += slots;
            }
            o.shape = Some(name.clone());
        }
        points.push(at);
        let mut group = &*old.group;
        while filled.insert(group) {
            group = group.rsplit_once('/').map_or("", |g| g.0);
        }
        objects.push(o);
    }
    (report.min, report.max) = bounds(points.into_iter());
    let there: HashSet<(&str, &str)> = world
        .objects
        .values()
        .filter(|o| &*o.class == "SimGroup")
        .map(|o| (&*o.group, o.name.as_str()))
        .collect();
    for g in level.objects.iter().filter(|o| &*o.class == "SimGroup") {
        let full = format!("{}/{}", g.group, g.name);
        if filled.contains(full.as_str()) && !there.contains(&(&*g.group, g.name.as_str())) {
            objects.push(adopt(g)?);
            report.groups += 1;
        }
    }
    Ok(LevelPlan {
        from: level.root.clone(),
        objects,
        shapes,
        materials,
        copies,
        used_shapes,
        used_materials,
        report,
    })
}

impl Plan for LevelPlan {
    type Done = Merged;

    fn count(self) -> Merged {
        self.report
    }

    fn copies(&self) -> &[(PathBuf, String)] {
        &self.copies
    }

    fn why(&self) -> String {
        format!("merge of {}", self.from.display())
    }

    fn commit(self, world: &mut World, by: &str, why: &str) -> Result<Option<Merged>> {
        let still = self
            .used_shapes
            .iter()
            .all(|(k, hash)| world.shapes.get(k).is_some_and(|s| s.hash == *hash))
            && self
                .used_materials
                .iter()
                .all(|m| world.materials.get(m.name.as_str()) == Some(m))
            && self
                .shapes
                .iter()
                .all(|s| !world.shapes.contains_key(&s.name))
            && self
                .materials
                .iter()
                .all(|m| !world.materials.contains_key(m.name.as_str()));
        if !still {
            return Ok(None);
        }
        let draft = Draft {
            objects: self
                .objects
                .into_iter()
                .map(|o| (world.new_id(), Some(o)))
                .collect(),
            shapes: self
                .shapes
                .into_iter()
                .map(|s| (s.name.clone(), Some(s)))
                .collect(),
            materials: self
                .materials
                .into_iter()
                .map(|m| (m.name.as_str().into(), Some(m)))
                .collect(),
            files: vec![],
        };
        let rev = world.change(by, why, draft)?.rev;
        Ok(Some(Merged { rev, ..self.report }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dae;
    use crate::level::{export, import};
    use crate::model::{Part, Vertex};
    use crate::store::{Project, Snapshot};
    use serde_json::json;

    /// Folder that goes away with the test.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("agentic-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn write(path: PathBuf, content: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn slab(name: &str, x: f32, material: &str) -> Shape {
        let corner = |a, b| Vertex {
            pos: [a, b, 0.0],
            normal: [0, 0],
            uv: [a, b],
        };
        let part = Part {
            node: "a_a2".into(),
            detail: 2,
            material: material.into(),
            first_vertex: 0,
            vertex_count: 3,
            first_index: 0,
            index_count: 3,
        };
        let vertices = vec![corner(0., 0.), corner(x, 0.), corner(0., 1.)];
        Shape::new(
            name.into(),
            vec![part],
            vertices,
            vec![0, 1, 2],
            false,
            None,
            None,
        )
    }

    /// A level with one post that every level shares, and a slab, material and picture that depend on `width`.
    fn level(dir: &Path, name: &str, tile: &str, width: f32) {
        let main = dir.join("main");
        let line = |v: Value| format!("{v}\n");
        let shape = |file: &str| format!("/levels/{name}/art/{file}.dae");
        write(dir.join("info.json"), "{}");
        write(dir.join("signals.json"), name);
        write(
            main.join("items.level.json"),
            line(json!({"name": "MissionGroup", "class": "SimGroup", "persistentId": "root"})),
        );
        write(
            main.join("MissionGroup/items.level.json"),
            line(json!({"name": tile, "class": "SimGroup", "persistentId": tile}))
                + &line(json!({"name": "sky", "class": "ScatterSky", "persistentId": "sky"}))
                + &line(json!({"name": "spawn", "class": "SpawnSphere", "position": [0, 0, 0]})),
        );
        let object = |id: &str, file: &str, x: f32| json!({"class": "TSStatic", "persistentId": id, "position": [x, 0, 0], "shapeName": shape(file)});
        write(
            main.join("MissionGroup")
                .join(tile)
                .join("items.level.json"),
            line(object("slab", "slab", width))
                + &line(object("post", "post", 5.0))
                + &line(
                    json!({"class": "DecalRoad", "name": "road_0", "persistentId": tile.to_owned() + "road",
                    "position": [0, 0, 0], "material": "paving", "nodes": [[0, 0, 0, 4], [9, 0, 0, 4]]}),
                ),
        );
        let material = |m: &str, file: &str| {
            json!({"name": m, "mapTo": m, "class": "Material",
                "Stages": [{"baseColorMap": format!("/levels/{name}/art/tex/{file}.color.png")}]})
        };
        write(
            dir.join("art/main.materials.json"),
            json!({"paving": material("paving", "paving"), "steel": material("steel", "steel")})
                .to_string(),
        );
        write(dir.join("art/tex/paving.color.png"), width.to_string());
        write(dir.join("art/tex/steel.color.png"), "steel");
        for (file, x, m) in [("slab", width, "paving"), ("post", 0.5, "steel")] {
            write(
                dir.join(format!("art/{file}.dae")),
                dae::write(&slab(file, x, m)),
            );
        }
    }

    fn contents(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        files(dir)
            .unwrap()
            .into_iter()
            .filter(|p| !p.ends_with(".agentic-export.json"))
            .map(|p| {
                let name = p.strip_prefix(dir).unwrap().to_string_lossy().into_owned();
                (name, fs::read(p).unwrap())
            })
            .collect()
    }

    fn exported(world: &World, project: &Path, to: PathBuf) -> BTreeMap<String, Vec<u8>> {
        export(world, project, &to, &world.level).unwrap();
        contents(&to)
    }

    fn merge(world: &mut World, project: &Path, from: &Path) -> Merged {
        let incoming = read(from, project, &|_| {}).unwrap();
        let plan = plan(&world.frozen(), project, &incoming).unwrap();
        copy_files(project, plan.copies()).unwrap();
        plan.commit(world, "a", "merge").unwrap().unwrap()
    }

    #[test]
    fn a_merge_can_be_undone_and_done_again() {
        let t = Temp::new("merge-undo");
        level(&t.0.join("one"), "one", "tile", 1.0);
        level(&t.0.join("two"), "two", "other", 2.0);
        let dir = t.0.join("project");
        import(&t.0.join("one"), &dir, &|_| {}).unwrap();
        let (mut project, mut world) = Project::open(&dir).unwrap();
        let before = exported(&world, &dir, t.0.join("before"));
        let rev = merge(&mut world, &dir, &t.0.join("two")).rev;
        let merged = exported(&world, &dir, t.0.join("merged"));
        assert_ne!(before, merged);
        // Also after the models have moved from the scratch file into the project.
        let saved = project.save(Snapshot::of(&world)).unwrap();
        assert_eq!(saved.len(), 1);
        world.read_from_pack(&saved);
        world.undo(rev, "a").unwrap();
        assert_eq!(before, exported(&world, &dir, t.0.join("undone")));
        let undo = world.rev;
        project.save(Snapshot::of(&world)).unwrap();
        let (_, mut world) = Project::open(&dir).unwrap();
        world.undo(undo, "a").unwrap();
        assert_eq!(merged, exported(&world, &dir, t.0.join("again")));
        assert!(
            files(&dir)
                .unwrap()
                .iter()
                .all(|p| p.extension().is_none_or(|e| e != "tmp"))
        );
    }

    #[test]
    fn what_is_the_same_is_reused_and_what_only_has_the_same_name_is_renamed() {
        let t = Temp::new("merge-names");
        level(&t.0.join("one"), "one", "tile", 1.0);
        level(&t.0.join("two"), "two", "other", 2.0);
        let dir = t.0.join("project");
        import(&t.0.join("one"), &dir, &|_| {}).unwrap();
        let (_, mut world) = Project::open(&dir).unwrap();
        let m = merge(&mut world, &dir, &t.0.join("two"));
        for tally in [&m.shapes, &m.materials, &m.files] {
            assert_eq!((tally.new, tally.reused, tally.renamed.len()), (1, 1, 1));
        }
        assert_eq!(m.shapes.renamed["art/slab.dae"], "art/slab_2.dae");
        assert_eq!(
            m.files.renamed["art/tex/paving.color"],
            "art/tex/paving_2.color"
        );
        // The slab and the post are in both levels, and so is the name of the road.
        assert_eq!((m.new_ids, m.renamed_objects), (2, 1));
        assert_eq!(m.slots, [2, 3]);
        assert_eq!(m.left_files, ["signals.json"]);
        assert_eq!(m.skipped.values().sum::<usize>(), 2);
        assert_eq!(world.shapes["art/slab.dae"].materials(), ["paving"]);
        assert_eq!(world.shapes["art/slab_2.dae"].materials(), ["paving_2"]);
        let new = &world.materials["paving_2"];
        assert_eq!(
            new.base.as_deref(),
            Some("/levels/one/art/tex/paving_2.color.png")
        );
        assert!(new.json.contains("\"mapTo\":\"paving_2\""));

        // Once more: everything is known by now, under its new name.
        let m = merge(&mut world, &dir, &t.0.join("two"));
        assert_eq!((m.shapes.new, m.materials.new, m.files.new), (0, 0, 0));
        assert_eq!(m.shapes.renamed["art/slab.dae"], "art/slab_2.dae");
    }

    #[test]
    fn an_export_after_a_merge_holds_both() {
        let t = Temp::new("merge-export");
        level(&t.0.join("one"), "one", "tile", 1.0);
        level(&t.0.join("two"), "two", "other", 2.0);
        let dir = t.0.join("project");
        import(&t.0.join("one"), &dir, &|_| {}).unwrap();
        let (_, mut world) = Project::open(&dir).unwrap();
        merge(&mut world, &dir, &t.0.join("two"));
        let out = exported(&world, &dir, t.0.join("out"));
        for (file, content) in [("paving", "1"), ("paving_2", "2"), ("steel", "steel")] {
            assert_eq!(
                out[&format!("art/tex/{file}.color.png")],
                content.as_bytes()
            );
        }
        assert_eq!(out["signals.json"], b"one");
        for file in ["slab", "slab_2", "post"] {
            assert!(out.contains_key(&format!("art/{file}.dae")));
        }
        let text = |name: &str| String::from_utf8(out[name].clone()).unwrap();
        let scene = text("main/MissionGroup/items.level.json");
        assert_eq!(scene.lines().count(), 4, "{scene}");
        let tile = text("main/MissionGroup/tile/items.level.json");
        let other = text("main/MissionGroup/other/items.level.json");
        assert_eq!((tile.lines().count(), other.lines().count()), (3, 3));
        assert!(other.contains("/levels/one/art/slab_2.dae"));
        assert!(other.contains("\"material\":\"paving_2\"") && other.contains("\"road_0_2\""));
        let ids: Vec<&str> = out
            .iter()
            .filter(|(n, _)| n.ends_with("items.level.json"))
            .flat_map(|(_, c)| std::str::from_utf8(c).unwrap().split(ID).skip(1))
            .map(|s| s.split('"').nth(2).unwrap())
            .collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
        assert!(
            !out.values()
                .any(|c| c.windows(12).any(|w| w == b"/levels/two/"))
        );
    }

    #[test]
    fn a_plan_is_refused_when_somebody_took_the_name() {
        let t = Temp::new("merge-late");
        level(&t.0.join("one"), "one", "tile", 1.0);
        level(&t.0.join("two"), "two", "other", 2.0);
        let dir = t.0.join("project");
        import(&t.0.join("one"), &dir, &|_| {}).unwrap();
        let (_, mut world) = Project::open(&dir).unwrap();
        let incoming = read(&t.0.join("two"), &dir, &|_| {}).unwrap();
        let old = plan(&world.frozen(), &dir, &incoming).unwrap();
        let name: Arc<str> = "art/slab_2.dae".into();
        let draft = Draft {
            shapes: vec![(name.clone(), Some(slab(&name, 7.0, "steel")))],
            ..Default::default()
        };
        world.commit("b", "in between", draft);
        let rev = world.rev;
        assert!(old.commit(&mut world, "a", "merge").unwrap().is_none());
        assert_eq!(world.rev, rev);
        let new = plan(&world.frozen(), &dir, &incoming).unwrap();
        let done = new.commit(&mut world, "a", "merge").unwrap().unwrap();
        assert_eq!(done.shapes.renamed["art/slab.dae"], "art/slab_3.dae");
    }
}
