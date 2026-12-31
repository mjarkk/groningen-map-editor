//! New versions of tiles come by themselves, also while the program runs, and so do tiles that somebody made where nothing was. A thread of its
//! own does this: that of `online.rs` keeps the claims alive and must go on meanwhile. It sleeps until something about the tiles changed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::Result;
use parking_lot::MutexGuard;
use shared::api::TileState;
use shared::grid::Place;

use crate::checkout::{Arrived, Download, Hands, Stage};
use crate::online::{Overview, names};
use crate::session::Session;

/// Put in the map at once. Who claims or publishes meanwhile waits for one such part.
const PART: usize = 4;
/// Until the next look when somebody uses the tiles, or an export or merge runs.
const IN_USE: Duration = Duration::from_secs(2);
/// After the first failure; doubles with each that follows.
const PAUSE: Duration = Duration::from_secs(15);
const LONGEST: Duration = Duration::from_secs(10 * 60);
/// Smaller downloads are over before anybody could read about them.
const UNSEEN: u64 = 8 << 20;
/// The thread of `online.rs` holds the tiles for a moment when it tells the news.
const MOMENT: Duration = Duration::from_secs(1);

pub(crate) fn start(session: &Arc<Session>) -> Result<()> {
    let (wake, woken) = sync_channel(1);
    session.online.wakes(wake);
    let weak: Weak<Session> = Arc::downgrade(session);
    std::thread::Builder::new().name("new versions".into()).spawn(move || {
        let (mut work, mut pause) = (Work::default(), None);
        loop {
            let ended = match pause {
                None => woken.recv().is_err(),
                Some(t) => woken.recv_timeout(t) == Err(RecvTimeoutError::Disconnected),
            };
            let Some(session) = weak.upgrade().filter(|_| !ended) else { return };
            pause = work.round(&session);
        }
    })?;
    Ok(())
}

/// Tiles of which others published a newer version than the one here. Those in which this person works or has changes are left alone: there the
/// agents decide. Those that were never here come once most of the map is: the first download is large and waits until somebody asks for it,
/// also after a claim, which gets only a few tiles.
pub fn newer(all: &Overview) -> BTreeMap<Place, u32> {
    let made = all.tiles.values().filter(|t| t.version > 0);
    let (here, there) = made.fold((0, 0), |(here, there), t| (here + usize::from(t.here.is_some()), there + 1));
    let most = here * 2 >= there;
    let wanted = all.tiles.iter().filter(|(_, t)| {
        let mine = t.open || t.claim.as_ref().is_some_and(|c| all.is_mine(c));
        t.here.map_or(most && t.version > 0, |here| here < t.version) && !t.touched && !mine
    });
    wanted.map(|(p, t)| (*p, t.version)).collect()
}

#[derive(Default)]
struct Work {
    /// How often each version could not be had.
    failed: BTreeMap<(Place, u32), u32>,
    /// Failures since something succeeded.
    in_a_row: u32,
    not_before: Option<Instant>,
    /// What came since all was up to date, and who made it.
    came: BTreeMap<Place, String>,
}

impl Work {
    /// Does one part. Gives when to look again; None: when something changed.
    fn round(&mut self, session: &Session) -> Option<Duration> {
        let all = session.online.overview();
        // Without the server there is nothing to try; when it is back that is news, and this begins anew.
        if all.problem.is_some() || !session.follows() {
            *self = Self::default();
            return None;
        }
        let new = newer(&all);
        self.failed.retain(|(p, version), _| new.get(p) == Some(version));
        if new.is_empty() {
            if !self.came.is_empty() {
                crate::memory::give_back();
            }
            *self = Self::default();
            return None;
        }
        let left = self.not_before.map(|t| t.saturating_duration_since(Instant::now()));
        if let Some(left) = left.filter(|t| !t.is_zero()) {
            return Some(left);
        }
        if session.busy.load(Ordering::Acquire) {
            return Some(IN_USE);
        }
        let part = self.part(&new);
        match session.follow(&part) {
            Ok(None) => Some(IN_USE),
            Ok(Some(done)) => {
                (self.in_a_row, self.not_before) = (0, None);
                if done.is_empty() {
                    return Some(IN_USE);
                }
                self.came.extend(done.into_iter().map(|t| (t.id, t.by.unwrap_or_else(|| "somebody".into()))));
                session.say(told(&self.came));
                Some(Duration::ZERO)
            }
            Err(e) => {
                let (first, pause) = self.went_wrong(&part, &new);
                if first {
                    session.say(format!("New versions could not be fetched, this is tried again later: {e:#}"));
                }
                Some(pause)
            }
        }
    }

