//! Reading and writing BeamNG level folders.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::dae;
use crate::join::Joined;
use crate::labels;
use crate::model::{Fnv, Material, Object, Shape, World, now};
use crate::store::{PackWriter, Project, merged_files};
use crate::stream;

pub(crate) const MANIFEST: &str = ".agentic-export.json";
const MATERIALS: &str = "art/generated/main.materials.json";

pub(crate) fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = vec![];
    let mut open = vec![dir.to_owned()];
    while let Some(d) = open.pop() {
        for e in fs::read_dir(&d).with_context(|| format!("cannot read {}", d.display()))? {
            let e = e?;
            match e.file_type()?.is_dir() {
                true => open.push(e.path()),
                false => out.push(e.path()),
            }
        }
    }
    out.sort();
    Ok(out)
}

fn triple(v: Option<Value>) -> Option<[f64; 3]> {
    let v = v?;
    let a = v.as_array()?;
    Some([
        a.first()?.as_f64()?,
        a.get(1)?.as_f64()?,
        a.get(2)?.as_f64()?,
    ])
}

pub(crate) fn read_object(world: &World, group: &Arc<str>, line: &str) -> Result<Object> {
    let Value::Object(mut f) = serde_json::from_str(line)? else {
        bail!("not an object: {line}")
    };
    let mut text = |key: &str| match f.remove(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    };
    let class = text("class").context("object without class")?;
    let name = text("name").unwrap_or_default();
    let shape = text("shapeName");
    let parent = text("__parent");
    let parent_of_group = group.rsplit('/').next().unwrap_or("");
    let rot = f.remove("rotationMatrix").and_then(|v| {
        let a: Vec<f64> = v.as_array()?.iter().filter_map(Value::as_f64).collect();
        <[f64; 9]>::try_from(a).ok()
    });
    let nodes = match f.remove("nodes") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|n| {
                let n: Vec<f64> = n
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_f64)
                    .collect();
                <[f64; 4]>::try_from(n)
                    .map_err(|n| anyhow::anyhow!("road node with {} numbers", n.len()))
            })
            .collect::<Result<_>>()?,
        _ => vec![],
    };
    let shape = match shape {
        Some(s) => match world.local_path(&s) {
            Some(local) => Some(local.into()),
            None => {
                f.insert("shapeName".into(), s.into());
                None
            }
        },
        None => None,
    };
    if let Some(p) = parent.filter(|p| p != parent_of_group) {
        f.insert("__parent".into(), p.into());
    }
    let pos = triple(f.remove("position"));
    if pos.is_none() {
        f.insert("_no_position".into(), true.into());
    }
    Ok(Object {
        id: 0,
        class: class.into(),
        group: group.clone(),
        name,
        pos: pos.unwrap_or_default(),
        rot,
        scale: triple(f.remove("scale")),
        shape,
        nodes,
        extra: serde_json::to_string(&f)?,
        tile: None,
        rev: 0,
        by: "import".into(),
        why: "".into(),
        at: now(),
    })
}

pub(crate) fn write_object(world: &World, level: &str, o: &Object) -> Map<String, Value> {
    let renamed;
    let extra = match level == world.level {
        true => &o.extra,
        false => {
            renamed = o.extra.replace(
                &format!("/levels/{}/", world.level),
                &format!("/levels/{level}/"),
            );
            &renamed
        }
    };
    let mut f: Map<String, Value> = serde_json::from_str(extra).unwrap_or_default();
    f.insert("class".into(), (*o.class).into());
    if !o.name.is_empty() {
        f.insert("name".into(), o.name.clone().into());
    }
    if !f.contains_key("__parent")
        && let Some((_, parent)) = o.group.rsplit_once('/')
    {
        f.insert("__parent".into(), parent.into());
    }
    if f.remove("_no_position").is_none() {
        f.insert("position".into(), json!(o.pos));
    }
    if let Some(r) = o.rot {
        f.insert("rotationMatrix".into(), json!(r));
    }
    if let Some(s) = o.scale {
        f.insert("scale".into(), json!(s));
    }
    if let Some(s) = &o.shape {
        f.insert("shapeName".into(), format!("/levels/{level}/{s}").into());
    }
    if !o.nodes.is_empty() {
        f.insert("nodes".into(), json!(o.nodes));
    }
    f.entry("persistentId")
        .or_insert_with(|| persistent_id(&format!("{}/{}", world.level, o.id)).into());
    f
}

