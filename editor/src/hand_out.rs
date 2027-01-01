//! For a map in which one model in `base` is the ground of many tiles: one from before they had their own, or one that `store` just divided,
//! which leaves what is wider than 3 km in `base`. This gives each tile its part. What stayed in `base`, because somebody had the tile claimed,
//! they can take out themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use shared::api::{Blob, Code, MOST_CLAIMS, NewVersion, Publish, TileState};
use shared::grid::{Place, Tile};
use shared::tile::Manifest;

use crate::claims::{Lock, SERVER};
use crate::divide::{Buildings, cut_model};
use crate::ground;
use crate::model::{Kind, Object, Shape, World};
use crate::remote::{Refused, Server};
use crate::tile::{self, Blobs, Loading};

const NOTE: &str = "The ground of this tile, which was in base";

#[derive(Debug, Default)]
pub struct HandedOut {
    pub tiles: Vec<Place>,
    /// Somebody has these claimed, or they have a plan that this program does not know. Their ground is still in `base`, for the next time.
    pub left: Vec<Place>,
}

type Pieces = Vec<(Object, Arc<Shape>)>;

/// The models of `base`, cut on the borders.
fn cut(base: &Manifest, dir: &Path, blobs: &Blobs) -> Result<BTreeMap<Tile, Pieces>> {
    let mut w = World::default();
    let (draft, _) = Loading::new(vec![base.clone()], dir, blobs)?.draft(&w)?;
    w.commit(SERVER, "", draft);
    let mut all: BTreeMap<Tile, Pieces> = BTreeMap::new();
    for o in w.objects.values() {
        let Some(s) = w.shape_of(o) else { continue };
        for (piece, shape) in cut_model(o, s, &Buildings::default()) {
            let Some(Place::At(tile)) = piece.tile else { continue };
            all.entry(tile).or_default().push((piece, shape.map_or_else(|| s.clone(), Arc::new)));
        }
    }
    Ok(all)
}

/// Whether a tile got them already.
fn has(m: &Manifest, pieces: &Pieces) -> bool {
    pieces.iter().all(|(_, s)| m.shapes.contains_key(&s.name))
}

struct Work<'a> {
    server: &'a Server,
    blobs: &'a Blobs,
}

impl Work<'_> {
    fn states(&self) -> Result<BTreeMap<Place, TileState>> {
        Ok(self.server.tiles()?.tiles.into_iter().map(|t| (t.id, t)).collect())
    }

    fn manifest(&self, t: &TileState) -> Result<Manifest> {
        let list = t.manifest.clone().with_context(|| format!("{} has no version", t.id))?;
        self.server.fetch(std::slice::from_ref(&list), self.blobs, &|_, _| ())?;
        tile::read(self.blobs, &list.sha256, t.id)
    }

    /// Gives those that could be claimed.
    fn claim(&self, places: &[Place]) -> Result<Vec<Place>> {
        let mut got = vec![];
        for p in places {
            match self.server.claim(&[*p], Some(NOTE)) {
                Ok(_) => got.push(*p),
                Err(e) if e.downcast_ref::<Refused>().is_some_and(|r| r.0.code == Code::Taken) => {}
                Err(e) => {
                    self.server.release(&got).ok();
                    return Err(e);
                }
            }
        }
        Ok(got)
    }

    /// Makes these the next versions, all or none.
    fn send(&self, new: &[(&TileState, Manifest)], keep: bool) -> Result<()> {
        let (mut files, mut tiles) = (BTreeMap::new(), vec![]);
        for (before, m) in new {
            if let Some(format) = tile::unknown_plan(&m.plans) {
                bail!("tile {} {}", m.tile, Lock::Plan(format.into()));
            }
            let list = tile::store_list(m, self.blobs)?;
            // As the others will read it.
            tile::read(self.blobs, &list.sha256, before.id)?;
            let own = m.blobs();
            tiles.push(NewVersion {
                tile: before.id,
                base: before.version,
                manifest: list.sha256.clone(),
                blobs: own.iter().map(|b| b.sha256.clone()).collect(),
            });
            files.extend(own.into_iter().chain([list]).map(|b| (b.sha256.clone(), b)));
        }
        if tiles.is_empty() {
            return Ok(());
        }
        // What is not here is there already.
        let files: Vec<Blob> = files.into_values().filter(|b| self.blobs.has(b)).collect();
        self.server.send(&files, self.blobs, &|_, _| ())?;
        self.server.publish(&Publish { tiles, note: NOTE.into(), keep })?;
        Ok(())
    }

    /// Publishes what `change` makes of the current version of tiles that were claimed for this. The claims end, also when it fails.
    fn publish(&self, places: &[Place], mut change: impl FnMut(&TileState, &mut Manifest) -> Result<()>) -> Result<()> {
        let mut work = || -> Result<()> {
            let now = self.states()?;
            let mut new = vec![];
            for p in places {
                let before = now.get(p).with_context(|| format!("{p} is gone"))?;
                let mut m = self.manifest(before)?;
                change(before, &mut m)?;
                if before.manifest.as_ref() != Some(&tile::store_list(&m, self.blobs)?) {
                    new.push((before, m));
                }
            }
            self.send(&new, false)
        };
        let done = work();
        let released = self.server.release(places);
        done.and(released.map(|_| ()))
    }
}