    /// What to get now. What failed comes last and one by one, so that it does not hold up the rest.
    fn part(&self, new: &BTreeMap<Place, u32>) -> BTreeSet<Place> {
        let mut list: Vec<(u32, Place)> = new.iter().map(|(p, v)| (self.failed.get(&(*p, *v)).copied().unwrap_or(0), *p)).collect();
        list.sort_unstable();
        let least = list.first().map_or(0, |(times, _)| *times);
        let most = if least == 0 { PART } else { 1 };
        list.into_iter().take_while(|(times, _)| *times == least).take(most).map(|(_, p)| p).collect()
    }

    /// Gives whether the person should hear of it, and how long to wait.
    fn went_wrong(&mut self, part: &BTreeSet<Place>, new: &BTreeMap<Place, u32>) -> (bool, Duration) {
        let mut first = self.in_a_row == 0;
        for p in part {
            let times = self.failed.entry((*p, new[p])).or_default();
            first &= *times == 0;
            *times += 1;
        }
        let pause = PAUSE.saturating_mul(1 << self.in_a_row.min(10)).min(LONGEST);
        self.in_a_row += 1;
        self.not_before = Some(Instant::now() + pause);
        (first, pause)
    }
}

/// `New: 16984-10641, 16985-10641 by kim; 12 tiles by sam`.
fn told(came: &BTreeMap<Place, String>) -> String {
    const NAMED: usize = 5;
    let mut of: BTreeMap<&str, Vec<Place>> = BTreeMap::new();
    for (place, by) in came {
        of.entry(by).or_default().push(*place);
    }
    let of = of.into_iter().map(|(by, tiles)| match tiles.len() {
        ..=NAMED => format!("{} by {by}", names(&tiles)),
        n => format!("{n} tiles by {by}"),
    });
    format!("New: {}", of.collect::<Vec<_>>().join("; "))
}

impl Session {
    fn follows(&self) -> bool {
        self.online.by_itself() && self.wants_new_versions()
    }

    /// Puts the version of the server of these tiles in the map. None when somebody uses the tiles or long work runs: then not now.
    fn follow(&self, part: &BTreeSet<Place>) -> Result<Option<Vec<TileState>>> {
        let known = {
            let slot = self.online.checkout.try_lock_for(MOMENT);
            slot.as_ref().and_then(|s| s.as_ref()).map(|c| (c.server.clone(), c.states(part)))
        };
        let Some((server, states)) = known else { return Ok(None) };
        // Nothing is held while the files come in: claiming, publishing and saving go on.
        let tell = |d: Download| {
            if matches!(d.stage, Stage::Getting { all, .. } if all > UNSEEN) {
                *self.online.coming.lock() = Some(d);
            }
        };
        let arrived = Arrived::get(&server, &self.library.blobs(), states, &tell);
        *self.online.coming.lock() = None;
        let mut arrived = arrived?;

        let Some(mut slot) = self.online.checkout.try_lock_for(MOMENT) else { return Ok(None) };
        let Some(checkout) = slot.as_mut().filter(|c| Arc::ptr_eq(&c.server, &server)) else { return Ok(None) };
        let Ok(world) = self.world() else { return Ok(None) };
        checkout.look(&world)?;
        self.online.show(checkout, &world.read(), None, None);
        // It may be claimed by now, or changed, or older than the newest again.
        let wanted = newer(&self.online.overview());
        arrived.retain(|t| wanted.get(&t.id) == Some(&t.version));
        let states: Vec<TileState> = arrived.states().cloned().collect();
        if states.is_empty() || !self.follows() {
            return Ok(Some(vec![]));
        }
        let save = || self.save_unsaid().map(|_| ());
        let hands = Hands { world: &world, save: &save, say: &|_| (), downloads: &|_| () };
        let done = self.beside(|| checkout.put(arrived, &hands));
        self.online.show(checkout, &world.read(), None, None);
        // Who waits goes first, also when there is more to do here.
        MutexGuard::unlock_fair(slot);
        Ok(done?.map(|()| states))
    }
}

#[cfg(test)]
mod tests {
    use shared::api::Claim;

    use super::*;
    use crate::online::Shown;

