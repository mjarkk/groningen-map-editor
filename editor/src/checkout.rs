//! The working copy: a project of which every part is a tile of the server. This knows which version of each tile is here, which are claimed,
//! and what has to go over the network for the rest.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use shared::api::{Blob, MOST_CLAIMS, NewVersion, PROTOCOL, Publish, Sha, TileState, Tiles, Version};
use shared::grid::Place;
use shared::tile::{Manifest, Plans};

use crate::before;
use crate::claims::{Lock, SERVER};
use crate::ground;
use crate::hand_out;
use crate::model::{World, now};
use crate::online::names;
use crate::remote::{Access, Server};
use crate::tile::{self, Blobs, Known, Loading, Pictures};

const LIST: &str = "tiles.json";
const KNOWN: &str = "tiles";
const STORED: &str = "pictures.json";

/// A tile of which a version is here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub version: u32,
    pub manifest: Option<Sha>,
    /// Until when it is claimed by this person, as far as known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct List {
    me: String,
    tiles: BTreeMap<Place, Held>,
    /// The version of the server that said this; none in lists of before.
    #[serde(default)]
    protocol: u32,
}

pub struct Checkout {
    dir: PathBuf,
    blobs: Blobs,
    pub(crate) server: Arc<Server>,
    list: List,
    /// What the server said last.
    pub seen: Option<Tiles>,
}

/// What the work needs of the open project.
pub struct Hands<'a> {
    pub world: &'a RwLock<World>,
    pub save: &'a (dyn Fn() -> Result<()> + Sync),
    pub say: &'a (dyn Fn(String) + Sync),
    pub downloads: &'a (dyn Fn(Download) + Sync),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub tiles: Vec<Place>,
    pub stage: Stage,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    /// Finding out which files are needed.
    Asking,
    /// In bytes, of what was not here yet at `since`.
    Getting { done: u64, all: u64, since: Instant },
    Adding,
}

impl Hands<'_> {
    fn megabytes(&self, what: &'static str) -> impl Fn(u64, u64) + Sync + '_ {
        move |done, all| {
            (self.say)(format!(
                "{what}: {} of {} MB",
                done >> 20,
                all.div_ceil(1 << 20)
            ))
        }
    }
}

/// Versions of tiles of which every file is on this computer.
pub struct Arrived {
    /// With the content of each; those without content are left out.
    tiles: Vec<(TileState, Manifest)>,
}

impl Arrived {
    /// Gets what is not here yet. This needs nothing of the map, so that everybody can go on meanwhile.
    pub fn get(server: &Server, blobs: &Blobs, mut states: Vec<TileState>, tell: &(dyn Fn(Download) + Sync)) -> Result<Self> {
        states.retain(|t| t.manifest.is_some());
        if states.is_empty() {
            return Ok(Self { tiles: vec![] });
        }
        let names: Vec<Place> = states.iter().map(|t| t.id).collect();
        let tell = |stage| tell(Download { tiles: names.clone(), stage });
        tell(Stage::Asking);
        let lists: Vec<Blob> = states.iter().filter_map(|t| t.manifest.clone()).collect();
        server.fetch(&lists, blobs, &|_, _| ())?;
        let read = |t: TileState| {
            let list = t.manifest.clone()?;
            Some(tile::read(blobs, &list.sha256, t.id).map(|m| (t, m)))
        };
        let tiles = states.into_iter().filter_map(read).collect::<Result<Vec<_>>>()?;
        let mut files: Vec<Blob> = tiles.iter().flat_map(|(_, m)| m.blobs()).collect();
        files.sort_unstable_by(|a, b| a.sha256.cmp(&b.sha256));
        files.dedup();
        let since = Instant::now();
        server.fetch(&files, blobs, &|done, all| tell(Stage::Getting { done, all, since }))?;
        Ok(Self { tiles })
    }

    pub fn retain(&mut self, wanted: impl Fn(&TileState) -> bool) {
        self.tiles.retain(|(t, _)| wanted(t));
    }

    pub fn states(&self) -> impl Iterator<Item = &TileState> {
        self.tiles.iter().map(|(t, _)| t)
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// With their new version.
    pub done: Vec<(Place, u32)>,
    pub unchanged: Vec<Place>,
}

pub fn is_one(dir: &Path) -> bool {
    dir.join(LIST).is_file()
}

/// Makes the project in `dir` a working copy in which there is nothing yet.
pub fn begin(dir: &Path, me: &str) -> Result<()> {
    let list = List {
        me: me.to_owned(),
        ..Default::default()
    };
    Ok(fs::write(
        dir.join(LIST),
        serde_json::to_vec_pretty(&list)?,
    )?)
}

/// Whether `version` came from `before` by conversions alone; there is one for every format that came in between.
fn is_conversion_of(all: &[Version], mut version: u32, before: u32) -> bool {
    while version > before {
        match all.iter().find(|v| v.version == version).and_then(|v| v.converted_from) {
            Some(from) if from < version => version = from,
            _ => return false,
        }
    }
    version == before
}

impl Checkout {
    pub fn open(dir: &Path, blobs: Blobs, access: Access) -> Result<Self> {
        let mut list: List = serde_json::from_slice(&fs::read(dir.join(LIST))?).context(LIST)?;
        if list.protocol < PROTOCOL {
            // Those tiles may not be converted yet. They open again when the server was asked.
            list.tiles.values_mut().for_each(|h| h.until = None);
        }
        Ok(Self {
            dir: dir.to_owned(),
            blobs,
            server: Arc::new(Server::new(access)),
            list,
            seen: None,
        })
    }

    pub fn me(&self) -> &str {
        &self.list.me
    }

    pub fn held(&self) -> &BTreeMap<Place, Held> {
        &self.list.tiles
    }

    /// Where may be worked, by what was known last. This is what counts until the server is asked, also without a network.
    pub fn claimed(&self) -> BTreeSet<Place> {
        let mine = self
            .list
            .tiles
            .iter()
            .filter(|(_, h)| h.until.is_some_and(|t| t > now()));
        mine.map(|(p, _)| *p).collect()
    }

