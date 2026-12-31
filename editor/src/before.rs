//! Projects as programs of before saved them, turned into what this one saves. The names in them are translated by [`shared::old`], as the
//! server does with tiles, so that a tile that nobody changed is still the same as the one on the server.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use shared::grid::Place;
use shared::old::{self, Left, OldModel, Translation};

use crate::files::{MapFile, MapFiles};
use crate::model::{Object, PackPos, Part};
use crate::store::{ChangeRecord, FileRecords, ShapeRecord, State};
use crate::tile::Known;

/// Of Agentic BeamNG Maps: objects did not know their tile.
pub const BEFORE_TILES: u32 = 1;
/// The last format with the names of the game.
pub const LAST: u32 = 2;

/// `T` is what it knew of its tile.
#[derive(Clone, Serialize, Deserialize)]
struct OldObject<T> {
    id: u64,
    class: Arc<str>,
    group: Arc<str>,
    name: String,
    pos: [f64; 3],
    rot: Option<[f64; 9]>,
    scale: Option<[f64; 3]>,
    shape: Option<Arc<str>>,
    nodes: Vec<[f64; 4]>,
    extra: String,
    tile: T,
    rev: u64,
    by: Arc<str>,
    why: Arc<str>,
    at: u64,
}

#[derive(Serialize, Deserialize)]
struct OldShape {
    name: Arc<str>,
    parts: Vec<Part>,
    min: [f32; 3],
    max: [f32; 3],
    collision_node: bool,
    billboard: Option<String>,
    script: Option<String>,
    hash: u64,
    at: PackPos,
}

type OldState<T> = State<OldObject<T>, OldShape>;

/// All that was in `state.bin`.
pub struct Read {
    pub state: State,
    pub files: FileRecords,
    pub touched: BTreeSet<Place>,
    pub left: Left,
}

/// `bytes` are unpacked, `level` is the name of the map in the paths of its pictures.
pub fn read(bytes: &[u8], format: u32, level: &str) -> Result<Read> {
    if format == BEFORE_TILES {
        let (mut old, _): (OldState<()>, _) = postcard::take_from_bytes(bytes)?;
        // The history would keep what is no longer on the map.
        old.history.clear();
        old.shapes.truncate(old.placed as usize);
        let (state, left) = state(old, level, &|()| None)?;
        return Ok(Read { state, files: FileRecords::default(), touched: BTreeSet::new(), left });
    }
    let (old, rest): (OldState<Option<Place>>, _) = postcard::take_from_bytes(bytes)?;
    // The first versions wrote no files behind the state, and later ones no touched tiles behind those.
    let (files, rest): (FileRecords, _) = match rest.is_empty() {
        true => (FileRecords::default(), rest),
        false => postcard::take_from_bytes(rest)?,
    };
    let touched = match rest.is_empty() {
        true => BTreeSet::new(),
        false => postcard::from_bytes(rest)?,
    };
    let (state, mut left) = state(old, level, &|t| *t)?;
    let files = records(files, level, &mut left)?;
    Ok(Read { state, files, touched, left })
}