    fn place(x: u32) -> Place {
        format!("{x}-10641").parse().unwrap()
    }

    fn claim(by: &str) -> Option<Claim> {
        Some(Claim { tile: place(1), by: by.into(), since: 0, until: 0, note: None })
    }

    #[test]
    fn what_is_here_and_nobody_works_in_comes_by_itself() {
        let old = Shown { version: 3, here: Some(2), ..Default::default() };
        let tiles = [
            ("newer", old.clone(), true),
            ("newer, and somebody else goes on in it", Shown { claim: claim("kim"), ..old.clone() }, true),
            ("current", Shown { here: Some(3), ..old.clone() }, false),
            ("never here, nor anything else", Shown { here: None, ..old.clone() }, false),
            ("changed here", Shown { touched: true, ..old.clone() }, false),
            ("claimed, here or on another computer", Shown { claim: claim("sam"), ..old.clone() }, false),
            ("open", Shown { open: true, ..old.clone() }, false),
            ("older on the server, after a backup was put back", Shown { version: 1, ..old }, false),
        ];
        for (what, tile, comes) in tiles {
            let all = Overview { me: "sam".into(), tiles: [(place(1), tile)].into(), ..Default::default() };
            let wanted = if comes { BTreeMap::from([(place(1), 3)]) } else { BTreeMap::new() };
            assert_eq!(newer(&all), wanted, "{what}");
        }
    }

    #[test]
    fn tiles_that_were_never_here_come_once_most_of_the_map_is() {
        let wanted = |here: u32, new: Shown| {
            let mut tiles: BTreeMap<Place, Shown> =
                (0..4).map(|x| (place(x), Shown { version: 1, here: (x < here).then_some(1), ..Default::default() })).collect();
            tiles.insert(place(9), new);
            newer(&Overview { me: "sam".into(), tiles, ..Default::default() })
        };
        let made = Shown { version: 2, ..Default::default() };
        assert_eq!(wanted(4, made.clone()), [(place(9), 2)].into());
        assert_eq!(wanted(3, made.clone()), [(place(3), 1), (place(9), 2)].into());
        assert!(wanted(2, made.clone()).is_empty(), "a claim got a few, the first download still waits");
        assert!(wanted(0, made.clone()).is_empty());

        assert_eq!(wanted(4, Shown { claim: claim("kim"), ..made.clone() }), [(place(9), 2)].into());
        assert!(wanted(4, Shown { claim: claim("sam"), ..made.clone() }).is_empty());
        assert!(wanted(4, Shown { touched: true, ..made }).is_empty(), "work here in a tile that somebody else made first");
        assert!(wanted(4, Shown { claim: claim("kim"), ..Default::default() }).is_empty(), "claimed, but nothing was made yet");
    }

    #[test]
    fn a_failure_is_told_once_and_does_not_hold_up_the_rest() {
        let new: BTreeMap<Place, u32> = (0..6).map(|x| (place(x), 2)).collect();
        let mut work = Work::default();
        let first = work.part(&new);
        assert_eq!(first, (0..4).map(place).collect());
        assert_eq!(work.went_wrong(&first, &new), (true, PAUSE));

        // The others are next, all else after that, and one by one.
        let second = work.part(&new);
        assert_eq!(second, (4..6).map(place).collect());
        assert_eq!(work.went_wrong(&second, &new), (false, PAUSE * 2));
        assert_eq!(work.part(&new), [place(0)].into());

        // Something else came meanwhile; the same failure again is no news.
        work.in_a_row = 0;
        assert_eq!(work.went_wrong(&[place(0)].into(), &new), (false, PAUSE));
        assert_eq!(work.part(&new), [place(1)].into());
        let last = (0..20).map(|_| work.went_wrong(&[place(0)].into(), &new)).last();
        assert_eq!(last, Some((false, LONGEST)));

        // A next version starts anew.
        let newer = BTreeMap::from([(place(0), 3), (place(1), 2)]);
        assert_eq!(work.part(&newer), [place(0)].into());
    }

    #[test]
    fn who_made_it_is_told() {
        let mut came: BTreeMap<Place, String> = [(place(1), "kim".into()), (place(2), "kim".into())].into();
        assert_eq!(told(&came), "New: 1-10641, 2-10641 by kim");
        came.extend((3..9).map(|x| (place(x), "sam".into())));
        assert_eq!(told(&came), "New: 1-10641, 2-10641 by kim; 6 tiles by sam");
    }
}