    fn write(&self) -> Result<()> {
        let temp = self.dir.join("tiles.tmp");
        fs::write(&temp, serde_json::to_vec_pretty(&self.list)?)?;
        Ok(fs::rename(temp, self.dir.join(LIST))?)
    }

    fn known_file(&self, place: Place) -> PathBuf {
        self.dir.join(KNOWN).join(format!("{place}.zst"))
    }

    fn known(&self, place: Place) -> Option<Known> {
        let bytes = zstd::decode_all(fs::File::open(self.known_file(place)).ok()?).ok()?;
        serde_json::from_slice(&bytes).or_else(|_| before::known(&bytes)).ok()
    }

    fn keep_known(&self, place: Place, known: &Known) -> Result<()> {
        fs::create_dir_all(self.dir.join(KNOWN))?;
        let bytes = zstd::encode_all(&serde_json::to_vec(known)?[..], 1)?;
        Ok(fs::write(self.known_file(place), bytes)?)
    }

    fn state_of(&self, place: Place) -> Option<&TileState> {
        self.seen.as_ref()?.tiles.iter().find(|t| t.id == place)
    }

    /// What the server said last of these.
    pub fn states(&self, places: &BTreeSet<Place>) -> Vec<TileState> {
        places.iter().filter_map(|p| self.state_of(*p).cloned()).collect()
    }

    /// Asks the server how things are.
    pub fn look(&mut self, world: &RwLock<World>) -> Result<()> {
        let me = self.server.me()?;
        let (me, protocol) = (me.name, me.protocol);
        if me != self.list.me && !world.read().touched.is_empty() {
            bail!("there is work of {} in this map that was not published; sign in as {0} first", self.list.me);
        }
        (self.list.me, self.list.protocol) = (me, protocol);
        let seen = self.server.tiles()?;
        let touched = world.read().touched.clone();
        for t in &seen.tiles {
            let Some(from) = t.converted_from else { continue };
            let Some(h) = self.list.tiles.get_mut(&t.id).filter(|h| h.version > 0 && h.version < t.version) else { continue };
            // Every step back is a request, so only for tiles that somebody works on; the others are fetched again.
            let worked_on = touched.contains(&t.id) || t.claim.as_ref().is_some_and(|c| c.by == self.list.me);
            // The same content in the current format, which is what is here too. So work on it goes on.
            if from == h.version || worked_on && is_conversion_of(&self.server.versions(t.id)?.versions, t.version, h.version) {
                (h.version, h.manifest) = (t.version, t.manifest.as_ref().map(|m| m.sha256.clone()));
            }
        }
        self.seen = Some(seen);
        self.settle(world)
    }

    fn locks(&self, plans: &BTreeMap<Place, Plans>) -> BTreeMap<Place, Lock> {
        let of = |t: &TileState| {
            if self.list.protocol < PROTOCOL {
                return Some(Lock::OldServer);
            }
            if t.unconverted {
                return Some(Lock::Unconverted(t.problem.clone()));
            }
            tile::unknown_plan(plans.get(&t.id)?).map(|f| Lock::Plan(f.into()))
        };
        let seen = self.seen.iter().flat_map(|s| &s.tiles);
        seen.filter_map(|t| Some((t.id, of(t)?))).collect()
    }

    fn not_locked(&self, places: &BTreeSet<Place>, world: &RwLock<World>) -> Result<()> {
        if self.list.protocol < PROTOCOL {
            // Also a tile that has nothing yet, which the server does not name.
            let place = places.first().map_or_else(String::new, |p| p.full());
            bail!("tile {place} {}", Lock::OldServer);
        }
        let world = world.read();
        match places.iter().find_map(|p| Some((p, world.locks.get(p)?))) {
            Some((place, lock)) => bail!("tile {} {lock}", place.full()),
            None => Ok(()),
        }
    }

    /// The claims now end at `until`, by the clock of this computer; None when that is not known. Closes tiles whose claim ran out.
    pub fn last_until(&mut self, until: Option<u64>, world: &RwLock<World>) -> Result<()> {
        /// Need not be on disk to the second.
        const LATER: u64 = 300;
        let mut moved = false;
        if let Some(until) = until {
            for end in self.list.tiles.values_mut().filter_map(|h| h.until.as_mut()) {
                moved |= until.abs_diff(*end) > LATER;
                *end = until;
            }
        }
        let open = Some(self.claimed());
        // Only when it differs: this holds up everybody who looks.
        if world.read().open != open {
            world.write().open = open;
            self.lay_ground(world);
            moved = true;
        }
        if moved { self.write() } else { Ok(()) }
    }

    /// Opens the tiles that are claimed and here in the current version, and closes all others.
    fn settle(&mut self, world: &RwLock<World>) -> Result<()> {
        let locks = self.locks(&world.read().plans);
        let seen = self.seen.as_ref().context("the server was not asked")?;
        // Clocks differ, so the time that is left counts.
        let skew = |until: u64| now() + until.saturating_sub(seen.now);
        let mut mine = BTreeMap::new();
        for t in &seen.tiles {
            let claim = t.claim.as_ref().filter(|c| c.by == self.list.me);
            let here = self.list.tiles.get(&t.id).map_or(0, |h| h.version) == t.version;
            if let Some(c) = claim.filter(|_| here && !locks.contains_key(&t.id)) {
                mine.insert(t.id, skew(c.until));
            }
        }
        for (p, h) in &mut self.list.tiles {
            h.until = mine.get(p).copied();
        }
        for (p, until) in mine {
            self.list.tiles.entry(p).or_default().until = Some(until);
        }
        {
            let mut world = world.write();
            (world.open, world.locks) = (Some(self.claimed()), locks);
        }
        self.lay_ground(world);
        self.write()
    }

    /// Brings the automatic ground up to date with which tiles there are, and which are open.
    fn lay_ground(&self, world: &RwLock<World>) {
        // Without the server it stays as it was.
        let Some(seen) = &self.seen else { return };
        let made = seen.tiles.iter().filter(|t| t.version > 0).filter_map(|t| t.id.tile()).collect();
        let here = self.list.tiles.iter().filter(|(_, h)| h.version > 0).map(|(p, _)| *p).collect();
        ground::lay(world, &made, &here);
    }

