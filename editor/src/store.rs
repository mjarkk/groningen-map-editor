//! A project is a folder: `project.json` (settings), `state.bin` (objects, materials, history), `meshes-*.pack`
//! (geometry, laid out as the graphics card wants it, so opening is only a memory map) and `level/` (textures and
//! the like; the JSON files directly in it have a history, see `files`).

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use glam::Vec3;
use memmap2::Mmap;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use shared::grid::Place;
use shared::old::Left;
use shared::tile::Plans;

use crate::before;
use crate::files::{self, MapFile, MapFiles};
use crate::model::{
    Change, Draft, Geometry, Material, Object, PackPos, Part, Shape, UNDO_GB, Vertex, World, now,
};

const FORMAT: u32 = 3;
/// Start of `state.bin` when it is unpacked. That file is written before `project.json`: after a crash in between only this tells which
/// format it has.
pub(crate) const STATE: &[u8; 16] = b"groningen-map-3\n";
/// Geometry is spread over files of about this size, so that cleaning up writes only the mostly dead ones again.
const SEGMENT: u64 = 256 << 20;
/// A place in the geometry is one number: the file (segment) above this bit, the byte in it below. Segment 0 is the
/// only file of projects saved before segments, so these open as they are.
const SHIFT: u32 = 40;
const MAGIC: &[u8; 16] = b"agentic-pack-01\n";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub format: u32,
    pub name: String,
    /// Name of the map in the paths of its pictures, in formats of before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    pub autosave_minutes: u32,
    pub saved_at: u64,
    /// Gigabytes of old geometry kept for undo.
    #[serde(default = "undo_gb")]
    pub undo_gb: u32,
    /// The folder on another computer that backups of this project go to.
    #[serde(default)]
    pub external_backup: Option<String>,
    /// What others publish comes by itself, see `follow.rs`.
    #[serde(default = "yes")]
    pub new_versions: bool,
}

fn yes() -> bool {
    true
}

fn undo_gb() -> u32 {
    UNDO_GB
}

pub struct Project {
    pub dir: PathBuf,
    pub settings: Settings,
    pack: u64,
    pack_len: u64,
    pub saved_rev: u64,
    /// Smaller in tests.
    segment_size: u64,
    /// The files of `level/` that have a history, as this program last read or wrote them.
    on_disk: MapFiles,
    /// It was in a format of before when it was opened: what did not go along to this one. Until it is saved the folder is as it was.
    pub before: Option<Left>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ShapeRecord {
    pub name: Arc<str>,
    pub parts: Vec<Part>,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub script: Option<String>,
    pub hash: u64,
    pub at: PackPos,
}

type Pair<K, V> = (K, Option<V>, Option<V>);

#[derive(Serialize, Deserialize)]
pub(crate) struct ChangeRecord<O = Object> {
    pub rev: u64,
    pub at: u64,
    pub by: Arc<str>,
    pub why: Arc<str>,
    pub objects: Vec<Pair<u64, Arc<O>>>,
    /// Numbers of shape records.
    pub shapes: Vec<Pair<Arc<str>, u32>>,
    pub materials: Vec<Pair<Arc<str>, String>>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct State<O = Object, S = ShapeRecord> {
    pub pack: u64,
    pub pack_len: u64,
    pub rev: u64,
    pub next_id: u64,
    pub objects: Vec<Arc<O>>,
    /// The first `placed` are the shapes of the world, the rest only live in the history.
    pub shapes: Vec<S>,
    pub placed: u32,
    pub materials: Vec<(Arc<str>, String)>,
    pub history: Vec<ChangeRecord<O>>,
}

type FileEdits = Vec<Pair<Arc<str>, u32>>;

/// The files in the history.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct FileRecords {
    pub contents: Vec<Arc<MapFile>>,
    /// Change number, and what it did, as numbers of `contents`.
    pub changes: Vec<(u64, FileEdits)>,
}

impl FileRecords {
    fn of(history: &[Arc<Change>]) -> Self {
        let mut contents: Vec<Arc<MapFile>> = vec![];
        let mut number: HashMap<*const MapFile, u32> = HashMap::new();
        let mut no = |f: &Option<Arc<MapFile>>| {
            f.as_ref().map(|f| {
                *number.entry(Arc::as_ptr(f)).or_insert_with(|| {
                    contents.push(f.clone());
                    contents.len() as u32 - 1
                })
            })
        };
        let changes = history.iter().filter(|c| !c.files.is_empty()).map(|c| {
            let files = c.files.iter().map(|(k, b, a)| (k.clone(), no(b), no(a)));
            (c.rev, files.collect())
        });
        let changes = changes.collect();
        Self { contents, changes }
    }
}

pub struct PackWriter {
    file: BufWriter<File>,
    pub id: u64,
    segment: u64,
    /// Bytes in the segment that is being written.
    len: u64,
    /// A segment that would grow past this is followed by a new one.
    cap: u64,
    path: PathBuf,
}

fn pack_path(dir: &Path, id: u64, segment: u64) -> PathBuf {
    match segment {
        0 => dir.join(format!("meshes-{id:x}.pack")),
        n => dir.join(format!("meshes-{id:x}-{n}.pack")),
    }
}

/// (segment, byte in it)
fn split(place: u64) -> (u64, u64) {
    (place >> SHIFT, place & ((1 << SHIFT) - 1))
}

/// The segment and the end of a shape in it.
fn extent(at: PackPos) -> (u64, u64) {
    let (segment, start) = split(at.indices.0);
    (segment, start + at.indices.1 as u64 * 4)
}

/// Maps the segment of a shape, once for all shapes in it.
fn mapped(
    maps: &mut HashMap<u64, Arc<Mmap>>,
    dir: &Path,
    id: u64,
    at: PackPos,
) -> Result<Geometry> {
    let (segment, end) = extent(at);
    let map = match maps.entry(segment) {
        Entry::Occupied(e) => e.get().clone(),
        Entry::Vacant(e) => {
            let file = File::open(pack_path(dir, id, segment))?;
            // Sound as long as nobody cuts the file below what a save has written: saves only append, and
            // cleaning up writes other files.
            e.insert(Arc::new(unsafe { Mmap::map(&file)? })).clone()
        }
    };
    if (map.len() as u64) < end {
        bail!("the geometry files of this project are incomplete");
    }
    Ok(Geometry::Mapped {
        map,
        vertices: (split(at.vertices.0).1, at.vertices.1),
        indices: (split(at.indices.0).1, at.indices.1),
    })
}

impl PackWriter {
    pub fn create(dir: &Path) -> Result<Self> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_micros() as u64;
        Self::create_at(pack_path(dir, id, 0), id, SEGMENT)
    }