/// Gives every tile that was made its part of the models in `base`, in a new version of that tile, and takes it out of `base`. What lay in
/// tiles that nobody made is automatic from then on. Tiles that somebody has claimed are left out: after a new version their work could not
/// be published any more. This can be done again for those, and also after it was broken off.
pub fn hand_out(server: &Server, blobs: &Blobs, dir: &Path, say: &dyn Fn(String)) -> Result<HandedOut> {
    let work = Work { server, blobs };
    let me = server.me_to_write()?.name;
    let seen = work.states()?;
    let base = seen.get(&Place::Base).context("the map has no base yet")?;
    if seen.values().any(|t| t.unconverted) {
        bail!("the server is still converting tiles; do this again when that is done");
    }
    if let Some(c) = &base.claim {
        bail!("base is claimed by {}", c.by);
    }
    let from = work.manifest(base)?;
    let packs: Vec<Blob> = from.packs.iter().map(|(s, p)| Blob { sha256: s.clone(), size: p.size }).collect();
    server.fetch(&packs, blobs, &|_, _| ())?;
    let pieces = cut(&from, dir, blobs)?;
    let Some((one, shape)) = pieces.values().flatten().next() else {
        say("There is no ground in base any more".into());
        return Ok(HandedOut::default());
    };
    let (group, material) = (one.group.clone(), shape.materials().first().copied().context("ground without a material")?.to_owned());

    let (mut last, mut wanting) = (0, vec![]);
    for t in seen.values().filter(|t| t.version > 0) {
        let m = work.manifest(t)?;
        last = m.objects.iter().map(|o| o.id).fold(last, u64::max);
        let own = t.id.tile().and_then(|tile| pieces.get(&tile));
        if t.claim.is_none() && tile::unknown_plan(&m.plans).is_none() && own.is_some_and(|own| !has(&m, own)) {
            wanting.push(t.id);
        }
    }
    let mine = seen.values().filter(|t| t.claim.as_ref().is_some_and(|c| c.by == me)).count();
    let at_once = MOST_CLAIMS.saturating_sub(mine);
    if at_once == 0 {
        bail!("{me} has {MOST_CLAIMS} tiles claimed, which leaves no room for these; let one go first");
    }
    let mut done = HandedOut::default();
    for part in wanting.chunks(at_once) {
        let got = work.claim(part)?;
        work.publish(&got, |t, m| {
            let own = t.id.tile().and_then(|tile| pieces.get(&tile)).context("nothing lies in this tile")?;
            let own = own.iter().map(|(o, s)| {
                last += 1;
                (Object { id: last, ..o.clone() }, s.clone())
            });
            tile::add(m, &own.collect::<Vec<_>>(), &from, blobs)
        })?;
        done.tiles.extend(got);
        say(format!("{} of {} tiles have their own ground", done.tiles.len(), wanting.len()));
    }

    // Last, so that there is no moment without ground.
    server.claim(&[Place::Base], Some(NOTE))?;
    work.publish(&[Place::Base], |t, m| {
        if t.version != base.version {
            bail!("base was changed meanwhile; do this again");
        }
        m.objects.retain(|o| o.shape.is_none());
        m.shapes.clear();
        m.packs.clear();
        let mut used: Vec<u64> = m.objects.iter().map(|o| o.id).collect();
        let mut stay = vec![];
        let now = work.states()?;
        for (tile, own) in &pieces {
            let Some(t) = now.get(&Place::At(*tile)).filter(|t| t.version > 0) else { continue };
            if has(&work.manifest(t)?, own) {
                continue;
            }
            done.left.push(t.id);
            for (o, s) in own {
                let id = if used.contains(&o.id) {
                    last += 1;
                    last
                } else {
                    o.id
                };
                used.push(id);
                stay.push((Object { id, ..o.clone() }, s.clone()));
            }
        }
        tile::add(m, &stay, &from, blobs)?;
        m.objects.sort_by_key(|o| o.id);
        let group = m.objects.iter_mut().find(|o| o.kind == Kind::Group && ground::below(&o.group, &o.name) == *group);
        // Named there, the material stays in base, also when no model uses it.
        let group = group.context("the group of the ground is not in base")?;
        group.fields.insert(ground::FIELD.into(), material.clone().into());
        Ok(())
    })?;
    Ok(done)
}