    /// Those that have a newer version on the server than here.
    pub fn outdated(&self, places: &BTreeSet<Place>) -> BTreeSet<Place> {
        let newer = |p: &&Place| {
            let there = self.state_of(**p).map_or(0, |t| t.version);
            self.list.tiles.get(*p).map_or(0, |h| h.version) != there
        };
        places.iter().filter(newer).copied().collect()
    }

    /// Refuses tiles that were changed here and then published by somebody else.
    fn not_overtaken(&self, places: &BTreeSet<Place>, world: &RwLock<World>) -> Result<()> {
        let outdated = self.outdated(places);
        let both: Vec<Place> = outdated.intersection(&world.read().touched).copied().collect();
        if both.is_empty() {
            return Ok(());
        }
        bail!(
            "tile {} was changed here, but somebody else published a new version since, so this work cannot be published any more. See with \
             `history` what it was, let it go with `release` and `discard`, and do it again on the new version",
            names(&both)
        )
    }

    /// Fetches the current version of these tiles and puts them in the map.
    pub fn fetch(&mut self, places: &BTreeSet<Place>, hands: &Hands) -> Result<Outcome> {
        let wanted = self.outdated(places);
        self.not_overtaken(&wanted, hands.world)?;
        self.load(&wanted, hands)?;
        let version = |p: &Place| (*p, self.list.tiles.get(p).map_or(0, |h| h.version));
        Ok(Outcome {
            done: wanted.iter().map(version).collect(),
            unchanged: places.difference(&wanted).copied().collect(),
        })
    }

    /// Puts all tiles in the map again, also those that are here in their current version, and gets files again that were damaged on this
    /// computer. Leaves alone what this person claimed or changed. Gives how many were done, and how many left alone.
    pub fn refresh(&mut self, hands: &Hands) -> Result<(usize, usize)> {
        self.look(hands.world)?;
        (hands.say)("Checking the files of the tiles".into());
        self.blobs.drop_damaged()?;
        let touched = hands.world.read().touched.clone();
        let mine = |t: &TileState| touched.contains(&t.id) || t.claim.as_ref().is_some_and(|c| c.by == self.list.me);
        let states: Vec<TileState> = self.seen.iter().flat_map(|s| s.tiles.clone()).collect();
        // The files of all: what this person works on needs them too when it is published.
        let mut arrived = Arrived::get(&self.server, &self.blobs, states, hands.downloads)?;
        let all = arrived.states().count();
        arrived.retain(|t| !mine(t));
        let again = arrived.states().count();
        self.put(arrived, hands)?;
        Ok((again, all - again))
    }

    fn load(&mut self, places: &BTreeSet<Place>, hands: &Hands) -> Result<()> {
        let states = self.states(places);
        let arrived = Arrived::get(&self.server, &self.blobs, states, hands.downloads)?;
        self.put(arrived, hands)
    }

    /// Puts what arrived in the map, in the place of what was there of these tiles.
    pub fn put(&mut self, arrived: Arrived, hands: &Hands) -> Result<()> {
        if arrived.tiles.is_empty() {
            return self.settle(hands.world);
        }
        let (states, parts): (Vec<TileState>, Vec<Manifest>) = arrived.tiles.into_iter().unzip();
        let tiles = states.iter().map(|t| t.id).collect();
        (hands.downloads)(Download { tiles, stage: Stage::Adding });
        let mut loading = Loading::new(parts, &self.dir, &self.blobs)?;
        loading.pictures(&self.dir.join("level"), &self.blobs)?;
        let mut tries = 0;
        let knowns = loop {
            // The long work on a copy, so that nobody waits for it; unless they keep changing things meanwhile.
            let frozen = hands.world.read().frozen();
            let before = loading.draft(&frozen)?;
            let mut world = hands.world.write();
            // Somebody may have worked on while the files came in.
            if let Some(t) = states.iter().find(|t| world.touched.contains(&t.id)) {
                bail!("tile {} was changed here meanwhile", t.id.full());
            }
            let same = world.rev == frozen.rev;
            if !same && tries < 3 {
                tries += 1;
                continue;
            }
            let (draft, knowns) = if same { before } else { loading.draft(&world)? };
            let last = draft.objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
            world.next_id = world.next_id.max(last);
            let names: Vec<String> = states
                .iter()
                .map(|t| format!("{} version {}", t.id, t.version))
                .collect();
            let why = match names.len() {
                1..=5 => names.join(", "),
                n => format!("{n} tiles"),
            };
            world.commit(SERVER, &why, draft);
            world.plans.retain(|p, _| !states.iter().any(|t| t.id == *p));
            world.plans.extend(loading.plans());
            break knowns;
        };
        // First the map and then the list: when this ends in between, the same tiles are fetched again and nothing changes.
        (hands.save)()?;
        for (place, known) in &knowns {
            self.keep_known(*place, known)?;
        }
        for t in states {
            let held = self.list.tiles.entry(t.id).or_default();
            (held.version, held.manifest) = (t.version, t.manifest.map(|m| m.sha256));
        }
        self.settle(hands.world)
    }

    /// Claims tiles, all or none, and fetches them together with those around, in which one can then look but not work.
    pub fn claim(
        &mut self,
        places: &BTreeSet<Place>,
        note: Option<&str>,
        hands: &Hands,
    ) -> Result<Outcome> {
        // Before others are kept out of a tile in which no work can be done here.
        self.look(hands.world)?;
        self.not_locked(places, hands.world)?;
        self.not_overtaken(places, hands.world)?;
        let had = self.claimed();
        let list: Vec<Place> = places.iter().copied().collect();
        self.server.claim(&list, note)?;
        self.look(hands.world)?;
        let around = places.iter().filter_map(|p| match p {
            Place::At(t) => Some(t.neighbours().map(Place::At)),
            Place::Base => None,
        });
        let around: BTreeSet<Place> = around.flatten().chain([Place::Base]).collect();
        let touched = hands.world.read().touched.clone();
        let around: BTreeSet<Place> = around.difference(&touched).copied().collect();
        // In one go: that is one download to follow.
        let mut done = self.fetch(&around.union(places).copied().collect(), hands)?;
        // What is in a tile is only known once it is here.
        if let Err(locked) = self.not_locked(places, hands.world) {
            self.server.release(&places.difference(&had).copied().collect::<Vec<_>>())?;
            self.look(hands.world)?;
            return Err(locked);
        }
        done.done.retain(|(p, _)| places.contains(p));
        done.unchanged.retain(|p| places.contains(p));
        Ok(done)
    }