pub(crate) fn persistent_id(of: &str) -> String {
    let mut a = Fnv(1);
    let mut b = Fnv(2);
    a.write(of.as_bytes());
    b.write(of.as_bytes());
    let h = format!("{:016x}{:016x}", a.0, b.0);
    format!(
        "{}-{}-5{}-a{}-{}",
        &h[..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..]
    )
}

/// What a level folder holds, with the models still unread.
pub(crate) struct Level {
    pub root: PathBuf,
    pub name: String,
    pub objects: Vec<Object>,
    pub materials: BTreeMap<String, Value>,
    pub shapes: Vec<PathBuf>,
    /// Textures and everything else that is copied as it is.
    pub others: Vec<PathBuf>,
}

impl Level {
    pub fn read(from: &Path) -> Result<Self> {
        if !from.join("info.json").is_file() {
            bail!(
                "{} is not a BeamNG level: it has no info.json",
                from.display()
            );
        }
        let all = files(from)?;
        let is_items = |p: &Path| p.file_name().is_some_and(|n| n == "items.level.json");
        let is_materials = |p: &Path| p.to_string_lossy().ends_with(".materials.json");
        // What an export added to load the level by distance is undone: see `stream.rs`.
        let added = |p: &Path| {
            let name = relative(from, p);
            [stream::FOLDER, stream::GROUP]
                .iter()
                .any(|f| name.strip_prefix(f).is_some_and(|n| n.starts_with('/')))
        };
        let all: Vec<PathBuf> = all.into_iter().filter(|p| !added(p)).collect();
        let streamed = stream::read(from)?;

        let mut scenes: Vec<(Arc<str>, String)> = vec![];
        for p in all.iter().filter(|p| is_items(p)) {
            let group = relative(from, p.parent().unwrap_or(from));
            scenes.push((group.into(), fs::read_to_string(p)?));
        }
        // The folder may be called otherwise than the level inside it says.
        let moved = streamed
            .iter()
            .filter_map(|(_, f)| f.get("shapeName")?.as_str());
        let name = scenes
            .iter()
            .map(|(_, s)| s.as_str())
            .find_map(|s| {
                s.split("\"/levels/")
                    .nth(1)?
                    .split('/')
                    .next()
                    .map(str::to_owned)
            })
            .or_else(|| {
                let mut paths = moved.map(|p| p.trim_start_matches('/'));
                paths.find_map(|p| Some(p.strip_prefix("levels/")?.split('/').next()?.to_owned()))
            })
            .or_else(|| from.file_name().map(|n| n.to_string_lossy().into_owned()))
            .context("the level has no name")?;
        let world = World {
            level: name.clone(),
            ..Default::default()
        };
        let added = stream::group_line();
        let mut objects = vec![];
        for (group, text) in &scenes {
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                if line == added.trim_end() {
                    continue;
                }
                objects
                    .push(read_object(&world, group, line).with_context(|| format!("in {group}"))?);
            }
        }
        for (group, fields) in streamed {
            let line = Value::Object(fields).to_string();
            let group: Arc<str> = group.into();
            objects.push(read_object(&world, &group, &line)?);
        }
        let mut materials = BTreeMap::new();
        for p in all.iter().filter(|p| is_materials(p)) {
            let v: Map<String, Value> = serde_json::from_str(&fs::read_to_string(p)?)
                .with_context(|| format!("in {}", p.display()))?;
            materials.extend(v);
        }
        let ends = |p: &Path, end: &str| p.to_string_lossy().ends_with(end);
        let skip = |p: &Path| {
            ends(p, ".dae")
                || ends(p, ".cdae")
                || is_items(p)
                || is_materials(p)
                || ends(p, "_export_stats.json")
                || ends(p, "tex_manifest.json")
                || ends(p, MANIFEST)
        };
        Ok(Self {
            root: from.to_owned(),
            name,
            objects,
            materials,
            shapes: all.iter().filter(|p| ends(p, ".dae")).cloned().collect(),
            others: all.iter().filter(|p| !skip(p)).cloned().collect(),
        })
    }

    pub fn relative(&self, p: &Path) -> String {
        relative(&self.root, p)
    }

    /// Hands every model to `keep`, from several threads at once and in any order.
    pub fn read_shapes(
        &self,
        progress: &(dyn Fn(String) + Sync),
        keep: impl Fn(Shape) -> Result<()> + Sync,
    ) -> Result<()> {
        let total = self.shapes.len();
        let done = AtomicUsize::new(0);
        self.shapes.par_iter().try_for_each(|p| {
            keep(dae::read(&self.relative(p), &fs::read_to_string(p)?)?)?;
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_multiple_of(50) || n == total {
                progress(format!("models {n} of {total}"));
            }
            Ok(())
        })
    }
}