fn state<T: Send + Sync>(old: OldState<T>, level: &str, tile: &(dyn Fn(&T) -> Option<Place> + Sync)) -> Result<(State, Left)> {
    let mut left = Left::default();
    let object = |o: &OldObject<T>, t: &mut Translation| -> Result<Option<Arc<Object>>> {
        let fields = serde_json::from_str(&o.extra).with_context(|| format!("the fields of object {}", o.id))?;
        let Some(new) = t.object(&o.class, &o.group, &o.name, fields) else {
            return Ok(None);
        };
        Ok(Some(Arc::new(Object {
            id: o.id,
            kind: new.kind,
            group: new.group.into(),
            name: new.name,
            pos: o.pos,
            rot: o.rot,
            scale: o.scale,
            shape: o.shape.clone(),
            nodes: o.nodes.clone(),
            extra: serde_json::to_string(&new.fields)?,
            tile: tile(&o.tile),
            rev: o.rev,
            by: o.by.clone(),
            why: o.why.clone(),
            at: o.at,
        })))
    };
    let objects = old.objects.par_chunks(4096).map(|part| {
        let mut t = Translation::of(level);
        let new = part.iter().map(|o| object(o, &mut t)).collect::<Result<Vec<_>>>()?;
        Ok((new, t.left))
    });
    let mut all = Vec::with_capacity(old.objects.len());
    for (part, more) in objects.collect::<Result<Vec<_>>>()? {
        all.extend(part.into_iter().flatten());
        left.add(more);
    }
    // What was left out of the history is in no map any more, so nobody needs to hear of it.
    let mut t = Translation::of(level);
    let mut history = Vec::with_capacity(old.history.len());
    for c in old.history {
        let mut objects = vec![];
        for (id, b, a) in c.objects {
            let mut new = |o: Option<Arc<OldObject<T>>>| o.map_or(Ok(None), |o| object(&o, &mut t));
            let (b, a) = (new(b)?, new(a)?);
            if b.is_some() || a.is_some() {
                objects.push((id, b, a));
            }
        }
        let mut material = |json: Option<String>| json.map(|j| material(&j, &mut t)).transpose();
        let materials = c.materials.into_iter().map(|(k, b, a)| Ok((k, material(b)?, material(a)?)));
        history.push(ChangeRecord {
            rev: c.rev,
            at: c.at,
            by: c.by,
            why: c.why,
            objects,
            shapes: c.shapes,
            materials: materials.collect::<Result<_>>()?,
        });
    }
    let mut t = Translation::of(level);
    let materials = old.materials.into_iter().map(|(name, json)| Ok((name, material(&json, &mut t)?)));
    let materials = materials.collect::<Result<_>>()?;
    left.add(t.left);
    let shapes = old.shapes.into_iter().map(|s| ShapeRecord {
        name: s.name,
        parts: s.parts,
        min: s.min,
        max: s.max,
        script: s.script,
        hash: s.hash,
        at: s.at,
    });
    let state = State {
        pack: old.pack,
        pack_len: old.pack_len,
        rev: old.rev,
        next_id: old.next_id,
        objects: all,
        shapes: shapes.collect(),
        placed: old.placed,
        materials,
        history,
    };
    Ok((state, left))
}

fn material(json: &str, t: &mut Translation) -> Result<String> {
    Ok(serde_json::to_string(&t.material(&serde_json::from_str(json)?))?)
}

/// None when nothing of it is left.
fn file(name: &str, f: &Arc<MapFile>, t: &mut Translation) -> Result<Option<Arc<MapFile>>> {
    let was: serde_json::Value = serde_json::from_slice(&f.bytes()?).with_context(|| format!("{name} is not JSON"))?;
    Ok(match t.loose(name, &was) {
        None => None,
        // As it was, so that a program that looks at the folder sees no change.
        Some((_, new)) if new == was => Some(f.clone()),
        Some((_, new)) => Some(Arc::new(MapFile::new(&serde_json::to_vec_pretty(&new)?))),
    })
}

fn records(old: FileRecords, level: &str, left: &mut Left) -> Result<FileRecords> {
    let mut t = Translation::of(level);
    let mut contents = vec![];
    let mut known: HashMap<(Arc<str>, u32), Option<u32>> = HashMap::new();
    let mut changes = vec![];
    for (rev, list) in old.changes {
        let mut new = vec![];
        for (name, b, a) in list {
            let mut number = |i: Option<u32>| -> Result<Option<u32>> {
                let Some(i) = i else { return Ok(None) };
                if let Some(known) = known.get(&(name.clone(), i)) {
                    return Ok(*known);
                }
                let f = old.contents.get(i as usize).context("a file of the history is missing")?;
                let now = file(&name, f, &mut t)?.map(|f| {
                    contents.push(f);
                    contents.len() as u32 - 1
                });
                known.insert((name.clone(), i), now);
                Ok(now)
            };
            let (b, a) = (number(b)?, number(a)?);
            new.push((old::file_name(&name).into(), b, a));
        }
        changes.push((rev, new));
    }
    left.add(t.left);
    Ok(FileRecords { contents, changes })
}

