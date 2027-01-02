//! What people think of places in the map. The server keeps it, apart from the tiles: anybody leaves it anywhere. Here is the copy of
//! this computer, where it shows, and which of it is asked for.

use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use glam::Vec3;
use shared::api::{Code, Feedback, LONGEST_FEEDBACK, LONGEST_NAME, NewFeedback, ResolveFeedback};
use shared::grid::{Place, Tile};

use crate::geom::inside;
use crate::labels;
use crate::model::now;
use crate::online::Online;
use crate::remote::{Refused, Server};
use crate::render::{Camera, Line};
use crate::session::Session;

/// Metres from the eye within which it shows.
const NEAR: f32 = 150.0;
/// From above: it shows while the picture is at most so many metres high.
const ABOVE: f32 = 600.0;
/// The pin stands so high over the place.
const HEAD: f32 = 3.0;
pub const COLOR: [f32; 3] = [1.0, 0.25, 0.55];

/// What was last heard from the server.
#[derive(Default)]
pub struct Notes {
    /// Which state of it, as the presence numbers it.
    number: u64,
    /// Goes up with every change of `all`.
    revision: u64,
    all: Arc<Vec<Feedback>>,
}

/// Somebody else wrote it: no control characters but new lines, and not endless.
fn clean(text: &str, most: usize) -> String {
    let plain = |c: char| if c.is_control() && c != '\n' { ' ' } else { c };
    text.chars().map(plain).take(most).collect()
}

/// As kept here: checked, and with the times by the clock of this computer.
fn taken(mut f: Feedback, server_now: u64) -> Option<Feedback> {
    let here = |t: u64| now().saturating_sub(server_now.saturating_sub(t));
    f.at.iter().all(|v| v.is_finite()).then_some(())?;
    f.text = clean(&f.text, LONGEST_FEEDBACK);
    f.by = clean(&f.by, LONGEST_NAME).replace('\n', " ");
    f.made = here(f.made);
    if let Some(r) = &mut f.resolved {
        r.by = clean(&r.by, LONGEST_NAME).replace('\n', " ");
        r.at = here(r.at);
        r.note = r.note.as_ref().map(|n| clean(n, LONGEST_FEEDBACK));
    }
    Some(f)
}

pub fn tile_of(f: &Feedback) -> Place {
    Place::At(Tile::at([f.at[0].into(), f.at[1].into()]))
}

impl Online {
    pub fn feedback(&self) -> Arc<Vec<Feedback>> {
        self.notes.lock().all.clone()
    }

    pub fn feedback_revision(&self) -> u64 {
        self.notes.lock().revision
    }

    pub(crate) fn forget_feedback(&self) {
        let mut notes = self.notes.lock();
        *notes = Notes { revision: notes.revision + 1, ..Default::default() };
    }

    fn keep_feedback(&self, change: impl FnOnce(&mut Vec<Feedback>)) {
        let mut notes = self.notes.lock();
        let mut all = notes.all.as_ref().clone();
        change(&mut all);
        all.sort_by_key(|f| f.id);
        if *notes.all != all {
            notes.all = Arc::new(all);
            notes.revision += 1;
            drop(notes);
            self.tell();
        }
    }

    fn keep_one(&self, one: Feedback) {
        self.keep_feedback(|all| {
            all.retain(|f| f.id != one.id);
            all.push(one);
        });
    }
}

/// A server from before has no such address.
fn from_an_old_server(e: anyhow::Error) -> anyhow::Error {
    match e.downcast_ref::<Refused>() {
        Some(r) if r.0.code == Code::NotFound => anyhow!("the server has no feedback yet: it needs an update"),
        _ => e,
    }
}

impl Session {
    pub(crate) fn server(&self) -> Result<Arc<Server>> {
        self.online.server.lock().clone().context("this map is not connected to the server")
    }

    pub fn look_at_feedback(&self) -> Result<()> {
        let answer = self.server()?.feedback().map_err(from_an_old_server)?;
        let new: Vec<Feedback> = answer.feedback.into_iter().filter_map(|f| taken(f, answer.now)).collect();
        self.online.keep_feedback(|all| *all = new);
        Ok(())
    }