    /// Stores these tiles as a new version. Without `keep` this ends the claim, also of those in which nothing changed.
    pub fn publish(
        &mut self,
        places: &BTreeSet<Place>,
        note: &str,
        keep: bool,
        hands: &Hands,
    ) -> Result<Outcome> {
        self.look(hands.world)?;
        self.not_locked(places, hands.world)?;
        self.not_closed(places)?;
        // Closed from here on, so that nothing changes that would not be in the new version.
        let (frozen, touched) = {
            let mut world = hands.world.write();
            if let Some(open) = &mut world.open {
                open.retain(|p| !places.contains(p));
            }
            (world.frozen(), world.touched.clone())
        };
        let done = self.send(&frozen, places, note, keep, hands);
        if done.is_ok() {
            hands.world.write().touched = touched.difference(places).copied().collect();
        }
        let done = match done {
            Ok(done) => done,
            Err(e) => {
                hands.world.write().open = Some(self.claimed());
                return Err(e);
            }
        };
        (hands.save)()?;
        self.look(hands.world)?;
        Ok(done)
    }

    fn not_closed(&self, places: &BTreeSet<Place>) -> Result<()> {
        let claimed = self.claimed();
        let others: Vec<String> = places.difference(&claimed).map(|p| p.full()).collect();
        if !others.is_empty() {
            bail!(
                "tile {} is not claimed by you, or is not here in the current version",
                others.join(", ")
            );
        }
        Ok(())
    }

    /// Takes the ground of these tiles out of `base`, see [`hand_out::take_ground`], and gets the new versions. The claims stay.
    pub fn take_ground(&mut self, places: &BTreeSet<Place>, dry_run: bool, hands: &Hands) -> Result<BTreeMap<Place, Vec<Arc<str>>>> {
        self.look(hands.world)?;
        let both: BTreeSet<Place> = places.iter().copied().chain([Place::Base]).collect();
        self.not_locked(&both, hands.world)?;
        self.not_closed(places)?;
        {
            let mut world = hands.world.write();
            let changed: Vec<Place> = world.touched.intersection(&both).copied().collect();
            if !changed.is_empty() {
                bail!("tile {} has changes that were not published. Publish them with `keep`, then take the ground", names(&changed));
            }
            // Closed until the new version is here: what changes meanwhile could not be published any more.
            if let Some(open) = world.open.as_mut().filter(|_| !dry_run) {
                open.retain(|p| !both.contains(p));
            }
        }
        let taken = hand_out::take_ground(&self.server, &self.blobs, places, dry_run);
        if dry_run {
            return taken;
        }
        // Also after an error: the answer may have been lost.
        let here = self.look(hands.world).and_then(|()| self.fetch(&both, hands));
        if here.is_err() {
            hands.world.write().open = Some(self.claimed());
        }
        let taken = taken?;
        here.map(|_| taken)
    }

    fn send(
        &mut self,
        world: &World,
        places: &BTreeSet<Place>,
        note: &str,
        keep: bool,
        hands: &Hands,
    ) -> Result<Outcome> {
        let pictures = Pictures::of(&self.dir.join("level"), self.dir.join(STORED))?;
        let (mut new, mut files, mut outcome) = (vec![], BTreeMap::new(), Outcome::default());
        let mut knowns: BTreeMap<Place, (Known, Sha)> = BTreeMap::new();
        for place in places {
            (hands.say)(format!("Packing tile {}", place.short()));
            let before = self.known(*place);
            let before: Vec<&Known> = before.iter().collect();
            let (list, manifest) = tile::write(world, *place, &pictures, &before, &self.blobs)?;
            let held = self.list.tiles.get(place).cloned().unwrap_or_default();
            if held.manifest.as_ref() == Some(&list.sha256) {
                outcome.unchanged.push(*place);
                continue;
            }
            // As the others will read it: what they would refuse stays here.
            tile::read(&self.blobs, &list.sha256, *place)?;
            let blobs = manifest.blobs();
            let prints: HashMap<Arc<str>, u64> = world
                .shapes
                .iter()
                .map(|(k, s)| (k.clone(), s.hash))
                .collect();
            knowns.insert(*place, (Known::of(&manifest, &prints), list.sha256.clone()));
            new.push(NewVersion {
                tile: *place,
                base: held.version,
                manifest: list.sha256.clone(),
                blobs: blobs.iter().map(|b| b.sha256.clone()).collect(),
            });
            files.extend(
                blobs
                    .into_iter()
                    .chain([list])
                    .map(|b| (b.sha256.clone(), b)),
            );
        }
        pictures.remember()?;
        if !new.is_empty() {
            // What was not changed since it was fetched is there already, and need not be here any more.
            let here: Vec<Blob> = files.into_values().filter(|b| self.blobs.has(b)).collect();
            self.server
                .send(&here, &self.blobs, &hands.megabytes("Sending"))?;
            // That may have taken longer than a claim lasts.
            let list: Vec<Place> = places.iter().copied().collect();
            self.server.claim(&list, None)?;
            let states = self.server.publish(&Publish {
                tiles: new,
                note: note.to_owned(),
                keep,
            })?;
            for t in states {
                let (known, manifest) = knowns
                    .remove(&t.id)
                    .context("the server published another tile")?;
                self.keep_known(t.id, &known)?;
                let until = self
                    .list
                    .tiles
                    .get(&t.id)
                    .and_then(|h| h.until)
                    .filter(|_| keep);
                self.list.tiles.insert(
                    t.id,
                    Held {
                        version: t.version,
                        manifest: Some(manifest),
                        until,
                    },
                );
                outcome.done.push((t.id, t.version));
            }
            self.write()?;
        }
        if !keep && !outcome.unchanged.is_empty() {
            self.server.release(&outcome.unchanged)?;
        }
        Ok(outcome)
    }

