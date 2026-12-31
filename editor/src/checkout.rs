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
use shared::api::{Blob, MOST_CLAIMS, NewVersion, Publish, Sha, TileState, Tiles};
use shared::grid::Place;

use crate::claims::SERVER;
use crate::ground;
use crate::hand_out;
use crate::model::{World, now};
use crate::online::names;
use crate::remote::{Access, Server};
use crate::tile::{self, Blobs, Known, Loading, Manifest, Pictures};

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

impl Checkout {
    pub fn open(dir: &Path, blobs: Blobs, access: Access) -> Result<Self> {
        let list = serde_json::from_slice(&fs::read(dir.join(LIST))?).context(LIST)?;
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
        serde_json::from_slice(&bytes).ok()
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
        let me = self.server.me()?.name;
        if me != self.list.me && !world.read().touched.is_empty() {
            bail!("there is work of {} in this map that was not published; sign in as {0} first", self.list.me);
        }
        self.list.me = me;
        self.seen = Some(self.server.tiles()?);
        self.settle(world)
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
        let seen = self.seen.as_ref().context("the server was not asked")?;
        // Clocks differ, so the time that is left counts.
        let skew = |until: u64| now() + until.saturating_sub(seen.now);
        let mut mine = BTreeMap::new();
        for t in &seen.tiles {
            let claim = t.claim.as_ref().filter(|c| c.by == self.list.me);
            let here = self.list.tiles.get(&t.id).map_or(0, |h| h.version) == t.version;
            if let Some(c) = claim.filter(|_| here) {
                mine.insert(t.id, skew(c.until));
            }
        }
        for (p, h) in &mut self.list.tiles {
            h.until = mine.get(p).copied();
        }
        for (p, until) in mine {
            self.list.tiles.entry(p).or_default().until = Some(until);
        }
        world.write().open = Some(self.claimed());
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
        let level = hands.world.read().level.clone();
        loading.pictures(&self.dir.join("level"), &level, &self.blobs)?;
        let mut tries = 0;
        let knowns = loop {
            // The long work on a copy, so that nobody waits for it; unless they keep changing things meanwhile.
            let frozen = hands.world.read().frozen();
            let before = loading.draft(&frozen)?;
            let mut world = hands.world.write();
            // Somebody may have worked on while the files came in.
            if let Some(t) = states.iter().find(|t| world.touched.contains(&t.id)) {
                bail!("tile {} was changed here meanwhile", t.id);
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
        self.not_overtaken(places, hands.world)?;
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
        let others: Vec<String> = places.difference(&claimed).map(Place::to_string).collect();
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
        self.not_closed(places)?;
        let both: BTreeSet<Place> = places.iter().copied().chain([Place::Base]).collect();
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
            (hands.say)(format!("Packing tile {place}"));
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
    let me = server.me()?;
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