/// Moves the ground of a tile out of `base`, and gives the names of its models. The server refuses a `base` of which anything else changed.
fn move_ground(base: &mut Manifest, to: &mut Manifest) -> Result<Vec<Arc<str>>> {
    let own = |name: &Arc<str>| Tile::of_part(name).is_some_and(|t| Place::At(t) == to.tile);
    let names: Vec<Arc<str>> = base.shapes.keys().filter(|n| own(n)).cloned().collect();
    for name in &names {
        let model = base.shapes.remove(name).context("a model is gone")?;
        let (ground, rest) = std::mem::take(&mut base.objects).into_iter().partition(|o| o.shape.as_ref() == Some(name));
        base.objects = rest;
        // It has it already when `hand_out` was broken off.
        if !to.shapes.contains_key(name) {
            tile::add_materials(to, model.parts.iter().map(|p| &*p.material), base)?;
            to.packs.insert(model.blob.clone(), base.packs[&model.blob].clone());
            to.shapes.insert(name.clone(), model);
            to.objects.extend::<Vec<_>>(ground);
        }
    }
    let used: BTreeSet<_> = base.shapes.values().map(|m| &m.blob).collect();
    base.packs.retain(|sha, _| used.contains(sha));
    Ok(names)
}

/// Takes the ground of tiles that this person has claimed out of `base`, in one publication of both, so that there is no moment without ground
/// or with twice the same. Gives the models that this is about; with `dry_run` nothing changes.
pub fn take_ground(server: &Server, blobs: &Blobs, places: &BTreeSet<Place>, dry_run: bool) -> Result<BTreeMap<Place, Vec<Arc<str>>>> {
    const TRIES: usize = 5;
    let work = Work { server, blobs };
    let me = server.me_to_write()?.name;
    for tried in 1.. {
        let seen = work.states()?;
        let state = seen.get(&Place::Base).context("the map has no base yet")?;
        if let Some(c) = state.claim.as_ref().filter(|c| c.by != me) {
            bail!("base is claimed by {}; the ground can be taken out of it when that has ended", c.by);
        }
        let mut base = work.manifest(state)?;
        let (mut new, mut taken) = (vec![], BTreeMap::new());
        for p in places {
            let before = seen.get(p).filter(|t| t.version > 0).with_context(|| format!("{} has no version yet; publish it first", p.full()))?;
            let mut m = work.manifest(before)?;
            let names = move_ground(&mut base, &mut m)?;
            if !names.is_empty() {
                taken.insert(*p, names);
                new.push((before, m));
            }
        }
        if taken.is_empty() && base.shapes.keys().any(|name| Tile::of_part(name).is_none()) {
            bail!("the ground in base was not divided yet; an admin does that with the command `hand-out-ground`");
        }
        if dry_run || taken.is_empty() {
            return Ok(taken);
        }
        new.push((state, base));
        match work.send(&new, true) {
            // Somebody else took theirs meanwhile.
            Err(e) if tried < TRIES && e.downcast_ref::<Refused>().is_some_and(|r| r.0.code == Code::Outdated) => {}
            done => return done.map(|()| taken),
        }
    }
    unreachable!("the last try returns")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::build::Mesh;
    use crate::model::{Draft, Material, Vertex, pack_normal};
    use crate::tile::Pictures;
    use serde_json::json;

    const A: Tile = Tile { x: 16984, y: 10641 };
    const B: Tile = Tile { x: 16985, y: 10641 };

    /// Flat ground of 4 km, not around the middle of the map, as the real one was.
    fn plate(name: &str) -> Shape {
        let v = |x: f32, y: f32| Vertex { pos: [x * 2000.0 + 300.0, y * 2000.0, 1.0], normal: pack_normal(glam::Vec3::Z), uv: [x, y] };
        let c = [v(-1., -1.), v(1., -1.), v(1., 1.), v(-1., 1.)];
        let mut mesh = Mesh::default();
        mesh.triangles.insert((2, "grass".into()), vec![[c[0], c[1], c[2]], [c[0], c[2], c[3]]]);
        mesh.into_shape(name.into(), None)
    }

    fn placed(shape: &str, tile: Place) -> Draft {
        let o = Object {
            id: 0,
            kind: Kind::Model,
            group: "outer".into(),
            name: "".into(),
            pos: [0.0; 3],
            rot: None,
            scale: None,
            shape: Some(shape.into()),
            nodes: vec![],
            extra: "{}".into(),
            tile: Some(tile),
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        };
        let grass = Material::parse("grass", &json!({"color_map": "art/grass.dds"})).unwrap();
        Draft {
            objects: vec![(1, Some(o))],
            shapes: vec![(shape.into(), Some(plate(shape)))],
            materials: vec![("grass".into(), Some(grass))],
            ..Default::default()
        }
    }

    #[test]
    fn a_tile_gets_its_part_with_all_that_it_needs() {
        let dir = std::env::temp_dir().join(format!("gme-hand-out-{}", std::process::id()));
        fs::create_dir_all(dir.join("level/art")).unwrap();
        fs::write(dir.join("level/art/grass.dds"), "a picture").unwrap();
        let blobs = Blobs::at(dir.join("blobs"));
        let write = |place: Place, draft: Draft| {
            let mut w = World::default();
            w.commit(SERVER, "", draft);
            let pictures = Pictures::of(&dir.join("level"), dir.join("pictures.json")).unwrap();
            tile::write(&w, place, &pictures, &[], &blobs).unwrap()
        };
        let (_, base) = write(Place::Base, placed("ground.dae", Place::Base));
        let pieces = cut(&base, &dir, &blobs).unwrap();
        assert!(pieces.len() >= 25, "{}", pieces.len());
        let (_, mut m) = write(Place::At(A), Draft::default());
        assert!(!has(&m, &pieces[&A]));
        tile::add(&mut m, &pieces[&A], &base, &blobs).unwrap();
        let list = tile::store_list(&m, &blobs).unwrap();
        let m = tile::read(&blobs, &list.sha256, Place::At(A)).unwrap();
        assert!(has(&m, &pieces[&A]));
        assert_eq!((m.objects.len(), m.materials.len(), m.files.len(), m.packs.len()), (1, 1, 1, 1));
        // A piece that stayed behind is the same one the next time.
        let mut rest = base.clone();
        (rest.objects, rest.shapes, rest.packs) = Default::default();
        tile::add(&mut rest, &pieces[&A], &base, &blobs).unwrap();
        let again = cut(&rest, &dir, &blobs).unwrap();
        assert_eq!(again.keys().collect::<Vec<_>>(), [&A]);
        assert!(again[&A][0].1.same_content(&pieces[&A][0].1));

        // Who has the tile claimed takes it out, and what others need stays.
        tile::add(&mut rest, &pieces[&B], &base, &blobs).unwrap();
        let before = rest.clone();
        let (_, mut m) = write(Place::At(A), Draft::default());
        let names = move_ground(&mut rest, &mut m).unwrap();
        assert_eq!(names, [pieces[&A][0].1.name.clone()]);
        let list = tile::store_list(&m, &blobs).unwrap();
        let mut m = tile::read(&blobs, &list.sha256, Place::At(A)).unwrap();
        assert!(has(&m, &pieces[&A]));
        assert_eq!((m.objects.len(), m.materials.len(), m.files.len(), m.packs.len()), (1, 1, 1, 1));
        assert!(has(&rest, &pieces[&B]) && !has(&rest, &pieces[&A]));
        assert_eq!((rest.objects.len(), rest.packs.len()), (1, 1));
        assert_eq!((&rest.materials, &rest.files), (&before.materials, &before.files), "automatic ground needs these");
        assert!(move_ground(&mut rest, &mut m).unwrap().is_empty());
        // `hand_out` ended between the tile and `base`: not twice.
        let mut rest = before;
        assert_eq!(move_ground(&mut rest, &mut m).unwrap(), names);
        assert_eq!((m.objects.len(), rest.objects.len()), (1, 1));

        let name = format!("{}{A}.dae", shared::tile::AUTOMATIC);
        let (list, _) = write(Place::At(A), placed(&name, Place::At(A)));
        assert!(tile::read(&blobs, &list.sha256, Place::At(A)).is_err(), "automatic ground is in no tile");
        fs::remove_dir_all(dir).unwrap();
    }
}