    /// Gives claims back. What was changed there goes back to the version of the server, and only with `discard`.
    pub fn release(
        &mut self,
        places: &BTreeSet<Place>,
        discard: bool,
        hands: &Hands,
    ) -> Result<()> {
        self.look(hands.world)?;
        let changed: BTreeSet<Place> = places
            .intersection(&hands.world.read().touched)
            .copied()
            .collect();
        if !changed.is_empty() && !discard {
            let changed: Vec<Place> = changed.into_iter().collect();
            bail!(
                "tile {} has changes that were not published. Publish them, or give `discard` to lose them",
                names(&changed)
            );
        }
        let is_mine = |p: &&Place| {
            let claim = self.state_of(**p).and_then(|t| t.claim.as_ref());
            claim.is_some_and(|c| c.by == self.list.me)
        };
        let mine: BTreeSet<Place> = places.iter().filter(is_mine).copied().collect();
        // Work whose claim ran out can be let go too, also when somebody else has the tile now.
        let others: Vec<Place> = places.iter().filter(|p| !mine.contains(p) && !changed.contains(p)).copied().collect();
        if !others.is_empty() {
            bail!("tile {} is not claimed by you", names(&others));
        }
        if !mine.is_empty() {
            self.server.release(&mine.into_iter().collect::<Vec<_>>())?;
            self.look(hands.world)?;
        }
        if changed.is_empty() {
            return Ok(());
        }
        hands.world.write().touched.retain(|p| !changed.contains(p));
        for p in &changed {
            // As if it was never here.
            self.list.tiles.remove(p);
        }
        let (there, empty): (BTreeSet<Place>, BTreeSet<Place>) = changed
            .iter()
            .partition(|p| self.state_of(**p).is_some_and(|t| t.manifest.is_some()));
        self.clear(&empty, hands);
        self.load(&there, hands)
    }

    /// Takes everything out of tiles that have no version yet.
    fn clear(&self, places: &BTreeSet<Place>, hands: &Hands) {
        if places.is_empty() {
            return;
        }
        let mut world = hands.world.write();
        let there = world
            .objects
            .values()
            .filter(|o| places.contains(&tile::place_of(o)));
        let gone = there.map(|o| (o.id, None)).collect();
        world.plans.retain(|p, _| !places.contains(p));
        world.commit(
            SERVER,
            "discarded",
            crate::model::Draft {
                objects: gone,
                ..Default::default()
            },
        );
    }
}

/// Sends a map that `tile::store` divided, as the first version of all its tiles or the next one of those that differ.
pub fn send_all(
    folder: &Path,
    access: Access,
    note: &str,
    say: &(dyn Fn(String) + Sync),
) -> Result<Vec<(Place, u32)>> {
    let blobs = Blobs::at(folder.join("blobs"));
    let tiles: BTreeMap<Place, Blob> = serde_json::from_slice(&fs::read(folder.join(LIST))?)?;
    let server = Server::new(access);
    let me = server.me_to_write()?;
    let there: BTreeMap<Place, TileState> = server
        .tiles()?
        .tiles
        .into_iter()
        .map(|t| (t.id, t))
        .collect();
    let differs =
        |(p, b): &(&Place, &Blob)| there.get(p).and_then(|t| t.manifest.as_ref()) != Some(*b);
    let new: Vec<(&Place, &Blob)> = tiles.iter().filter(differs).collect();
    say(format!(
        "{}: {} of {} tiles are new or differ",
        me.name,
        new.len(),
        tiles.len()
    ));
    let mut done = vec![];
    for part in new.chunks(MOST_CLAIMS) {
        let places: Vec<Place> = part.iter().map(|(p, _)| **p).collect();
        server.claim(&places, Some(note))?;
        let (mut files, mut versions) = (BTreeMap::new(), vec![]);
        for (place, list) in part {
            let own = tile::read(&blobs, &list.sha256, **place)?.blobs();
            versions.push(NewVersion {
                tile: **place,
                base: there.get(place).map_or(0, |t| t.version),
                manifest: list.sha256.clone(),
                blobs: own.iter().map(|b| b.sha256.clone()).collect(),
            });
            files.extend(
                own.into_iter()
                    .chain([(*list).clone()])
                    .map(|b| (b.sha256.clone(), b)),
            );
        }
        let files: Vec<Blob> = files.into_values().collect();
        server.send(&files, &blobs, &|sent, all| {
            say(format!(
                "{} of {} tiles; now {} of {} MB",
                done.len(),
                new.len(),
                sent >> 20,
                all.div_ceil(1 << 20)
            ))
        })?;
        // Sending may have taken longer than a claim lasts.
        server.claim(&places, Some(note))?;
        let states = server.publish(&Publish {
            tiles: versions,
            note: note.to_owned(),
            keep: false,
        })?;
        done.extend(states.iter().map(|t| (t.id, t.version)));
    }
    Ok(done)
}

/// With a real server, on this computer.
#[cfg(all(test, unix))]
mod tests {
    use server::app::{self, App};
    use server::config::Config;
    use server::storage::Storage;
    use shared::tile::Plan;

    use super::*;
    use crate::before::tests::{Folder, go_back, models, old_list, post};
    use crate::model::{Draft, Object};
    use crate::store::{PackWriter, Project, Snapshot};

    const A: &str = "16984-10641";
    const LONG: u64 = 4_000_000_000;

    struct Bench {
        app: App,
        url: String,
        folder: Folder,
        run: tokio::runtime::Runtime,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            Self::with(name, |r| r)
        }

        fn with(name: &str, change: impl FnOnce(axum::Router) -> axum::Router) -> Self {
            let folder = Folder::new(name);
            let run = tokio::runtime::Runtime::new().unwrap();
            let listener = run.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let data = folder.0.join("server");
            let config = Config::read(|name| match name {
                "DATA_DIR" => data.to_str().map(str::to_owned),
                "OWNER_TOKEN" => Some(Self::token("owner")),
                "PUBLIC_URL" => Some(url.clone()),
                _ => None,
            });
            let app = App::open(config.unwrap(), app::clock()).unwrap();
            let router = change(server::api::router(app.clone()));
            run.spawn(async move { axum::serve(listener, router).await });
            let bench = Self { app, url, folder, run };
            for name in ["kim", "sam"] {
                let token = server::sign::sha256(Self::token(name).as_bytes());
                bench.sql("INSERT INTO people (name, role, token, since) VALUES (?, 'member', ?, 0)", (name, token));
            }
            bench
        }