    /// Asks for it again when the server says that there is another state of it.
    pub(crate) fn follow_feedback(&self, number: u64) -> Result<()> {
        if self.online.notes.lock().number == number {
            return Ok(());
        }
        self.look_at_feedback()?;
        self.online.notes.lock().number = number;
        Ok(())
    }

    pub fn add_feedback(&self, at: Vec3, text: &str) -> Result<Feedback> {
        let new = NewFeedback { at: at.into(), text: text.into() };
        let made = self.server()?.add_feedback(&new).map_err(from_an_old_server)?;
        let made = taken(made.clone(), made.made).context("the server gave a place that is none")?;
        self.online.keep_one(made.clone());
        Ok(made)
    }

    /// Or opens it again.
    pub fn resolve_feedback(&self, id: u64, resolved: bool, note: Option<&str>) -> Result<()> {
        let wish = ResolveFeedback { resolved, note: note.map(str::to_owned) };
        self.server()?.resolve_feedback(id, &wish)?;
        self.look_at_feedback()
    }

    pub fn delete_feedback(&self, id: u64) -> Result<()> {
        self.server()?.delete_feedback(id)?;
        self.online.keep_feedback(|all| all.retain(|f| f.id != id));
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum State {
    #[default]
    Open,
    Resolved,
    All,
}

/// Which feedback is asked for: all that is set must hold.
#[derive(Default)]
pub struct Query {
    pub ids: Vec<u64>,
    /// None for anywhere; none of them when empty.
    pub tiles: Option<BTreeSet<Place>>,
    /// Middle and metres around it.
    pub near: Option<([f32; 2], f32)>,
    pub polygon: Option<Vec<[f32; 2]>>,
    pub label: Option<labels::Label>,
    pub by: Option<String>,
    pub search: Option<String>,
    pub state: State,
    /// Left at or after this time.
    pub since: Option<u64>,
}

impl Query {
    pub fn matches(&self, f: &Feedback) -> bool {
        /// So far beside a labelled street or spot still counts.
        const BESIDE: f32 = 10.0;
        let [x, y, _] = f.at;
        let has = |text: &str, part: &str| text.to_lowercase().contains(&part.to_lowercase());
        (self.ids.is_empty() || self.ids.contains(&f.id))
            && self.tiles.as_ref().is_none_or(|t| t.contains(&tile_of(f)))
            && self.near.is_none_or(|([a, b], far)| (x - a).hypot(y - b) <= far)
            && self.polygon.as_ref().is_none_or(|p| inside(p, x, y))
            && self.label.as_ref().is_none_or(|l| l.distance(x, y) <= BESIDE)
            && self.by.as_ref().is_none_or(|by| f.by.eq_ignore_ascii_case(by))
            && self.search.as_ref().is_none_or(|s| {
                let answer = f.resolved.as_ref().and_then(|r| r.note.as_ref());
                has(&f.text, s) || answer.is_some_and(|n| has(n, s))
            })
            && match self.state {
                State::Open => f.resolved.is_none(),
                State::Resolved => f.resolved.is_some(),
                State::All => true,
            }
            && self.since.is_none_or(|t| f.made >= t)
    }
}

/// Feedback that shows in a picture, and where its pin head is in it.
pub struct Shown<'a> {
    pub what: &'a Feedback,
    pub x: f32,
    pub y: f32,
    /// Metres from the eye; from above, from the middle of the picture.
    pub far: f32,
}

/// The unresolved feedback that is close enough to be seen by this camera, and in its picture. Nearest first.
pub fn in_view<'a>(all: &'a [Feedback], camera: &Camera, (width, height): (f32, f32)) -> Vec<Shown<'a>> {
    if camera.flat.is_some_and(|size| size > ABOVE) {
        return vec![];
    }
    let mut shown: Vec<Shown> = all
        .iter()
        .filter(|f| f.resolved.is_none())
        .filter_map(|what| {
            let at = Vec3::from(what.at);
            let far = match camera.flat {
                Some(_) => (at - camera.at).truncate().length(),
                None => (at - camera.eye).length(),
            };
            if camera.flat.is_none() && far > NEAR {
                return None;
            }
            let (x, y, _) = camera.project(at + Vec3::Z * HEAD, width, height)?;
            let seen = x >= 0.0 && y >= 0.0 && x <= width && y <= height;
            seen.then_some(Shown { what, x, y, far })
        })
        .collect();
    shown.sort_by(|a, b| a.far.total_cmp(&b.far));
    shown
}