    fn create_at(path: PathBuf, id: u64, cap: u64) -> Result<Self> {
        let mut file = BufWriter::with_capacity(1 << 20, File::create_new(&path)?);
        file.write_all(MAGIC)?;
        Ok(Self {
            file,
            id,
            segment: 0,
            len: MAGIC.len() as u64,
            cap,
            path,
        })
    }

    fn append(dir: &Path, id: u64, end: u64, cap: u64) -> Result<Self> {
        let (segment, len) = split(end);
        let path = pack_path(dir, id, segment);
        // Windows shortens no file that was opened to append.
        let mut file = OpenOptions::new().write(true).open(&path)?;
        // Longer than the last saved state says: the rest is from a save that never finished.
        let clean = file.metadata()?.len() == len || file.set_len(len).is_ok();
        file.seek(SeekFrom::End(0))?;
        let mut pack = Self {
            file: BufWriter::with_capacity(1 << 20, file),
            id,
            segment,
            len,
            cap,
            path,
        };
        if !clean {
            // Windows does not do that either while the file is mapped. The rest does no harm: nothing names it.
            pack.next_segment()?;
        }
        Ok(pack)
    }

    fn next_segment(&mut self) -> Result<()> {
        self.sync()?;
        self.segment += 1;
        let name = pack_path(Path::new(""), self.id, self.segment);
        self.path.set_file_name(name);
        // A save that never finished may have left a file of this number.
        self.file = BufWriter::with_capacity(1 << 20, File::create(&self.path)?);
        self.file.write_all(MAGIC)?;
        self.len = MAGIC.len() as u64;
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        self.file.flush()?;
        self.file.get_ref().sync_data()?;
        Ok(())
    }

    pub fn add(&mut self, shape: &Shape) -> Result<()> {
        let (v, i) = (shape.vertices(), shape.indices());
        let size = (size_of_val(v) + size_of_val(i)) as u64;
        if self.len > MAGIC.len() as u64 && self.len.saturating_add(size) > self.cap {
            self.next_segment()?;
        }
        let start = (self.segment << SHIFT) | self.len;
        let at = PackPos {
            vertices: (start, v.len() as u32),
            indices: (start + size_of_val(v) as u64, i.len() as u32),
        };
        self.file.write_all(bytemuck::cast_slice(v))?;
        self.file.write_all(bytemuck::cast_slice(i))?;
        self.len += size;
        // Mapped slices are read as f32 and u64, which must be aligned.
        let pad = self.len.next_multiple_of(16) - self.len;
        self.file.write_all(&[0; 16][..pad as usize])?;
        self.len += pad;
        *shape.packed.lock() = Some((self.id, at));
        Ok(())
    }