        fn token(name: &str) -> String {
            format!("the-token-of-{name}-in-these-tests")
        }

        fn sql(&self, text: &'static str, with: impl rusqlite::Params + Send + 'static) {
            let done = self.app.change(move |tx, _| Ok(tx.execute(text, with)?));
            self.run.block_on(done).map_err(|f| f.failure.error).unwrap();
        }

        /// Puts a version there as a server of before did, which looked at no format.
        fn put(&self, version: u32, by: &'static str, list: &[u8], files: &[Vec<u8>]) -> Sha {
            let list = list.to_vec();
            let Storage::Folder(folder) = &self.app.storage else { panic!() };
            let mut names = vec![];
            for content in [list].iter().chain(files) {
                let sha = Sha::of_digest(&server::sign::sha256(content));
                let path = folder.path(&sha);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, content).unwrap();
                let text = "INSERT INTO blobs (sha256, size, announced, verified) VALUES (?, ?, ?, 1) ON CONFLICT DO NOTHING";
                self.sql(text, (sha.as_str().to_owned(), content.len() as u32, now()));
                names.push(sha);
            }
            let text = "INSERT INTO versions (tile, version, manifest, by, at, note) VALUES (?, ?, ?, ?, ?, 'n')";
            self.sql(text, (A, version, names[0].as_str().to_owned(), by, now()));
            for sha in &names {
                let text = "INSERT INTO version_blobs (tile, version, sha256) VALUES (?, ?, ?)";
                self.sql(text, (A, version, sha.as_str().to_owned()));
            }
            names.remove(0)
        }

        fn claim(&self, by: &'static str) {
            self.sql("INSERT INTO claims (tile, by, since, until) VALUES (?, ?, ?, ?)", (A, by, now(), now() + 1800));
        }

        fn convert(&self) {
            assert_eq!(self.run.block_on(server::convert::once(&self.app)).map_err(|f| f.failure.error).unwrap(), 0);
        }

        /// The first version as the server of each format in between left it, one after another, and then the conversion by this one.
        fn convert_by_way_of(&self, formats: &[&str]) {
            (2..).zip(formats).for_each(|(version, format)| self.convert_to(version, format));
            self.convert();
        }

        /// The conversion as the server of this format did it.
        fn convert_to(&self, version: u32, format: &str) {
            self.convert();
            let new = self.app.change(move |tx, _| {
                Ok(tx.query_row("SELECT manifest FROM versions WHERE version = ?", [version], |r| r.get::<_, String>(0))?)
            });
            let list = self.run.block_on(new).map_err(|f| f.failure.error).unwrap();
            let list = Sha::new(&list).unwrap();
            let Storage::Folder(folder) = &self.app.storage else { panic!() };
            let text = zstd::decode_all(&fs::read(folder.path(&list)).unwrap()[..]).unwrap();
            let text = String::from_utf8(text).unwrap().replace(shared::tile::FORMAT, format);
            for table in ["conversions", "version_blobs", "versions"] {
                let text = match table {
                    "conversions" => "DELETE FROM conversions WHERE version = ?",
                    "version_blobs" => "DELETE FROM version_blobs WHERE version = ?",
                    _ => "DELETE FROM versions WHERE version = ?",
                };
                self.sql(text, [version]);
            }
            self.put(version, "sam", &zstd::encode_all(text.as_bytes(), 9).unwrap(), &[]);
            let files = "INSERT OR IGNORE INTO version_blobs (tile, version, sha256) SELECT tile, ?, sha256 FROM version_blobs WHERE version = ?";
            self.sql(files, (version, version - 1));
            self.sql("INSERT INTO conversions (tile, version, converted_from) VALUES (?, ?, ?)", (A, version, version - 1));
        }

        fn person(&self, name: &str) -> Person {
            let dir = self.folder.0.join(name);
            if !is_one(&dir) {
                fs::create_dir_all(dir.join("level")).unwrap();
                begin(&dir, name).unwrap();
                Project::create(&dir, name, PackWriter::create(&dir).unwrap(), &World::default()).unwrap();
            }
            self.open(name)
        }

        fn open(&self, name: &str) -> Person {
            let dir = self.folder.0.join(name);
            let checkout = Checkout::open(&dir, Blobs::at(dir.join("blobs")), Access::new(&self.url, &Self::token(name)).unwrap()).unwrap();
            let (project, mut world) = Project::open(&dir).unwrap();
            world.open = Some(checkout.claimed());
            Person { project: parking_lot::Mutex::new(project), world: RwLock::new(world), checkout }
        }