/// The name of a file as the map has it: with `/` between the folders, on Windows too.
pub(crate) fn relative(root: &Path, p: &Path) -> String {
    let parts = p.strip_prefix(root).unwrap_or(p).components();
    let parts: Vec<_> = parts.map(|c| c.as_os_str().to_string_lossy()).collect();
    parts.join("/")
}

/// Turns a level folder into a new project folder. The level itself is only read.
pub fn import(from: &Path, to: &Path, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    if to.exists() && fs::read_dir(to)?.next().is_some() {
        bail!("{} is not empty", to.display());
    }
    progress("reading the scene".into());
    let mut level = Level::read(from)?;
    let mut world = World {
        level: level.name.clone(),
        ..Default::default()
    };
    for mut o in std::mem::take(&mut level.objects) {
        o.id = world.new_id();
        world.objects.insert(o.id, Arc::new(o));
    }
    for (name, m) in &level.materials {
        world
            .materials
            .insert(name.as_str().into(), Arc::new(Material::parse(name, m)?));
    }

    fs::create_dir_all(to.join("level"))?;
    let done = Mutex::new((PackWriter::create(to)?, vec![]));
    level.read_shapes(progress, |shape| {
        let mut d = done.lock();
        d.0.add(&shape)?;
        d.1.push(Arc::new(shape));
        Ok(())
    })?;
    let (pack, list) = done.into_inner();
    world.shapes = list.into_iter().map(|s| (s.name.clone(), s)).collect();

    progress("copying textures and other files".into());
    level.others.par_iter().try_for_each(|p| -> Result<()> {
        let target = to.join("level").join(level.relative(p));
        fs::create_dir_all(target.parent().unwrap_or(to))?;
        fs::copy(p, target)?;
        Ok(())
    })?;
    let name = to
        .file_name()
        .map_or(level.name.clone(), |n| n.to_string_lossy().into_owned());
    Project::create(to, &name, &level.name, pack, &world)?;
    Ok(())
}

/// A path without its last extension: the game finds a .dds also when a material asks for the .png.
pub(crate) fn stem(path: &str) -> &str {
    match path.rfind('.') {
        Some(dot) if !path[dot..].contains('/') => &path[..dot],
        _ => path,
    }
}

/// Stems of all files of the level that a text of JSON names.
pub(crate) fn files_in<'a>(world: &'a World, json: &'a str) -> impl Iterator<Item = &'a str> {
    json.split('"')
        .filter(|s| s.contains('/') && !s.contains("://"))
        .filter_map(|s| world.local_path(s))
        .map(stem)
}

fn used_files(world: &World) -> HashSet<&str> {
    let materials = world.materials.values().map(|m| m.json.as_str());
    let objects = world.objects.values().map(|o| o.extra.as_str());
    materials
        .chain(objects)
        .flat_map(|json| files_in(world, json))
        .collect()
}

