//! What goes on with the server while the map is open: signing in, the tiles, and where everybody's agents are at work.

use std::collections::BTreeMap;
use std::hash::{Hash as _, Hasher as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use glam::Vec3;
use parking_lot::Mutex;
use shared::api::{
    AgentAt, Area, Claim, LONGEST_DOING, LONGEST_NAME, MOST_AGENTS, PRESENT, PersonAt, Present, TileState, Totals,
};
use shared::grid::{Place, Tile};

use crate::checkout::{self, Checkout, Download, Hands, Outcome};
use crate::claims::Lock;
use crate::feedback::Notes;
use crate::library::Library;
use crate::model::{World, now};
use crate::remote::{Access, Server};
use crate::render::Camera;
use crate::session::{Agent, Seen, Session};

/// The server hears so often where agents are, while anybody is at work.
const OFTEN: Duration = Duration::from_secs(3);
const SELDOM: Duration = Duration::from_secs(20);
/// At work: did something so lately.
const AT_WORK: Duration = Duration::from_secs(60);

/// How a tile is, for the window and for agents.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    /// The version on the server; 0 for none.
    pub version: u32,
    /// The one here, None when it was never fetched.
    pub here: Option<u32>,
    pub claim: Option<Claim>,
    /// Can be changed here now.
    pub open: bool,
    /// Was changed here since.
    pub touched: bool,
    pub by: Option<String>,
    pub at: Option<u64>,
    pub note: Option<String>,
    /// Why nobody can work in it with this program.
    pub lock: Option<Lock>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overview {
    pub url: String,
    pub me: String,
    pub area: Option<Area>,
    pub tiles: BTreeMap<Place, Shown>,
    /// Why the server does not answer.
    pub problem: Option<String>,
}

impl Overview {
    /// The version that is here of the tile around `at`.
    pub fn here(&self, at: Vec3) -> Option<u32> {
        self.tiles.get(&Place::At(Tile::at([at.x.into(), at.y.into()])))?.here
    }

    /// The tiles in which nobody can work with this program, by the reason.
    pub fn locks(&self) -> Vec<(&Lock, Vec<Place>)> {
        let mut all: Vec<(&Lock, Vec<Place>)> = vec![];
        for (place, lock) in self.tiles.iter().filter_map(|(p, t)| Some((*p, t.lock.as_ref()?))) {
            match all.iter_mut().find(|(l, _)| *l == lock) {
                Some((_, places)) => places.push(place),
                None => all.push((lock, vec![place])),
            }
        }
        all
    }

    pub fn is_mine(&self, claim: &Claim) -> bool {
        claim.by == self.me
    }
}

struct Heard {
    at: Instant,
    people: Vec<PersonAt>,
    /// When the claims of each person end, by the clock of this computer.
    until: BTreeMap<String, u64>,
}

#[derive(Default)]
pub struct Online {
    pub(crate) checkout: Mutex<Option<Checkout>>,
    /// Apart, so that it can be asked during a long transfer.
    pub(crate) server: Mutex<Option<Arc<Server>>>,
    /// See `feedback.rs`.
    pub(crate) notes: Mutex<Notes>,
    /// Which state of the designs of signs is here, as the presence numbers it. See `signs.rs`.
    pub(crate) signs: Mutex<Option<u64>>,
    /// Held while the designs that are here change.
    pub(crate) learning: Mutex<()>,
    overview: Mutex<Arc<Overview>>,
    download: Mutex<Option<Download>>,
    /// One that nobody asked for. It can go on beside the other.
    pub(crate) coming: Mutex<Option<Download>>,
    heard: Mutex<Option<Heard>>,
    /// Goes up with every change of the overview.
    news: AtomicU64,
    /// To the thread of `follow.rs`.
    wake: OnceLock<SyncSender<()>>,
    /// The map was opened with `Session::enter`. A copy that is opened for a test stays as it is.
    entered: AtomicBool,
}

/// Hues of people, the same as on the web page (`web/src/colours.ts`).
const HUES: [f32; 12] = [257.0, 44.0, 320.0, 86.0, 215.0, 2.0, 278.0, 65.0, 341.0, 236.0, 23.0, 299.0];

/// The colour of a person. It follows from the name, but nobody gets one that is in use already as long as there are others.
pub fn color_of(person: &str) -> [f32; 3] {
    static GIVEN: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
    let mut given = GIVEN.lock();
    let which = given.get(person).copied().unwrap_or_else(|| {
        let own = person.chars().fold(2_166_136_261u32, |h, c| (h ^ c as u32).wrapping_mul(16_777_619)) as usize;
        let mut order = (0..HUES.len()).map(|i| (own + i) % HUES.len());
        let free = order.find(|i| !given.values().any(|g| g == i));
        let which = free.unwrap_or(own % HUES.len());
        given.insert(person.to_owned(), which);
        which
    });
    of_hue(HUES[which])
}

/// OKLCH to sRGB, with one lightness for all.
fn of_hue(hue: f32) -> [f32; 3] {
    const LIGHTNESS: f32 = 0.78;
    const CHROMA: f32 = 0.13;
    let (b, a) = hue.to_radians().sin_cos();
    let (a, b) = (a * CHROMA, b * CHROMA);
    let l = (LIGHTNESS + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m = (LIGHTNESS - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s = (LIGHTNESS - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    let linear = [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ];
    linear.map(|v| match v.clamp(0.0, 1.0) {
        v if v <= 0.003_130_8 => v * 12.92,
        v => 1.055 * v.powf(1.0 / 2.4) - 0.055,
    })
}

fn short(text: &str, most: usize) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(most).collect()
}

fn told(a: &Agent) -> Option<AgentAt> {
    let camera = a.seen.as_ref().map(|s| s.camera);
    // The latest picture shows more than the place, when it is about that place.
    let at = a.focus.or(camera.map(|c| c.at))?;
    let camera = camera.filter(|c| (c.at - at).length() < 300.0);
    let (eye, at) = camera.map_or((None, at), |c| (Some(c.eye), c.at));
    let finite = at.is_finite() && eye.is_none_or(Vec3::is_finite);
    finite.then(|| AgentAt {
        name: short(&a.name, LONGEST_NAME),
        at: at.into(),
        eye: eye.map(Into::into),
        fov: camera.map(|c| c.fov),
        above: camera.and_then(|c| c.flat),
        doing: short(a.purpose.as_ref().unwrap_or(&a.doing), LONGEST_DOING),
        idle: a.last.elapsed().as_secs().min(u32::MAX.into()) as u32,
    })
}

fn totals(a: &Agent) -> Totals {
    let count = |n: usize| n.try_into().unwrap_or(u32::MAX);
    Totals { looks: count(a.looks), edits: count(a.edits) }
}

/// As an agent of this window, without a picture.
fn shown(person: &str, a: &AgentAt, did: Totals, heard: Instant) -> Agent {
    let camera = a.eye.map(|eye| Camera {
        eye: eye.into(),
        at: a.at.into(),
        fov: a.fov.unwrap_or(60.0).clamp(5.0, 150.0),
        flat: a.above,
    });
    let mut number = std::hash::DefaultHasher::new();
    [a.at, a.eye.unwrap_or_default()].map(|p| p.map(f32::to_bits)).hash(&mut number);
    let seen = camera.map(|camera| Seen {
        camera,
        aspect: 16.0 / 9.0,
        width: 0,
        height: 0,
        pixels: Arc::default(),
        number: number.finish() >> 1,
    });
    let owner = short(person, LONGEST_NAME);
    Agent {
        name: format!("{owner}/{}", short(&a.name, LONGEST_NAME)),
        owner: Some(owner),
        color: color_of(person),
        seen: seen.map(Arc::new),
        sights: Default::default(),
        focus: Some(a.at.into()),
        doing: short(&a.doing, LONGEST_DOING),
        purpose: Some(short(&a.doing, LONGEST_DOING)),
        last: heard.checked_sub(Duration::from_secs(a.idle.into())).unwrap_or(heard),
        edits: did.edits as usize,
        looks: did.looks as usize,
    }
}

impl Online {
    /// The map in `dir` was opened. Says in which tiles may be worked, also when the server cannot be asked.
    pub(crate) fn attach(&self, dir: &Path, world: &mut World, library: &Library) -> Result<()> {
        self.detach();
        if !checkout::is_one(dir) {
            return Ok(());
        }
        world.open = Some(Default::default());
        let Some(access) = Access::read(&library.access())? else { return Ok(()) };
        let url = access.url.clone();
        let checkout = Checkout::open(dir, library.blobs(), access)?;
        world.open = Some(checkout.claimed());
        *self.server.lock() = Some(checkout.server.clone());
        self.show(&checkout, world, Some(url), None);
        *self.checkout.lock() = Some(checkout);
        Ok(())
    }

    pub(crate) fn detach(&self) {
        *self.server.lock() = None;
        *self.heard.lock() = None;
        *self.checkout.lock() = None;
        *self.overview.lock() = Arc::default();
        self.forget_feedback();
        self.forget_signs();
        self.tell();
    }

    pub(crate) fn tell(&self) {
        self.news.fetch_add(1, Ordering::SeqCst);
        self.wake();
    }

    pub(crate) fn wakes(&self, thread: SyncSender<()>) {
        self.wake.set(thread).ok();
    }

    /// Lets new versions be looked for. When the thread is at work it looks once more after that.
    pub(crate) fn wake(&self) {
        if let Some(thread) = self.wake.get() {
            thread.try_send(()).ok();
        }
    }

    pub(crate) fn by_itself(&self) -> bool {
        self.entered.load(Ordering::SeqCst)
    }

    /// Goes up when something changed that the window shows.
    pub fn news(&self) -> u64 {
        self.news.load(Ordering::SeqCst)
    }

    pub fn overview(&self) -> Arc<Overview> {
        self.overview.lock().clone()
    }

    /// The tiles that are coming in now.
    pub fn download(&self) -> Option<Download> {
        let asked = self.download.lock().clone();
        asked.or_else(|| self.coming.lock().clone())
    }

    /// Agents of other people.
    pub fn others(&self) -> Vec<Agent> {
        let heard = self.heard.lock();
        let Some(h) = heard.as_ref().filter(|h| h.at.elapsed().as_secs() < PRESENT) else {
            return vec![];
        };
        let me = &self.overview.lock().me;
        let others = h.people.iter().filter(|p| p.name != *me);
        let agents = |p: &PersonAt| -> Vec<Agent> {
            let did = p.totals.iter().copied().chain(std::iter::repeat(Totals::default()));
            p.agents.iter().zip(did).map(|(a, did)| shown(&p.name, a, did, h.at)).collect()
        };
        others.flat_map(agents).collect()
    }

    /// Names of the others whose program is open.
    pub fn present(&self) -> Vec<String> {
        let me = &self.overview.lock().me;
        let heard = self.heard.lock();
        let people = heard.iter().flat_map(|h| &h.people).map(|p| p.name.clone());
        people.filter(|n| n != me).collect()
    }

    /// When this claim ends. That moves on while its owner is at work.
    pub fn ends(&self, claim: &Claim) -> u64 {
        let heard = self.heard.lock();
        let later = heard.as_ref().and_then(|h| h.until.get(&claim.by).copied());
        later.unwrap_or(claim.until)
    }

    pub(crate) fn show(&self, c: &Checkout, world: &World, url: Option<String>, problem: Option<String>) {
        let open = world.open.clone().unwrap_or_default();
        let mut tiles: BTreeMap<Place, Shown> = BTreeMap::new();
        for (place, held) in c.held().iter().filter(|(_, h)| h.manifest.is_some()) {
            let of = tiles.entry(*place).or_default();
            (of.here, of.version) = (Some(held.version), held.version);
        }
        for TileState { id, version, by, at, note, claim, .. } in c.seen.iter().flat_map(|s| s.tiles.clone()) {
            let of = tiles.entry(id).or_default();
            (of.version, of.by, of.at, of.note, of.claim) = (version, by, at, note, claim);
        }
        for p in &open {
            tiles.entry(*p).or_default().open = true;
        }
        for (p, lock) in &world.locks {
            tiles.entry(*p).or_default().lock = Some(lock.clone());
        }
        for p in &world.touched {
            tiles.entry(*p).or_default().touched = true;
        }
        let mut shown = self.overview.lock();
        let new = Overview {
            url: url.unwrap_or_else(|| shown.url.clone()),
            me: c.me().to_owned(),
            area: c.seen.as_ref().map(|s| s.area.clone()).or_else(|| shown.area.clone()),
            tiles,
            problem,
        };
        if **shown != new {
            *shown = Arc::new(new);
            self.tell();
        }
    }

    fn trouble(&self, problem: Option<String>) {
        let mut shown = self.overview.lock();
        if shown.problem != problem {
            Arc::make_mut(&mut shown).problem = problem;
            self.tell();
        }
    }

    /// Tells the server where the agents are and hears of the others, for as long as the program runs.
    pub(crate) fn keep_up(session: &Arc<Session>) -> Result<()> {
        let weak = Arc::downgrade(session);
        let thread = std::thread::Builder::new().name("online".into());
        thread.spawn(move || {
            let (mut last, mut changed) = (None::<Instant>, None);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(session) = weak.upgrade() else { return };
                let Some(server) = session.online.server.lock().clone() else {
                    (last, changed) = (None, None);
                    continue;
                };
                let failing = session.online.overview.lock().problem.is_some();
                let busy = session.everyone().iter().any(|a| a.last.elapsed() < AT_WORK);
                let every = if busy && !failing { OFTEN } else { SELDOM };
                if last.is_some_and(|l| l.elapsed() < every) {
                    continue;
                }
                last = Some(Instant::now());
                match session.meet(&server, changed) {
                    Ok(now) => changed = now,
                    Err(e) => {
                        session.online.trouble(Some(format!("{e:#}")));
                        // Without the server claims run out all the same.
                        session.end_claims(None).ok();
                    }
                }
            }
        })?;
        Ok(())
    }
}

impl Session {
    /// One word to the server and back. Gives the number of the state of the tiles that is known here now.
    fn meet(&self, server: &Server, known: Option<u64>) -> Result<Option<u64>> {
        let mut agents: Vec<_> = self.agents().iter().filter_map(|a| Some((told(a)?, totals(a)))).collect();
        agents.sort_by_key(|(a, _)| a.idle);
        agents.truncate(MOST_AGENTS);
        let (agents, totals) = agents.into_iter().unzip();
        let answer = server.meet(&Present { agents, totals })?;
        let here = |t: u64| now() + t.saturating_sub(answer.now);
        let until: BTreeMap<String, u64> = answer.until.into_iter().map(|(p, t)| (p, here(t))).collect();
        let mine = until.get(&self.online.overview().me).copied();
        *self.online.heard.lock() = Some(Heard { at: Instant::now(), people: answer.people, until });
        self.end_claims(mine)?;
        self.follow_feedback(answer.feedback)?;
        // The tiles do not wait for signs that cannot be had.
        let signs = self.follow_designs(answer.signs);
        if known == Some(answer.changed) {
            signs?;
            self.online.trouble(None);
            return Ok(known);
        }
        // During a transfer the lock is taken; that ends with a look of its own, and the next round comes by again.
        let Some(mut slot) = self.online.checkout.try_lock() else { return Ok(known) };
        let Some(checkout) = slot.as_mut() else { return Ok(known) };
        let world = self.world()?;
        checkout.look(&world)?;
        self.online.show(checkout, &world.read(), None, None);
        signs?;
        Ok(Some(answer.changed))
    }

    /// Tiles whose claim ran out are closed. During a transfer that waits.
    fn end_claims(&self, until: Option<u64>) -> Result<()> {
        let Some(mut slot) = self.online.checkout.try_lock() else { return Ok(()) };
        let Some(checkout) = slot.as_mut() else { return Ok(()) };
        let world = self.world()?;
        checkout.last_until(until, &world)?;
        let problem = self.online.overview.lock().problem.clone();
        self.online.show(checkout, &world.read(), None, problem);
        Ok(())
    }

    /// Opens the map. With `access` that is kept for the next time; without, the one of last time is used.
    pub fn enter(&self, access: Option<Access>) -> Result<()> {
        self.exclusive(|| {
            let file = self.library.access();
            let before = Access::read(&file);
            let mut new = None;
            if let Some(a) = access {
                self.say("Asking the server");
                let me = Server::new(a.clone()).me()?;
                a.write(&file)?;
                self.library.prepare(&me.name)?;
                new = Some(me.name);
            }
            Access::read(&file)?.context("give your token first")?;
            self.say("Opening the map");
            self.online.entered.store(true, Ordering::SeqCst);
            self.open(&self.library.map())?;
            let whose = self.online.overview().me.clone();
            if new.is_none_or(|n| n == whose) || self.world()?.read().touched.is_empty() {
                return Ok(());
            }
            self.close();
            if let Ok(Some(before)) = before {
                before.write(&file)?;
            }
            bail!("This map has work of {whose} that was not published. Sign in as {whose}, and let an agent publish or release it first")
        })?;
        if let Err(e) = self.look_at_tiles() {
            // Without a network the map that is here can still be seen, and the claimed tiles changed.
            self.online.trouble(Some(format!("{e:#}")));
        }
        Ok(())
    }

    /// Work on the tiles, one at a time; who comes second waits.
    fn with_tiles<T>(&self, work: impl FnOnce(&mut Checkout, &Hands) -> Result<T>) -> Result<T> {
        let mut slot = self.online.checkout.lock();
        let Some(checkout) = slot.as_mut() else {
            bail!("this map is not connected to the server");
        };
        let world = self.world()?;
        let done = self.exclusive(|| {
            let save = || self.save().map(|_| ());
            let say = |s: String| self.say(s);
            let downloads = |d: Download| *self.online.download.lock() = Some(d);
            work(checkout, &Hands { world: &world, save: &save, say: &say, downloads: &downloads })
        });
        *self.online.download.lock() = None;
        let problem = self.online.overview.lock().problem.clone().filter(|_| done.is_err());
        self.online.show(checkout, &world.read(), None, problem);
        done
    }

    pub fn look_at_tiles(&self) -> Result<()> {
        self.with_tiles(|c, hands| c.look(hands.world))
    }

    pub fn claim(&self, tiles: &[Place], note: Option<&str>) -> Result<Outcome> {
        let done = self.with_tiles(|c, hands| c.claim(&tiles.iter().copied().collect(), note, hands))?;
        self.say(format!("Claimed {}", names(tiles)));
        Ok(done)
    }

    /// Fetches the current version of these tiles, or of all that there are.
    pub fn fetch_tiles(&self, tiles: Option<&[Place]>) -> Result<Outcome> {
        let done = self.with_tiles(|c, hands| {
            c.look(hands.world)?;
            let all = || c.seen.iter().flat_map(|s| &s.tiles).filter(|t| t.manifest.is_some()).map(|t| t.id).collect();
            let wanted: std::collections::BTreeSet<Place> = tiles.map_or_else(all, |t| t.iter().copied().collect());
            // What was changed here stays until it is published or discarded.
            let touched = hands.world.read().touched.clone();
            let wanted = if tiles.is_none() { wanted.difference(&touched).copied().collect() } else { wanted };
            c.fetch(&wanted, hands)
        })?;
        self.say(format!("Fetched {} tiles; {} were up to date", done.done.len(), done.unchanged.len()));
        Ok(done)
    }

    /// Loads all tiles again, for when something looks wrong. Work of this person stays.
    pub fn refresh_tiles(&self) -> Result<()> {
        let (done, left) = self.with_tiles(|c, hands| c.refresh(hands))?;
        let kept = if left > 0 { format!("; left alone what you claimed or changed: {left}") } else { String::new() };
        self.say(format!("Tiles refreshed: {done}{kept}"));
        Ok(())
    }

    pub fn publish(&self, tiles: &[Place], note: &str, keep: bool) -> Result<Outcome> {
        let done = self.with_tiles(|c, hands| c.publish(&tiles.iter().copied().collect(), note, keep, hands))?;
        let new: Vec<String> = done.done.iter().map(|(p, v)| format!("{} version {v}", p.short())).collect();
        self.say(match new.is_empty() {
            true => "Nothing was changed there, so there is no new version".to_owned(),
            false => format!("Published {}", new.join(", ")),
        });
        Ok(done)
    }

    /// Gives the models of each tile that had any.
    pub fn take_ground(&self, tiles: &[Place], dry_run: bool) -> Result<BTreeMap<Place, Vec<Arc<str>>>> {
        let taken = self.with_tiles(|c, hands| c.take_ground(&tiles.iter().copied().collect(), dry_run, hands))?;
        if !dry_run && !taken.is_empty() {
            self.say(format!("Took the ground of {} out of base", names(&taken.keys().copied().collect::<Vec<_>>())));
        }
        Ok(taken)
    }

    pub fn release(&self, tiles: &[Place], discard: bool) -> Result<()> {
        self.with_tiles(|c, hands| c.release(&tiles.iter().copied().collect(), discard, hands))?;
        self.say(format!("Let go of {}", names(tiles)));
        Ok(())
    }
}

/// For people: `MM61, MN61`.
pub fn names(tiles: &[Place]) -> String {
    let names: Vec<String> = tiles.iter().map(|p| p.short()).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(focus: Option<Vec3>, eye: Option<Vec3>) -> Agent {
        let camera = |eye| Camera { eye, at: Vec3::new(10.0, 20.0, 1.0), fov: 50.0, flat: None };
        let seen = eye.map(|e| Seen {
            camera: camera(e),
            aspect: 1.0,
            width: 1,
            height: 1,
            pixels: Arc::new(vec![0; 4]),
            number: 3,
        });
        Agent {
            name: "painter".into(),
            owner: None,
            color: [0.0; 3],
            seen: seen.map(Arc::new),
            sights: Default::default(),
            focus,
            doing: "look".into(),
            purpose: Some("a new\nroof".into()),
            last: Instant::now(),
            edits: 1,
            looks: 2,
        }
    }

    #[test]
    fn people_get_colours_of_their_own() {
        let names = ["kim", "sam", "robin", "alex"];
        let colors = names.map(|n| color_of(n).map(f32::to_bits));
        for (i, c) in colors.iter().enumerate() {
            assert!(!colors[..i].contains(c), "{}", names[i]);
        }
        assert_eq!(color_of("kim").map(f32::to_bits), colors[0]);
        let [r, g, b] = of_hue(23.0);
        assert!(r > 0.9 && g < 0.75 && b < 0.75, "red: {r} {g} {b}");
    }

    #[test]
    fn others_see_where_an_agent_looks() {
        let here = agent(None, Some(Vec3::ZERO));
        let a = told(&here).unwrap();
        assert_eq!((a.at, a.eye, a.doing.as_str()), ([10.0, 20.0, 1.0], Some([0.0; 3]), "a new roof"));
        let there = shown("kim", &a, totals(&here), Instant::now());
        assert_eq!((there.looks, there.edits), (2, 1));
        assert_eq!((there.name.as_str(), there.color), ("kim/painter", color_of("kim")));
        assert_eq!((there.owner.as_deref(), there.own_name()), (Some("kim"), "painter"));
        assert_eq!(there.seen.unwrap().camera.at, Vec3::new(10.0, 20.0, 1.0));

        let far = told(&agent(Some(Vec3::new(5000.0, 0.0, 0.0)), Some(Vec3::ZERO))).unwrap();
        assert_eq!((far.at, far.eye), ([5000.0, 0.0, 0.0], None), "its picture is of another place");
        assert!(told(&agent(None, None)).is_none());
        assert!(told(&agent(Some(Vec3::NAN), None)).is_none());
    }
}