    /// Gives the end of what is written, as a place.
    fn finish(mut self) -> Result<u64> {
        self.sync()?;
        Ok((self.segment << SHIFT) | self.len)
    }
}

/// Geometry on disk that belongs to no save yet. The file has no name any more once it is written, so nothing stays
/// behind, also after a crash; the next save copies what is still used into the pack of the project.
pub struct Scratch {
    pack: PackWriter,
    path: PathBuf,
    shapes: Vec<(Shape, PackPos)>,
}

impl Scratch {
    pub fn create(dir: &Path) -> Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        // What a crash left, or Windows did not delete while it was mapped. Only one of these is written at a time.
        let old = fs::read_dir(dir)?.flatten().filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("scratch-") && name.ends_with(".tmp")
        });
        old.for_each(|e| drop(fs::remove_file(e.path())));
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("scratch-{}-{number}.tmp", std::process::id()));
        Ok(Self {
            // One file without end: it is mapped as a whole.
            pack: PackWriter::create_at(path.clone(), 0, u64::MAX)?,
            path,
            shapes: vec![],
        })
    }

    pub fn add(&mut self, shape: Shape) -> Result<()> {
        self.pack.add(&shape)?;
        let at = shape.packed.lock().take().context("just packed")?.1;
        let empty = Geometry::Owned {
            vertices: vec![],
            indices: vec![],
        };
        self.shapes.push((shape.moved(empty), at));
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<Shape>> {
        self.pack.file.flush()?;
        // Sound: the file is ours alone, and nothing writes to it any more. When this is dropped it has no name either.
        let map = Arc::new(unsafe { Mmap::map(&File::open(&self.path)?)? });
        let there = std::mem::take(&mut self.shapes).into_iter().map(|(s, at)| {
            s.moved(Geometry::Mapped {
                map: map.clone(),
                vertices: at.vertices,
                indices: at.indices,
            })
        });
        Ok(there.collect())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_file(&self.path).ok();
    }
}