/// A stick with a diamond on it, on the place.
pub fn pin(at: Vec3, lines: &mut Vec<Line>) {
    const WIDE: f32 = 0.6;
    let color = [COLOR[0], COLOR[1], COLOR[2], 1.0];
    let mut line = |a: Vec3, b: Vec3| lines.push(Line { a: a.into(), b: b.into(), color, pixels: 3.0 });
    let head = at + Vec3::Z * HEAD;
    line(at, head - Vec3::Z * WIDE);
    let around = [Vec3::X, Vec3::Y, -Vec3::X, -Vec3::Y].map(|d| head + d * WIDE);
    for (i, p) in around.iter().enumerate() {
        line(*p, around[(i + 1) % 4]);
        line(*p, head + Vec3::Z * WIDE);
        line(*p, head - Vec3::Z * WIDE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::api::Resolved;

    fn left(id: u64, at: [f32; 3], text: &str) -> Feedback {
        Feedback { id, at, text: text.into(), by: "Kim".into(), made: 100, resolved: None }
    }

    #[test]
    fn it_shows_only_from_close() {
        let done = Resolved { by: "sam".into(), at: 1, note: None };
        let all = [
            left(1, [0.0, 50.0, 0.0], "near"),
            left(2, [0.0, 400.0, 0.0], "far"),
            left(3, [0.0, -50.0, 0.0], "behind"),
            Feedback { resolved: Some(done), ..left(4, [0.0, 20.0, 0.0], "done") },
        ];
        let ids = |camera: &Camera| -> Vec<u64> {
            in_view(&all, camera, (1600.0, 900.0)).iter().map(|s| s.what.id).collect()
        };
        let eye = Vec3::new(0.0, 0.0, 2.0);
        assert_eq!(ids(&Camera { eye, at: eye + Vec3::Y, fov: 60.0, flat: None }), [1]);
        assert_eq!(ids(&Camera::above(0.0, 0.0, 0.0, 300.0)), [1, 3]);
        assert!(ids(&Camera::above(0.0, 0.0, 0.0, 2000.0)).is_empty());
    }

    #[test]
    fn a_query_holds_all_that_it_names() {
        let f = left(7, [10.0, 20.0, 0.0], "The Roof is flat");
        let yes = |q: Query| q.matches(&f);
        assert!(yes(Query::default()));
        assert!(yes(Query { near: Some(([10.0, 0.0], 25.0)), search: Some("roof".into()), ..Default::default() }));
        assert!(!yes(Query { near: Some(([10.0, 0.0], 15.0)), ..Default::default() }));
        assert!(yes(Query { polygon: Some(vec![[0.0, 0.0], [20.0, 0.0], [20.0, 40.0], [0.0, 40.0]]), ..Default::default() }));
        assert!(!yes(Query { polygon: Some(vec![[0.0, 0.0], [5.0, 0.0], [5.0, 5.0]]), ..Default::default() }));
        assert!(yes(Query { tiles: Some([tile_of(&f)].into()), by: Some("kim".into()), ids: vec![7], ..Default::default() }));
        assert!(!yes(Query { tiles: Some([].into()), ..Default::default() }));
        assert!(!yes(Query { state: State::Resolved, ..Default::default() }));
        assert!(!yes(Query { since: Some(101), ..Default::default() }));
    }

    #[test]
    fn what_others_wrote_is_cleaned() {
        let mut f = left(1, [0.0; 3], "a\u{1b}[2J\nb");
        f.made = 1000;
        let kept = taken(f.clone(), 1060).unwrap();
        assert_eq!(kept.text, "a [2J\nb");
        assert!(now().abs_diff(kept.made) >= 59 && now().abs_diff(kept.made) <= 61);
        f.at = [f32::NAN, 0.0, 0.0];
        assert!(taken(f, 1060).is_none());
    }
}