#[derive(Default, Serialize, Deserialize)]
struct Manifest {
    level: String,
    /// Path in the level -> fingerprint of what it was written from.
    files: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub struct Exported {
    pub written: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub shapes: usize,
    /// Objects that the game loads by distance, because the map is too large to load at once.
    pub streamed: usize,
}

/// Writes the level to `out`, touching only files whose content changed since the previous export to that folder.
/// Refuses a folder that holds anything not written by an earlier export. A map that the game cannot hold at once is
/// written so that it loads by distance.
pub fn export(world: &World, project: &Path, out: &Path, level: &str) -> Result<Exported> {
    export_with(world, project, out, level, Some(stream::Budget::default()))
}

/// As [`export`], with what may be loaded at once; without a budget every object is in the level file.
pub fn export_with(
    world: &World,
    project: &Path,
    out: &Path,
    level: &str,
    budget: Option<stream::Budget>,
) -> Result<Exported> {
    let old: Manifest = match fs::read(out.join(MANIFEST)) {
        Ok(b) => serde_json::from_slice(&b)?,
        Err(_) if out.exists() && fs::read_dir(out)?.next().is_some() => bail!(
            "{} already holds files that this program did not write; choose an empty folder",
            out.display()
        ),
        Err(_) => Manifest::default(),
    };
    let missing: BTreeSet<&str> = world
        .objects
        .values()
        .filter_map(|o| o.shape.as_deref())
        .filter(|s| !world.shapes.contains_key(*s))
        .collect();
    if !missing.is_empty() {
        bail!(
            "objects use shapes that do not exist: {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        );
    }

    // The script of the level is ours to write, unless it came with one of its own: then nothing loads by distance.
    let script = project.join("level").join(labels::SCRIPT_FILE);
    let ours = match fs::read(&script) {
        Ok(theirs) => theirs.starts_with(labels::SCRIPT_MARK.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", script.display())),
    };
    let plan = budget
        .filter(|_| ours)
        .and_then(|b| stream::plan(world, level, &project.join("level"), b));
    let streams = |o: &Object| plan.as_ref().is_some_and(|p| p.streamed.contains(&o.id));

    enum Source<'a> {
        Shape(&'a Shape),
        Joined(&'a Joined<'a>),
        Text(String),
        Copy(PathBuf),
        Bytes(Vec<u8>),
    }
    let mut jobs: BTreeMap<String, (String, Source)> = BTreeMap::new();
    let used: HashSet<&Arc<str>> = world
        .objects
        .values()
        .filter_map(|o| o.shape.as_ref())
        .collect();
    for s in used.iter().filter_map(|s| world.shapes.get(*s)) {
        jobs.insert(
            s.name.to_string(),
            (format!("{:016x}", s.hash), Source::Shape(s)),
        );
    }
    let shapes = jobs.len();

    for s in plan.iter().flat_map(|p| &p.shapes) {
        jobs.insert(
            s.name.to_string(),
            (format!("{:016x}", s.hash), Source::Shape(s)),
        );
    }

    for j in plan.iter().flat_map(|p| &p.joined) {
        jobs.insert(
            j.name.clone(),
            (format!("{:016x}", j.print()), Source::Joined(j)),
        );
    }

    let mut text = |path: String, content: String| {
        let mut h = Fnv(3);
        h.write(content.as_bytes());
        jobs.insert(path, (format!("{:016x}", h.0), Source::Text(content)));
    };
    let mut groups: BTreeMap<&str, Vec<&Object>> = BTreeMap::new();
    for o in world.objects.values().filter(|o| !streams(o)) {
        groups.entry(&o.group).or_default().push(o);
    }
    if plan.is_some() {
        groups.entry(stream::GROUP).or_default();
    }
    let known: HashSet<String> = world
        .objects
        .values()
        .filter(|o| &*o.class == "SimGroup")
        .map(|o| format!("{}/{}", o.group, o.name))
        .collect();
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for (group, objects) in &groups {
        let list = lines.entry(group.to_string()).or_default();
        for o in objects {
            list.push_str(&serde_json::to_string(&write_object(world, level, o))?);
            list.push('\n');
        }
        if let Some(p) = plan.as_ref().filter(|_| *group == stream::GROUP) {
            list.push_str(&p.lines);
        }
        // Every folder of the scene tree needs its SimGroup in the folder above.
        let mut path = *group;
        while let Some((above, name)) = path.rsplit_once('/') {
            if above == "main" || known.contains(path) {
                break;
            }
            let parent = above.rsplit('/').next().unwrap_or("");
            let line = match path == stream::GROUP {
                true => stream::group_line(),
                false => format!(
                    "{}\n",
                    json!({"name": name, "class": "SimGroup", "__parent": parent, "persistentId": persistent_id(path)})
                ),
            };
            let list = lines.entry(above.to_owned()).or_default();
            if !list.contains(&line) {
                list.push_str(&line);
            }
            path = above;
        }
    }
    for (group, content) in lines {
        text(format!("{group}/items.level.json"), content);
    }
    let mut materials = Map::new();
    for m in world.materials.values() {
        let json = m.json.replace(
            &format!("/levels/{}/", world.level),
            &format!("/levels/{level}/"),
        );
        materials.insert(m.name.clone(), serde_json::from_str(&json)?);
    }
    text(MATERIALS.into(), serde_json::to_string_pretty(&materials)?);
    for (path, content) in plan.iter().flat_map(|p| &p.files) {
        let mut h = Fnv(3);
        h.write(content);
        jobs.insert(
            path.to_string(),
            (format!("{:016x}", h.0), Source::Bytes(content.clone())),
        );
    }
    let raw = project.join("level");
    // What an undone merge left in the project stays out of the level.
    let merged = merged_files(project)?;
    let used = match merged.is_empty() {
        true => HashSet::new(),
        false => used_files(world),
    };
    for (name, f) in &world.files {
        jobs.insert(name.to_string(), (f.version(), Source::Bytes(f.bytes()?)));
    }
    // Area names on the map of the game, and loading by distance.
    if ours && (plan.is_some() || labels::read(world)?.iter().any(labels::Label::is_area)) {
        let mut h = Fnv(3);
        h.write(labels::SCRIPT.as_bytes());
        jobs.insert(
            labels::SCRIPT_FILE.into(),
            (format!("{:016x}", h.0), Source::Text(labels::SCRIPT.into())),
        );
    }
    for p in files(&raw)? {
        let name = relative(&raw, &p);
        // An imported export brings our script along: only the one above goes out.
        if crate::files::loose(&name) || (ours && name == labels::SCRIPT_FILE) {
            continue;
        }
        if merged.contains(&name) && !used.contains(stem(&name)) {
            continue;
        }
        let meta = fs::metadata(&p)?;
        let modified = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_micros();
        jobs.insert(
            name,
            (format!("{}-{modified}", meta.len()), Source::Copy(p)),
        );
    }

    let same = old.level == level;
    let todo: Vec<_> = jobs
        .iter()
        .filter(|(path, (print, _))| {
            !(same && old.files.get(*path) == Some(print) && out.join(path).is_file())
        })
        .collect();
    todo.par_iter()
        .try_for_each(|(path, (_, source))| -> Result<()> {
            let target = out.join(path);
            fs::create_dir_all(target.parent().unwrap_or(out))?;
            match source {
                Source::Shape(s) => fs::write(&target, dae::write(s))?,
                Source::Joined(j) => fs::write(&target, dae::write(&j.shape()))?,
                Source::Text(t) => fs::write(&target, t)?,
                Source::Bytes(b) => fs::write(&target, b)?,
                Source::Copy(from) => {
                    fs::copy(from, &target)?;
                }
            }
            Ok(())
        })?;
    let mut removed = 0;
    for path in old.files.keys().filter(|p| !jobs.contains_key(*p)) {
        removed += fs::remove_file(out.join(path)).is_ok() as usize;
    }
    let result = Exported {
        written: todo.len(),
        unchanged: jobs.len() - todo.len(),
        removed,
        shapes,
        streamed: plan.as_ref().map_or(0, |p| p.streamed.len()),
    };
    let manifest = Manifest {
        level: level.into(),
        files: jobs.into_iter().map(|(p, (print, _))| (p, print)).collect(),
    };
    fs::write(out.join(MANIFEST), serde_json::to_vec(&manifest)?)?;
    Ok(result)
}