/// The files of the folder `level/` as they are called and written now.
pub fn files(old: &MapFiles, level: &str, left: &mut Left) -> Result<MapFiles> {
    let mut t = Translation::of(level);
    let mut new = MapFiles::new();
    for (name, f) in old {
        if let Some(f) = file(name, f, &mut t)? {
            new.insert(old::file_name(name).into(), f);
        }
    }
    left.add(t.left);
    Ok(new)
}

/// What is known of a tile that was fetched or published, from before this version.
pub fn known(text: &[u8]) -> Result<Known> {
    #[derive(Deserialize)]
    struct OldKnown {
        packs: BTreeMap<shared::api::Sha, shared::tile::Pack>,
        models: BTreeMap<Arc<str>, (u64, OldModel)>,
    }
    let old: OldKnown = serde_json::from_slice(text)?;
    let models = old.models.into_iter().map(|(k, (print, m))| (k, (print, m.into())));
    Ok(Known { packs: old.packs, models: models.collect() })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use serde_json::{Value, json};
    use shared::tile::{Kind, Manifest};

    use super::*;
    use crate::build::run_script;
    use crate::model::{Draft, Material, World};
    use crate::store::{PackWriter, Project, STATE, Snapshot};

    pub(crate) struct Folder(pub PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("gme-before-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(dir.join("level/art")).unwrap();
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    pub(crate) fn post(x: f64) -> Object {
        Object {
            id: 0,
            kind: Kind::Model,
            group: "posts".into(),
            name: "post 1".into(),
            pos: [x, 1.0, 0.0],
            rot: None,
            scale: None,
            shape: Some("art/post.dae".into()),
            nodes: vec![],
            extra: r#"{"collision":"none","key":"a-b"}"#.into(),
            tile: Some(Place::At(shared::grid::Tile::at([x, 1.0]))),
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        }
    }

    /// The model and the material of [`post`].
    pub(crate) fn models() -> Draft {
        let made = run_script("art/post.dae".into(), "mat('iron') box{at={0,0,0},size={1,1,3}}", &json!({}), glam::Vec3::ZERO, None, &|_| true);
        let iron = Material::parse("iron", &json!({"color_map": "art/iron.png", "roughness": 0.5})).unwrap();
        Draft { shapes: vec![("art/post.dae".into(), Some(made.unwrap()))], materials: vec![("iron".into(), Some(iron))], ..Default::default() }
    }

    fn renamed(new: &str, names: &[(&str, &str)]) -> Value {
        let new: BTreeMap<String, Value> = serde_json::from_str(new).unwrap();
        let old = new.into_iter().map(|(k, v)| (names.iter().find(|n| n.0 == k).unwrap().1.to_owned(), v));
        old.collect::<serde_json::Map<_, _>>().into()
    }

    /// With something that only the game used, as all of them had.
    fn old_fields(new: &str) -> Value {
        let mut old = renamed(new, &[("collision", "collisionType"), ("key", "persistentId")]);
        assert_eq!(old["collisionType"], "none");
        old["collisionType"] = "None".into();
        old["decalType"] = "None".into();
        old
    }

    fn old_material(new: &str) -> Value {
        let mut first = renamed(new, &[("color_map", "baseColorMap"), ("roughness", "roughnessFactor")]);
        first["baseColorMap"] = format!("/levels/groningen/{}", first["baseColorMap"].as_str().unwrap()).into();
        json!({"class": "Material", "name": "x", "version": 1.5, "Stages": [first, {}, {}, {}]})
    }

    fn old_group(new: &str) -> String {
        format!("main/MissionGroup/generated/{new}")
    }

    /// A tile as an editor of before would have stored it.
    pub(crate) fn old_list(new: &Manifest) -> Vec<u8> {
        let mut list = serde_json::to_value(new).unwrap();
        list["format"] = old::FORMAT.into();
        for o in list["objects"].as_array_mut().unwrap() {
            let o = o.as_object_mut().unwrap();
            assert_eq!(o.remove("kind"), Some("model".into()));
            o.insert("class".into(), old::MODEL.into());
            o["group"] = old_group(o["group"].as_str().unwrap()).into();
            o["fields"] = old_fields(&o["fields"].to_string());
        }
        for m in list["shapes"].as_object_mut().unwrap().values_mut() {
            m["collision_node"] = false.into();
            m["billboard"] = Value::Null;
        }
        for m in list["materials"].as_object_mut().unwrap().values_mut() {
            *m = old_material(&m.to_string());
        }
        zstd::encode_all(list.to_string().as_bytes(), 9).unwrap()
    }

    /// Makes a saved project one that an editor of before saved. With `tiles` the last one, else one that knew no tiles yet.
    pub(crate) fn go_back(dir: &Path, tiles: bool) {
        let bytes = lz4_flex::decompress_size_prepended(&fs::read(dir.join("state.bin")).unwrap()).unwrap();
        let (state, rest): (State, _) = postcard::take_from_bytes(bytes.strip_prefix(STATE).unwrap()).unwrap();
        let (mut files, rest): (FileRecords, _) = postcard::take_from_bytes(rest).unwrap();
        let (touched, _): (BTreeSet<Place>, _) = postcard::take_from_bytes(rest).unwrap();
        for f in &mut files.contents {
            if let Some(old) = old_parking(&f.bytes().unwrap()) {
                *f = Arc::new(MapFile::new(&old));
            }
        }
        for name in files.changes.iter_mut().flat_map(|c| &mut c.1).map(|f| &mut f.0).filter(|n| &***n == "parking.json") {
            *name = "city.sites.json".into();
        }
        let old = match tiles {
            true => {
                let mut old = postcard::to_stdvec(&old_state(state, |t| t)).unwrap();
                old.extend(postcard::to_stdvec(&files).unwrap());
                old.extend(postcard::to_stdvec(&touched).unwrap());
                old
            }
            false => postcard::to_stdvec(&old_state(state, |_| ())).unwrap(),
        };
        fs::write(dir.join("state.bin"), lz4_flex::compress_prepend_size(&old)).unwrap();
        let mut settings: Value = serde_json::from_slice(&fs::read(dir.join("project.json")).unwrap()).unwrap();
        settings["format"] = if tiles { LAST } else { BEFORE_TILES }.into();
        settings["level"] = "groningen".into();
        fs::write(dir.join("project.json"), settings.to_string()).unwrap();
        if let Ok(new) = fs::read(dir.join("level/parking.json")) {
            fs::write(dir.join("level/city.sites.json"), old_parking(&new).unwrap()).unwrap();
            fs::remove_file(dir.join("level/parking.json")).unwrap();
        }
    }

    fn old_state<T>(new: State, tile: impl Fn(Option<Place>) -> T + Copy) -> OldState<T> {
        let object = move |o: &Object| {
            Arc::new(OldObject {
                id: o.id,
                class: old::class_of(o.kind).into(),
                group: old_group(&o.group).into(),
                name: o.name.clone(),
                pos: o.pos,
                rot: o.rot,
                scale: o.scale,
                shape: o.shape.clone(),
                nodes: o.nodes.clone(),
                extra: old_fields(&o.extra).to_string(),
                tile: tile(o.tile),
                rev: o.rev,
                by: o.by.clone(),
                why: o.why.clone(),
                at: o.at,
            })
        };
        let material = |m: String| old_material(&m).to_string();
        let shape = |s: ShapeRecord| OldShape {
            name: s.name,
            parts: s.parts,
            min: s.min,
            max: s.max,
            collision_node: false,
            billboard: None,
            script: s.script,
            hash: s.hash,
            at: s.at,
        };
        let change = |c: ChangeRecord| ChangeRecord {
            rev: c.rev,
            at: c.at,
            by: c.by,
            why: c.why,
            objects: c.objects.into_iter().map(|(id, b, a)| (id, b.map(|o| object(&o)), a.map(|o| object(&o)))).collect(),
            shapes: c.shapes,
            materials: c.materials.into_iter().map(|(k, b, a)| (k, b.map(material), a.map(material))).collect(),
        };
        State {
            pack: new.pack,
            pack_len: new.pack_len,
            rev: new.rev,
            next_id: new.next_id,
            objects: new.objects.iter().map(|o| object(o)).collect(),
            shapes: new.shapes.into_iter().map(shape).collect(),
            placed: new.placed,
            materials: new.materials.into_iter().map(|(k, m)| (k, material(m))).collect(),
            history: new.history.into_iter().map(change).collect(),
        }
    }

    /// None when it is another file.
    fn old_parking(new: &[u8]) -> Option<Vec<u8>> {
        let new: Value = serde_json::from_slice(new).unwrap();
        let spots = new.as_array()?.iter().map(|p| json!({"name": p["name"], "pos": p["pos"], "rot": [0, 0, 0, 1], "scl": p["size"]}));
        Some(json!({"parkingSpots": spots.collect::<Vec<_>>(), "zones": []}).to_string().into_bytes())
    }

    fn parking(x: f64) -> Draft {
        let list = json!([{"name": "p", "pos": [x, 0.0, 0.0], "size": [2.6, 5.0, 3.0], "yaw": 0.0}]);
        Draft { files: vec![("parking.json".into(), Some(MapFile::new(list.to_string().as_bytes())))], ..Default::default() }
    }

    fn all_of(w: &World) -> Vec<String> {
        let objects = w.objects.values().map(|o| format!("{o:?}"));
        let materials = w.materials.values().map(|m| format!("{} {}", m.name, m.json));
        let shapes = w.shapes.values().map(|s| format!("{} {}", s.name, s.hash));
        let files = w.files.iter().map(|(k, f)| format!("{k} {:?}", serde_json::from_slice::<Value>(&f.bytes().unwrap()).unwrap()));
        objects.chain(materials).chain(shapes).chain(files).chain([format!("{} {:?}", w.rev, w.touched)]).collect()
    }

    fn saved(dir: &Path) -> World {
        let mut w = World::default();
        w.commit("a", "models", models());
        let id = w.new_id();
        w.commit("a", "a post", Draft { objects: vec![(id, Some(post(1.0)))], ..Default::default() });
        w.commit("a", "", parking(1.0));
        w.commit("a", "a place moved", parking(2.0));
        w.commit("a", "it moved", Draft { objects: vec![(id, Some(post(2.0)))], ..Default::default() });
        w.touched = [Place::Base].into();
        let mut project = Project::create(dir, "Try", PackWriter::create(dir).unwrap(), &World::default()).unwrap();
        project.save(Snapshot::of(&w)).unwrap();
        w
    }

    #[test]
    fn a_project_of_before_opens_with_its_history_and_unpublished_work() {
        let f = Folder::new("project");
        let new = saved(&f.0);
        go_back(&f.0, true);
        assert!(!String::from_utf8_lossy(&fs::read(f.0.join("level/city.sites.json")).unwrap()).contains("yaw"));

        let (mut project, mut w) = Project::open(&f.0).unwrap();
        let left = project.before.take().unwrap();
        assert!(left.unknown.is_empty() && !left.meaningless.is_empty(), "{left:?}");
        assert_eq!(all_of(&w), all_of(&new));
        project.before = Some(left);
        project.save(Snapshot::of(&w)).unwrap();
        assert!(f.0.join("level/parking.json").is_file() && !f.0.join("level/city.sites.json").exists());

        // Both from the old file, and after it was saved in the new format.
        for again in [false, true] {
            if again {
                w = Project::open(&f.0).unwrap().1;
            }
            let last = w.rev;
            w.undo(last, "a").unwrap();
            assert_eq!(w.objects.values().next().unwrap().pos[0], 1.0);
            w.undo(last - 1, "a").unwrap();
            let places: Value = serde_json::from_slice(&w.files["parking.json"].bytes().unwrap()).unwrap();
            assert_eq!(places[0]["pos"][0].as_f64(), Some(1.0));
        }
        let (project, w) = Project::open(&f.0).unwrap();
        assert!(project.before.is_none());
        assert_eq!(all_of(&w), all_of(&new));
    }

    #[test]
    fn a_project_from_before_there_were_tiles_opens() {
        let f = Folder::new("tiles");
        let new = saved(&f.0);
        go_back(&f.0, false);
        let (_, w) = Project::open(&f.0).unwrap();
        assert_eq!((w.objects.len(), w.shapes.len(), w.materials.len()), (new.objects.len(), 1, 1));
        let o = w.objects.values().next().unwrap();
        assert_eq!((o.kind, &*o.group, o.tile), (Kind::Model, "posts", None));
        assert!(w.history.is_empty());
    }

    #[test]
    fn the_project_as_it_was_is_kept_and_can_be_put_back() {
        let f = Folder::new("kept");
        let new = saved(&f.0);
        go_back(&f.0, true);
        fs::create_dir_all(f.0.join("tiles")).unwrap();
        fs::write(f.0.join("tiles.json"), "what is claimed").unwrap();
        fs::write(f.0.join("tiles/1-2.zst"), "a tile").unwrap();
        let was = fs::read(f.0.join("state.bin")).unwrap();

        let (mut project, mut w) = Project::open(&f.0).unwrap();
        let kept = f.0.join(project.kept_as());
        project.keep_before().unwrap();
        fs::write(f.0.join("tiles.json"), "of the new version").unwrap();
        project.save(Snapshot::of(&w)).unwrap();
        // Work of afterwards goes in the same files of models, and not in those that were kept.
        for i in 0..3 {
            let mut more = models();
            more.shapes.iter_mut().for_each(|(name, _)| *name = format!("art/more_{i}.dae").into());
            w.commit("a", "more models", more);
            project.save(Snapshot::of(&w)).unwrap();
        }
        assert_eq!(fs::read_to_string(kept.join("tiles.json")).unwrap(), "what is claimed");
        assert_eq!(fs::read(kept.join("state.bin")).unwrap(), was);
        let folders = fs::read_dir(&f.0).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("before-"));
        assert_eq!(folders.count(), 1, "later saves keep nothing more");

        crate::store::copy_tree(&kept, &f.0).unwrap();
        fs::remove_file(f.0.join("level/parking.json")).unwrap();
        assert_eq!(all_of(&Project::open(&f.0).unwrap().1), all_of(&new));
        assert_eq!(fs::read_to_string(f.0.join("tiles/1-2.zst")).unwrap(), "a tile");
    }

    #[test]
    fn what_nobody_knows_is_named_and_the_old_file_kept() {
        let f = Folder::new("unknown");
        saved(&f.0);
        go_back(&f.0, true);
        fs::write(f.0.join("level/city.sites.json"), r#"{"parkingSpots": [], "zones": [{"name": "yard"}]}"#).unwrap();
        let was = fs::read(f.0.join("state.bin")).unwrap();
        let (mut project, w) = Project::open(&f.0).unwrap();
        assert!(project.before.as_ref().unwrap().unknown.contains_key("zones in city.sites.json"));
        let name = project.kept_as();
        project.save(Snapshot::of(&w)).unwrap();
        let kept = f.0.join(name);
        assert_eq!(fs::read(kept.join("state.bin")).unwrap(), was);
        assert!(fs::read_to_string(kept.join("level/city.sites.json")).unwrap().contains("yard"));
    }
}