        /// What an editor of before left behind: the first version of the tile as it was fetched, and one more post that was not published.
        fn left(&self, name: &str) -> Person {
            let made = self.folder.0.join("made");
            fs::create_dir_all(made.join("level/art")).unwrap();
            fs::write(made.join("level/art/iron.dds"), "iron").unwrap();
            let mut world = World::default();
            world.commit("sam", "", models());
            let id = world.new_id();
            world.commit("sam", "", Draft { objects: vec![(id, Some(post(1.0)))], ..Default::default() });
            let blobs = Blobs::at(made.join("blobs"));
            let pictures = Pictures::of(&made.join("level"), made.join(STORED)).unwrap();
            let (_, manifest) = tile::write(&world, place(), &pictures, &[], &blobs).unwrap();
            let files: Vec<Vec<u8>> = manifest.blobs().iter().map(|b| fs::read(blobs.path(&b.sha256)).unwrap()).collect();
            let list = self.put(1, "sam", &old_list(&manifest), &files);

            let dir = self.folder.0.join(name);
            drop(self.person(name));
            fs::create_dir_all(dir.join("level/art")).unwrap();
            fs::copy(made.join("level/art/iron.dds"), dir.join("level/art/iron.dds")).unwrap();
            let id = world.new_id();
            world.open = Some([place()].into());
            world.change(name, "one more", Draft { objects: vec![(id, Some(Object { extra: r#"{"collision":"none"}"#.into(), ..post(4.0) }))], ..Default::default() }).unwrap();
            assert_eq!(world.touched, [place()].into());
            let (mut project, _) = Project::open(&dir).unwrap();
            project.save(Snapshot::of(&world)).unwrap();
            drop(project);
            go_back(&dir, true);
            let prints = world.shapes.iter().map(|(k, s)| (k.clone(), s.hash)).collect();
            let mut known = serde_json::to_value(Known::of(&manifest, &prints)).unwrap();
            for m in known["models"].as_object_mut().unwrap().values_mut() {
                m[1]["collision_node"] = false.into();
                m[1]["billboard"] = serde_json::Value::Null;
            }
            fs::create_dir_all(dir.join(KNOWN)).unwrap();
            fs::write(dir.join(KNOWN).join(format!("{A}.zst")), zstd::encode_all(known.to_string().as_bytes(), 1).unwrap()).unwrap();
            let tiles = serde_json::json!({"me": name, "tiles": {A: {"version": 1, "manifest": list, "until": LONG}}});
            fs::write(dir.join(LIST), tiles.to_string()).unwrap();
            self.open(name)
        }
    }

    struct Person {
        project: parking_lot::Mutex<Project>,
        world: RwLock<World>,
        checkout: Checkout,
    }

    impl Person {
        fn with<T>(&mut self, work: impl FnOnce(&mut Checkout, &Hands) -> T) -> T {
            let (world, project) = (&self.world, &self.project);
            let save = || project.lock().save(Snapshot::of(&world.read())).map(drop);
            work(&mut self.checkout, &Hands { world, save: &save, say: &|_| (), downloads: &|_| () })
        }

        fn look(&mut self) {
            self.with(|c, h| c.look(h.world)).unwrap();
        }

        fn publish(&mut self) -> Result<Outcome> {
            self.with(|c, h| c.publish(&[place()].into(), "note", false, h))
        }

        fn claim(&mut self) -> Result<Outcome> {
            self.with(|c, h| c.claim(&[place()].into(), None, h))
        }

        fn move_all(&self, by: f64) -> Result<()> {
            let mut world = self.world.write();
            let moved = |o: &Arc<Object>| (o.id, Some(Object { pos: [o.pos[0] + by, o.pos[1], o.pos[2]], ..(**o).clone() }));
            let objects = world.objects.values().map(moved).collect();
            world.change("me", "moved", Draft { objects, ..Default::default() }).map(drop)
        }

        fn posts(&self) -> usize {
            self.world.read().objects.values().filter(|o| tile::place_of(o) == place()).count()
        }
    }

    fn place() -> Place {
        A.parse().unwrap()
    }

    fn says(e: Result<impl std::fmt::Debug>) -> String {
        format!("{:#}", e.unwrap_err())
    }

    #[test]
    fn unpublished_work_goes_on_across_the_conversion() {
        let bench = Bench::new("across");
        let mut kim = bench.left("kim");
        bench.claim("kim");
        assert!(kim.move_all(0.5).is_err(), "the server was not asked yet");
        kim.look();
        assert!(matches!(kim.world.read().locks[&place()], Lock::Unconverted(None)));
        for refused in [says(kim.move_all(0.5)), says(kim.publish()), says(kim.claim())] {
            assert!(refused.contains("convert"), "{refused}");
        }
        // Saved in the current format while the tile was not in it yet.
        kim.with(|_, h| (h.save)()).unwrap();
        drop(kim);

        bench.convert();
        let mut kim = bench.open("kim");
        kim.look();
        let held = &kim.checkout.held()[&place()];
        assert!(held.version == 2 && held.until.is_some(), "{held:?}");
        assert_eq!((kim.world.read().touched.len(), kim.posts()), (1, 2));
        kim.move_all(0.5).unwrap();
        assert_eq!(kim.publish().unwrap().done, [(place(), 3)]);

        let mut sam = bench.person("sam");
        sam.look();
        sam.with(|c, h| c.fetch(&[place()].into(), h)).unwrap();
        let places: Vec<f64> = sam.world.read().objects.values().map(|o| o.pos[0]).collect();
        assert_eq!(places, [1.5, 4.5]);
    }

    #[test]
    fn what_was_not_changed_is_the_same_after_the_conversion() {
        let bench = Bench::new("same");
        let mut kim = bench.left("kim");
        bench.claim("kim");
        bench.convert();
        kim.look();
        // The post that is not in the version goes again.
        let last = kim.world.read().rev;
        kim.world.write().undo(last, "kim").unwrap();
        assert_eq!(kim.posts(), 1);
        let done = kim.publish().unwrap();
        assert_eq!((done.done, done.unchanged), (vec![], vec![place()]));

        // As one that fetched it before the conversion, and only looks.
        let mut sam = bench.person("sam");
        sam.look();
        sam.with(|c, h| c.fetch(&[place()].into(), h)).unwrap();
        assert_eq!(sam.claim().unwrap().unchanged, [place()]);
        let done = sam.publish().unwrap();
        assert_eq!((done.done, done.unchanged), (vec![], vec![place()]));
    }

    #[test]
    fn work_whose_claim_ran_out_can_be_claimed_again() {
        let bench = Bench::new("again");
        let mut kim = bench.left("kim");
        bench.convert();
        kim.look();
        assert!(says(kim.publish()).contains("not claimed by you"));
        kim.claim().unwrap();
        assert_eq!(kim.posts(), 2);
        assert_eq!(kim.publish().unwrap().done, [(place(), 3)]);
    }

    #[test]
    fn unpublished_work_goes_on_across_all_conversions() {
        use shared::old::{SECOND, THIRD};
        for (name, formats) in [("twice", &[THIRD][..]), ("thrice", &[SECOND, THIRD])] {
            let bench = Bench::new(name);
            let mut kim = bench.left("kim");
            bench.claim("kim");
            bench.convert_by_way_of(formats);
            kim.look();
            let held = &kim.checkout.held()[&place()];
            let last = formats.len() as u32 + 2;
            assert!(held.version == last && held.until.is_some(), "{held:?}");
            kim.move_all(0.5).unwrap();
            assert_eq!(kim.publish().unwrap().done, [(place(), last + 1)]);
        }
    }

    #[test]
    fn work_in_a_tile_of_the_third_format_goes_on_in_the_fourth() {
        let bench = Bench::new("third");
        drop(bench.left("sam"));
        bench.convert_to(2, shared::old::THIRD);
        // As the editor of before had it: fetched, claimed and changed.
        let mut kim = bench.person("kim");
        kim.look();
        kim.with(|c, h| c.fetch(&[place()].into(), h)).unwrap();
        assert_eq!(kim.posts(), 1, "it shows before the server converted it");
        assert!(matches!(kim.world.read().locks[&place()], Lock::Unconverted(None)));
        bench.claim("kim");
        kim.world.write().touched = [place()].into();
        let moved: Vec<_> = kim.world.read().objects.iter().map(|(id, o)| (*id, Some(Object { pos: [9.0, o.pos[1], o.pos[2]], ..(**o).clone() }))).collect();
        kim.world.write().commit("kim", "moved", Draft { objects: moved, ..Default::default() });
        kim.with(|_, h| (h.save)()).unwrap();
        drop(kim);

        let mut kim = bench.open("kim");
        assert_eq!(kim.posts(), 1, "and from the disk");
        bench.convert();
        kim.look();
        assert!(kim.world.read().locks.is_empty() && kim.checkout.held()[&place()].version == 3);
        assert_eq!(kim.publish().unwrap().done, [(place(), 4)]);
        let blobs = kim.checkout.blobs.clone();
        let list = kim.checkout.held()[&place()].manifest.clone().unwrap();
        assert_eq!(tile::read(&blobs, &list, place()).unwrap().objects[0].pos[0], 9.0);
    }

    #[test]
    fn who_published_between_two_conversions_was_first() {
        let sam = |version, converted_from| Version {
            version,
            manifest: Blob { sha256: Sha::of_digest(&[0; 32]), size: 1 },
            by: "sam".into(),
            at: 0,
            note: String::new(),
            restored_from: None,
            converted_from,
        };
        let all = [sam(4, Some(3)), sam(3, None), sam(2, Some(1)), sam(1, None)];
        assert!(is_conversion_of(&all, 4, 3) && is_conversion_of(&all, 2, 1));
        assert!(!is_conversion_of(&all, 4, 2) && !is_conversion_of(&all, 4, 1));
    }

    #[test]
    fn who_published_after_the_conversion_was_first() {
        let bench = Bench::new("first");
        let mut kim = bench.left("kim");
        bench.convert();
        let mut sam = bench.person("sam");
        sam.claim().unwrap();
        sam.move_all(2.0).unwrap();
        sam.publish().unwrap();

        assert!(says(kim.claim()).contains("somebody else published"));
        assert_eq!((kim.posts(), kim.checkout.held()[&place()].version), (2, 1), "the work is still there");
        kim.with(|c, h| c.release(&[place()].into(), true, h)).unwrap();
        assert_eq!((kim.posts(), kim.checkout.held()[&place()].version), (1, 3));
    }

    #[test]
    fn with_a_server_of_before_one_can_only_look() {
        let me = || async { r#"{"name": "kim", "role": "member", "protocol": 1}"# };
        let bench = Bench::with("before", |r| axum::Router::new().route("/api/v1/me", axum::routing::get(me)).fallback_service(r));
        let mut kim = bench.left("kim");
        bench.claim("kim");
        kim.look();
        assert_eq!(kim.world.read().locks[&place()], Lock::OldServer);
        for refused in [says(kim.move_all(0.5)), says(kim.publish()), says(kim.claim())] {
            assert!(refused.contains("server"), "{refused}");
        }
        assert_eq!(kim.posts(), 2, "the work is still there");
        let mut other = bench.person("other");
        other.checkout.server = kim.checkout.server.clone();
        other.look();
        other.with(|c, h| c.fetch(&[place()].into(), h)).unwrap();
        assert_eq!(other.posts(), 1);
    }

    #[test]
    fn a_plan_nobody_knows_stays_as_it_is_and_locks_its_tile() {
        let bench = Bench::new("plan");
        let mut kim = bench.left("kim");
        bench.convert();
        kim.claim().unwrap();
        kim.publish().unwrap();
        let blobs = kim.checkout.blobs.clone();
        let list = kim.checkout.held()[&place()].manifest.clone().unwrap();
        let mut manifest = tile::read(&blobs, &list, place()).unwrap();
        let text = serde_json::to_string(&manifest).unwrap();
        assert!(!text.contains("plans"));

        let content = b"what a newer editor makes of it";
        let plan = Plan { format: "plan-9".into(), blob: Sha::of_digest(&server::sign::sha256(content)), size: content.len() as u64, zstd: false };
        manifest.plans = [("ground".to_owned(), plan)].into();
        let mut files: Vec<Vec<u8>> = manifest.blobs().iter().filter(|b| blobs.has(b)).map(|b| fs::read(blobs.path(&b.sha256)).unwrap()).collect();
        files.push(content.to_vec());
        let list = zstd::encode_all(&serde_json::to_vec(&manifest).unwrap()[..], 9).unwrap();
        let list = bench.put(4, "sam", &list, &files);
        bench.sql("INSERT INTO current_lists VALUES (?)", (list.as_str().to_owned(),));

        let mut sam = bench.person("sam");
        let refused = says(sam.claim());
        assert!(refused.contains("plan-9") && refused.contains("pdate"), "{refused}");
        assert!(sam.checkout.seen.as_ref().unwrap().tiles.iter().all(|t| t.claim.is_none()));
        assert_eq!(sam.posts(), 2, "it is shown");
        drop(sam);
        // Also after it was closed, and when it is claimed some other way.
        bench.claim("sam");
        let mut sam = bench.open("sam");
        sam.look();
        assert!(says(sam.move_all(1.0)).contains("plan-9"));
        assert!(says(sam.publish()).contains("plan-9"));
        let dir = bench.folder.0.join("sam");
        let pictures = Pictures::of(&dir.join("level"), dir.join(STORED)).unwrap();
        let known = sam.checkout.known(place()).unwrap();
        let (again, _) = tile::write(&sam.world.read(), place(), &pictures, &[&known], &sam.checkout.blobs).unwrap();
        assert_eq!(again.sha256, list, "nothing of it is lost");
    }
}