fn size_in_pack(s: &Shape) -> u64 {
    (size_of_val(s.vertices()) + size_of_val(s.indices())) as u64
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_data()?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// What a save needs; taken under the world's lock, written without it.
pub struct Snapshot {
    objects: Vec<Arc<Object>>,
    shapes: Vec<Arc<Shape>>,
    materials: Vec<Arc<Material>>,
    history: Vec<Arc<Change>>,
    files: MapFiles,
    rev: u64,
    next_id: u64,
    touched: BTreeSet<Place>,
    plans: BTreeMap<Place, Plans>,
}

impl Snapshot {
    pub fn of(w: &World) -> Self {
        Self {
            objects: w.objects.values().cloned().collect(),
            shapes: w.shapes.values().cloned().collect(),
            materials: w.materials.values().cloned().collect(),
            history: w.history.clone(),
            files: w.files.clone(),
            rev: w.rev,
            next_id: w.next_id,
            touched: w.touched.clone(),
            plans: w.plans.clone(),
        }
    }
}

impl Project {
    pub fn is_project(dir: &Path) -> bool {
        dir.join("project.json").is_file()
    }

    pub fn create(
        dir: &Path,
        name: &str,
        pack: PackWriter,
        world: &World,
    ) -> Result<Self> {
        let settings = Settings {
            format: FORMAT,
            name: name.to_owned(),
            level: None,
            autosave_minutes: 5,
            saved_at: now(),
            undo_gb: UNDO_GB,
            external_backup: None,
            new_versions: true,
        };
        let (id, len) = (pack.id, pack.finish()?);
        let mut project = Self {
            dir: dir.to_owned(),
            settings,
            pack: id,
            pack_len: len,
            saved_rev: 0,
            segment_size: SEGMENT,
            // Writes those of the world, and leaves what is in the folder already: that is read when it opens.
            on_disk: MapFiles::new(),
            before: None,
        };
        project.save(Snapshot::of(world))?;
        Ok(project)
    }

    pub fn settings_at(dir: &Path) -> Result<Settings> {
        let text = fs::read_to_string(dir.join("project.json"))
            .with_context(|| format!("{} is not a project folder", dir.display()))?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn open(dir: &Path) -> Result<(Self, World)> {
        let settings = Self::settings_at(dir)?;
        if ![before::BEFORE_TILES, before::LAST, FORMAT].contains(&settings.format) {
            bail!(
                "this project has format {}, this program reads {FORMAT}",
                settings.format
            );
        }
        let bytes = lz4_flex::decompress_size_prepended(&fs::read(dir.join("state.bin"))?)?;
        let on_disk = files::read(&dir.join("level"))?;
        let mut plans = BTreeMap::new();
        let mut world_files = on_disk.clone();
        let (mut state, files, touched, left) = match bytes.strip_prefix(STATE) {
            Some(bytes) => {
                let (state, rest) = postcard::take_from_bytes(bytes)?;
                let (files, rest) = postcard::take_from_bytes(rest)?;
                let (touched, rest) = postcard::take_from_bytes(rest)?;
                plans = serde_json::from_slice(rest)?;
                (state, files, touched, None)
            }
            None => {
                let level = settings.level.as_deref().unwrap_or(shared::old::LEVEL);
                let mut old = before::read(&bytes, settings.format, level)?;
                world_files = before::files(&on_disk, level, &mut old.left)?;
                (old.state, old.files, old.touched, Some(old.left))
            }
        };
        drop(bytes);
        let mut file_changes = HashMap::new();
        for (rev, list) in &files.changes {
            let content = |i: &Option<u32>| i.and_then(|i| files.contents.get(i as usize).cloned());
            let list = list.iter().map(|(k, b, a)| (k.clone(), content(b), content(a)));
            file_changes.insert(*rev, list.collect::<Vec<_>>());
        }
        let (segment, len) = split(state.pack_len);
        if fs::metadata(pack_path(dir, state.pack, segment))?.len() < len {
            bail!("the geometry files of this project are incomplete");
        }
        let mut maps = HashMap::new();

        let mut names: HashSet<Arc<str>> = HashSet::new();
        let mut intern = |s: &mut Arc<str>| match names.get(s) {
            Some(known) => *s = known.clone(),
            None => {
                names.insert(s.clone());
            }
        };
        for o in &mut state.objects {
            let o = Arc::make_mut(o);
            for s in [&mut o.group, &mut o.by, &mut o.why] {
                intern(s);
            }
            o.shape.as_mut().map(&mut intern);
        }
        let shapes: Vec<Arc<Shape>> = state
            .shapes
            .into_iter()
            .map(|r| {
                Ok(Arc::new(Shape {
                    name: r.name,
                    parts: r.parts,
                    min: Vec3::from(r.min),
                    max: Vec3::from(r.max),
                    script: r.script,
                    hash: r.hash,
                    geometry: mapped(&mut maps, dir, state.pack, r.at)?,
                    packed: Mutex::new(Some((state.pack, r.at))),
                    lookup: Default::default(),
                }))
            })
            .collect::<Result<_>>()?;
        let material = |name: &str, json: &str| -> Result<Arc<Material>> {
            Ok(Arc::new(Material::parse(
                name,
                &serde_json::from_str(json)?,
            )?))
        };
        let mut world = World {
            rev: state.rev,
            next_id: state.next_id,
            touched,
            plans,
            files: world_files,
            shapes: shapes[..state.placed as usize]
                .iter()
                .map(|s| (s.name.clone(), s.clone()))
                .collect(),
            ..Default::default()
        };
        world.objects = state.objects.into_iter().map(|o| (o.id, o)).collect();
        for (name, json) in &state.materials {
            world.materials.insert(name.clone(), material(name, json)?);
        }
        for c in state.history {
            let shape = |i: Option<u32>| i.and_then(|i| shapes.get(i as usize).cloned());
            let of_json =
                |name: &str, json: Option<String>| json.map(|j| material(name, &j)).transpose();
            world.history.push(Arc::new(Change {
                rev: c.rev,
                at: c.at,
                by: c.by,
                why: c.why,
                objects: c.objects,
                shapes: c
                    .shapes
                    .into_iter()
                    .map(|(k, b, a)| (k, shape(b), shape(a)))
                    .collect(),
                materials: c
                    .materials
                    .into_iter()
                    .map(|(k, b, a)| Ok((k.clone(), of_json(&k, b)?, of_json(&k, a)?)))
                    .collect::<Result<_>>()?,
                files: file_changes.remove(&c.rev).unwrap_or_default(),
            }));
        }
        world.undo_bytes = Some(u64::from(settings.undo_gb) << 30);
        world.trim_history();
        let project = Self {
            dir: dir.to_owned(),
            settings,
            pack: state.pack,
            pack_len: state.pack_len,
            saved_rev: state.rev,
            segment_size: SEGMENT,
            on_disk,
            before: left,
        };
        Ok((project, world))
    }

    /// Takes over files that another program wrote in `level/`, as a change of their own. Gives the names of those that have unsaved
    /// changes here too: these stay, and what the other program wrote is kept beside `level/`.
    pub fn look_outside(&mut self, world: &RwLock<World>) -> Result<Vec<String>> {
        let there = files::read(&self.dir.join("level"))?;
        if there == self.on_disk {
            return Ok(vec![]);
        }
        let (mut draft, mut both) = (Draft::default(), vec![]);
        let mut world = world.write();
        let names: BTreeSet<&Arc<str>> = there.keys().chain(self.on_disk.keys()).collect();
        for name in names {
            let (new, old, ours) = (
                there.get(name),
                self.on_disk.get(name),
                world.files.get(name),
            );
            if new == old || new == ours {
                continue;
            }
            if ours == old {
                draft.files.push((name.clone(), new.map(|f| (**f).clone())));
                continue;
            }
            if let Some(f) = new {
                let aside = self.dir.join(format!("outside-{}-{name}", now()));
                write_atomic(&aside, &f.bytes()?)?;
            }
            both.push(name.to_string());
        }
        if !draft.files.is_empty() {
            world.commit(
                "outside",
                "written in the project folder by another program",
                draft,
            );
        }
        drop(world);
        self.on_disk = there;
        Ok(both)
    }

    fn write_files(&mut self, files: &MapFiles) -> Result<()> {
        let level = self.dir.join("level");
        for (name, f) in files {
            if self.on_disk.get(name) != Some(f) {
                write_atomic(&level.join(&**name), &f.bytes()?)?;
                self.on_disk.insert(name.clone(), f.clone());
            }
        }
        let gone: Vec<Arc<str>> = self.on_disk.keys().cloned().collect();
        for name in gone.into_iter().filter(|n| !files.contains_key(n)) {
            match fs::remove_file(level.join(&*name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => self.on_disk.remove(&name),
            };
        }
        Ok(())
    }

    /// Gives the shapes that were only in memory, each with its version in the pack: for World::read_from_pack.
    pub fn save(&mut self, snap: Snapshot) -> Result<Vec<(Arc<Shape>, Shape)>> {
        let mut shapes = snap.shapes;
        let placed = shapes.len() as u32;
        let mut number: HashMap<*const Shape, u32> = shapes
            .iter()
            .enumerate()
            .map(|(i, s)| (Arc::as_ptr(s), i as u32))
            .collect();
        for (_, b, a) in snap.history.iter().flat_map(|c| &c.shapes) {
            for s in [b, a].into_iter().flatten() {
                number.entry(Arc::as_ptr(s)).or_insert_with(|| {
                    shapes.push(s.clone());
                    shapes.len() as u32 - 1
                });
            }
        }

        let (active, active_len) = split(self.pack_len);
        let sizes: HashMap<u64, u64> = (0..=active)
            .filter_map(|n| {
                let file = fs::metadata(pack_path(&self.dir, self.pack, n)).ok()?;
                Some((n, if n == active { active_len } else { file.len() }))
            })
            .collect();
        // The segment of a shape that is already in the files, and will stay readable.
        let segment_of = |s: &Shape| {
            let (id, at) = (*s.packed.lock())?;
            let (n, end) = extent(at);
            // A place past the end is from a save that failed.
            (id == self.pack && sizes.get(&n).is_some_and(|&size| end <= size)).then_some(n)
        };
        let mut live: HashMap<u64, u64> = HashMap::new();
        for s in &shapes {
            if let Some(n) = segment_of(s) {
                *live.entry(n).or_default() += size_in_pack(s);
            }
        }
        // Mostly dead and not being written any more: what is still used moves to the end.
        let worn: HashSet<u64> = sizes
            .iter()
            .filter(|&(&n, &size)| {
                (n < active || active_len >= self.segment_size)
                    && live.get(&n).is_some_and(|&used| used * 2 < size)
            })
            .map(|(&n, _)| n)
            .collect();
        // Written now; in memory these are read from the files afterwards.
        let mut fresh: HashSet<*const Shape> = HashSet::new();
        let mut pack = PackWriter::append(&self.dir, self.pack, self.pack_len, self.segment_size)?;
        for s in &shapes {
            let there = segment_of(s).is_some_and(|n| !worn.contains(&n));
            if !there {
                pack.add(s)?;
            }
            if !there || matches!(s.geometry, Geometry::Owned { .. }) {
                fresh.insert(Arc::as_ptr(s));
            }
        }
        let (id, last) = (pack.id, pack.segment);
        let len = pack.finish()?;
        let used: HashSet<u64> = shapes
            .iter()
            .map(|s| extent(s.packed.lock().expect("just packed").1).0)
            .collect();

        let records = shapes.iter().map(|s| ShapeRecord {
            name: s.name.clone(),
            parts: s.parts.clone(),
            min: s.min.into(),
            max: s.max.into(),
            script: s.script.clone(),
            hash: s.hash,
            at: s.packed.lock().expect("just packed").1,
        });
        let shape_no = |s: &Option<Arc<Shape>>| s.as_ref().map(|s| number[&Arc::as_ptr(s)]);
        let json = |m: &Option<Arc<Material>>| m.as_ref().map(|m| m.json.clone());
        let state = State {
            pack: id,
            pack_len: len,
            rev: snap.rev,
            next_id: snap.next_id,
            objects: snap.objects,
            shapes: records.collect(),
            placed,
            materials: snap
                .materials
                .iter()
                .map(|m| (m.name.as_str().into(), m.json.clone()))
                .collect(),
            history: snap
                .history
                .iter()
                .map(|c| ChangeRecord {
                    rev: c.rev,
                    at: c.at,
                    by: c.by.clone(),
                    why: c.why.clone(),
                    objects: c.objects.clone(),
                    shapes: c
                        .shapes
                        .iter()
                        .map(|(k, b, a)| (k.clone(), shape_no(b), shape_no(a)))
                        .collect(),
                    materials: c
                        .materials
                        .iter()
                        .map(|(k, b, a)| (k.clone(), json(b), json(a)))
                        .collect(),
                })
                .collect(),
        };
        let mut bytes = STATE.to_vec();
        bytes.extend(postcard::to_stdvec(&state)?);
        bytes.extend(postcard::to_stdvec(&FileRecords::of(&snap.history))?);
        bytes.extend(postcard::to_stdvec(&snap.touched)?);
        // Leaves out what is not there, which only JSON can read back.
        serde_json::to_writer(&mut bytes, &snap.plans)?;
        // The length in front of the packed bytes is 32 bits; more would leave a project that no longer opens.
        if u32::try_from(bytes.len()).is_err() {
            bail!("the project has grown past 4 GB and was not saved");
        }
        let bytes = lz4_flex::compress_prepend_size(&bytes);
        self.keep_before()?;
        self.write_files(&snap.files)?;
        write_atomic(&self.dir.join("state.bin"), &bytes)?;
        self.settings.format = FORMAT;
        self.settings.level = None;
        self.before = None;
        self.settings.saved_at = now();
        self.write_settings()?;
        (self.pack_len, self.saved_rev) = (len, snap.rev);
        // Only now that no saved state names them. Shapes still in memory keep their mapping.
        for n in (0..last).filter(|n| !used.contains(n)) {
            fs::remove_file(pack_path(&self.dir, id, n)).ok();
        }
        shapes.retain(|s| fresh.contains(&Arc::as_ptr(s)));
        if shapes.is_empty() {
            return Ok(vec![]);
        }
        let mut maps = HashMap::new();
        let there = shapes.into_iter().map(|s| {
            let at = s.packed.lock().expect("just packed").1;
            let new = s.moved(mapped(&mut maps, &self.dir, id, at)?);
            Ok((s, new))
        });
        there.collect()
    }

    /// A project in a format of before is copied to a folder in it before anything is written, for an editor of before cannot open it afterwards.
    /// Put over the project, that folder brings back all work as it was. It has no pictures: those are never changed or removed.
    pub fn keep_before(&self) -> Result<()> {
        if self.before.is_none() {
            return Ok(());
        }
        let to = self.dir.join(self.kept_as());
        if to.exists() {
            return Ok(());
        }
        // It has its name only once it is complete.
        let half = to.with_extension("tmp");
        fs::remove_dir_all(&half).or_else(|e| if half.exists() { Err(e) } else { Ok(()) })?;
        fs::create_dir_all(half.join("level"))?;
        let files = |from: &Path, to: &Path| -> Result<()> {
            for e in fs::read_dir(from)? {
                let e = e?;
                let name = e.file_name();
                let name = name.to_string_lossy();
                let other = name.starts_with('.') || name.starts_with("meshes-") || name.ends_with(".tmp");
                if e.file_type()?.is_file() && !other {
                    fs::copy(e.path(), to.join(&*name))?;
                }
            }
            Ok(())
        };
        files(&self.dir, &half)?;
        files(&self.dir.join("level"), &half.join("level"))?;
        let tiles = self.dir.join("tiles");
        if tiles.is_dir() {
            copy_tree(&tiles, &half.join("tiles"))?;
        }
        let last = split(self.pack_len).0;
        for n in 0..=last {
            let (from, to) = (pack_path(&self.dir, self.pack, n), pack_path(&half, self.pack, n));
            // Only the last one is still written to. The others are gigabytes, so they are the same file under a second name where that can be.
            if from.is_file() && (n == last || fs::hard_link(&from, &to).is_err()) {
                fs::copy(&from, &to)?;
            }
        }
        Ok(fs::rename(half, to)?)
    }

    /// The folder of [`Project::keep_before`]. One for each time it was saved: who goes back to an editor of before and works on gets another.
    pub fn kept_as(&self) -> String {
        format!("before-{}", self.settings.saved_at)
    }

    pub fn write_settings(&self) -> Result<()> {
        Self::write_settings_at(&self.dir, &self.settings)
    }

    pub fn write_settings_at(dir: &Path, settings: &Settings) -> Result<()> {
        write_atomic(
            &dir.join("project.json"),
            &serde_json::to_vec_pretty(settings)?,
        )
    }

    /// Continues in a copy; the project it came from stays as it was last saved.
    pub fn save_as(&mut self, dir: &Path, snap: Snapshot) -> Result<Vec<(Arc<Shape>, Shape)>> {
        if dir.exists() && fs::read_dir(dir)?.next().is_some() {
            bail!("{} is not empty", dir.display());
        }
        fs::create_dir_all(dir)?;
        for n in 0..=split(self.pack_len).0 {
            let from = pack_path(&self.dir, self.pack, n);
            if from.is_file() {
                fs::copy(from, pack_path(dir, self.pack, n))?;
            }
        }
        copy_tree(&self.dir.join("level"), &dir.join("level"))?;
        let mut copy = Self {
            dir: dir.to_owned(),
            settings: Settings {
                // A copy does not upload by itself.
                external_backup: None,
                ..self.settings.clone()
            },
            on_disk: self.on_disk.clone(),
            before: None,
            ..*self
        };
        if let Some(name) = dir.file_name() {
            copy.settings.name = name.to_string_lossy().into_owned();
        }
        let saved = copy.save(snap)?;
        *self = copy;
        Ok(saved)
    }
}

/// On btrfs the copies share their blocks with the originals, so this takes hardly any time or space.
pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    use rayon::prelude::*;
    fs::create_dir_all(to)?;
    let entries = fs::read_dir(from)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.par_iter().try_for_each(|e| {
        let to = to.join(e.file_name());
        match e.file_type()?.is_dir() {
            true => copy_tree(&e.path(), &to),
            false => fs::copy(e.path(), to).map(|_| ()).map_err(Into::into),
        }
    })
}

/// Keeps a second copy of the program away from a project.
pub fn hold(dir: &Path) -> Result<File> {
    let file = File::create(dir.join(".lock"))?;
    if file.try_lock().is_err() {
        bail!("this project is open in another copy of this program");
    }
    Ok(file)
}

const _: () = assert!(size_of::<Vertex>() == 24);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Draft;

    fn shape(name: &str, x: f32) -> Shape {
        let vertices = vec![
            Vertex {
                pos: [x, 0., 0.],
                ..Default::default()
            };
            3
        ];
        let part = Part {
            node: "a_a2".into(),
            detail: 2,
            material: "m".into(),
            first_vertex: 0,
            vertex_count: 3,
            first_index: 0,
            index_count: 3,
        };
        Shape::new(
            name.into(),
            vec![part],
            vertices,
            vec![0, 1, 2],
            None,
        )
    }

    #[test]
    fn a_map_of_before_the_setting_gets_new_versions() {
        let read = |more: &str| {
            let old = format!(r#"{{"format": 1, "name": "a", "level": "l", "autosave_minutes": 5, "saved_at": 0{more}}}"#);
            serde_json::from_str::<Settings>(&old).unwrap().new_versions
        };
        assert!(read(""));
        assert!(!read(r#", "new_versions": false"#));
    }

    #[test]
    fn geometry_is_split_into_segments_and_mostly_dead_ones_are_cleaned_up() {
        let dir = std::env::temp_dir().join(format!("agentic-segments-{}", std::process::id()));
        fs::create_dir_all(dir.join("level")).unwrap();
        let mut w = World::default();
        let mut p = Project::create(&dir, "a", PackWriter::create(&dir).unwrap(), &w).unwrap();
        // Room for three shapes of these.
        p.segment_size = 300;
        let put = |w: &mut World, name: &str, x: f32| {
            let d = Draft {
                shapes: vec![(name.into(), Some(shape(name, x)))],
                ..Default::default()
            };
            w.commit("me", "try", d);
        };
        let files = |p: &Project| {
            let there = (0..=split(p.pack_len).0).filter(|&n| pack_path(&dir, p.pack, n).is_file());
            there.collect::<Vec<_>>()
        };
        let save = |p: &mut Project, w: &mut World| {
            // Without history nothing keeps the old versions.
            w.history.clear();
            let saved = p.save(Snapshot::of(w)).unwrap();
            w.read_from_pack(&saved);
        };
        // One save each: a save writes new shapes in no fixed order.
        for (i, name) in ["a", "b", "c", "d", "e", "f", "g"].into_iter().enumerate() {
            put(&mut w, name, i as f32);
            save(&mut p, &mut w);
        }
        assert_eq!(files(&p), [0, 1, 2]);
        let written = |n| {
            fs::metadata(pack_path(&dir, p.pack, n))
                .unwrap()
                .modified()
                .unwrap()
        };
        let untouched = written(1);

        put(&mut w, "a", 10.);
        save(&mut p, &mut w);
        assert_eq!(files(&p), [0, 1, 2], "a third dead is kept");
        put(&mut w, "b", 11.);
        save(&mut p, &mut w);
        assert_eq!(files(&p), [1, 2, 3], "c moved on and its segment is gone");
        let same = fs::metadata(pack_path(&dir, p.pack, 1))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(untouched, same, "a segment that stays is not written");

        let (_, again) = Project::open(&dir).unwrap();
        for (name, x) in [("a", 10.), ("b", 11.), ("c", 2.), ("d", 3.), ("g", 6.)] {
            assert_eq!(again.shapes[name].vertices()[0].pos[0], x, "{name}");
            assert_eq!(w.shapes[name].vertices()[0].pos[0], x, "{name}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_worn_single_file_of_before_segments_is_moved_into_segments() {
        let dir = std::env::temp_dir().join(format!("agentic-single-{}", std::process::id()));
        fs::create_dir_all(dir.join("level")).unwrap();
        let mut w = World::default();
        let mut p = Project::create(&dir, "a", PackWriter::create(&dir).unwrap(), &w).unwrap();
        let mut put = |p: &mut Project, x: f32| {
            let d = Draft {
                shapes: ["a", "b"]
                    .map(|n| (n.into(), Some(shape(n, x))))
                    .into_iter()
                    .collect(),
                ..Default::default()
            };
            w.commit("me", "try", d);
            w.history.clear();
            let saved = p.save(Snapshot::of(&w)).unwrap();
            w.read_from_pack(&saved);
        };
        for x in [1., 2., 3.] {
            put(&mut p, x);
        }
        assert_eq!(split(p.pack_len).0, 0, "all in one file, as before");
        p.segment_size = 300;
        put(&mut p, 4.);
        assert!(!pack_path(&dir, p.pack, 0).exists());
        let (_, again) = Project::open(&dir).unwrap();
        assert_eq!(again.shapes["a"].vertices()[0].pos[0], 4.);
        assert_eq!(again.shapes["b"].vertices()[0].pos[0], 4.);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_open_and_save_as_keep_shapes_history_and_undo() {
        let root = std::env::temp_dir().join(format!("agentic-store-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        fs::create_dir_all(a.join("level")).unwrap();
        let mut w = World::default();
        let mut p = Project::create(&a, "a", PackWriter::create(&a).unwrap(), &w).unwrap();
        for x in [1.0, 2.0] {
            let d = Draft {
                shapes: vec![("s".into(), Some(shape("s", x)))],
                ..Default::default()
            };
            w.commit("me", "try", d);
            let tree = w.shapes["s"].lookup.get(&w.shapes["s"]);
            let saved = p.save(Snapshot::of(&w)).unwrap();
            assert_eq!(saved.len(), 1);
            w.read_from_pack(&saved);
            assert_eq!(w.shapes["s"].vertices()[0].pos[0], x);
            let same = w.shapes["s"].lookup.get(&w.shapes["s"]);
            assert!(
                Arc::ptr_eq(&tree, &same),
                "moving the points keeps the lookup"
            );
        }
        let of_history = || {
            w.history
                .iter()
                .flat_map(|c| &c.shapes)
                .flat_map(|(_, b, a)| b.iter().chain(a))
        };
        assert_eq!(of_history().count(), 3);
        assert!(of_history().all(|s| matches!(s.geometry, Geometry::Mapped { .. })));
        let first = w.history[0].shapes[0].2.as_ref().unwrap();
        assert!(Arc::ptr_eq(
            first,
            w.history[1].shapes[0].1.as_ref().unwrap()
        ));
        assert_eq!(first.vertices()[0].pos[0], 1.0);
        assert!(p.save(Snapshot::of(&w)).unwrap().is_empty());
        w.commit(
            "me",
            "third",
            Draft {
                shapes: vec![("s".into(), Some(shape("s", 3.0)))],
                ..Default::default()
            },
        );
        p.save_as(&b, Snapshot::of(&w)).unwrap();

        let (_, old) = Project::open(&a).unwrap();
        assert_eq!(old.shapes["s"].vertices()[0].pos[0], 2.0);
        let (_, mut new) = Project::open(&b).unwrap();
        assert_eq!(new.shapes["s"].vertices()[0].pos[0], 3.0);
        let last = new.rev;
        new.undo(last, "me").unwrap();
        assert_eq!(new.shapes["s"].vertices()[0].pos[0], 2.0);
        fs::remove_dir_all(root).unwrap();
    }
}
