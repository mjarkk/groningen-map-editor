//! The web view for external users: a page where they fill in their token and look around. The map is drawn here and only
//! pictures of it go out, as video while the view moves and a sharp one when it stops, within so much a second of the
//! owner's upload for all who look together. Nothing is sent while nobody moves and nothing changes. The page looks like the window (`ui.rs`): its
//! colours and sizes are those of the dark theme of gpui-component, its icons the same files.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use axum::Router;
use axum::body::Bytes as Body;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Extension, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use glam::Vec3;
use gpui::AssetSource as _;
use gpui_kit_assets::AllAssets;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::labels;
use crate::model::now;
use crate::overlay;
use crate::render::{Camera, Mode, Picture, View, game_runs};
use crate::session::{Remote, Seen, Session};
use crate::ui;
use crate::users;
use crate::video::{Form, Video};

const PAGE: &str = include_str!("web/index.html");
const SCRIPT: &str = include_str!("web/app.js");
const STYLE: &str = include_str!("web/style.css");

/// The page runs its own script and no other, talks to this server only and is shown in no other page.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; \
                      base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Between two pictures, for all who look together: the graphics card has other work.
const GAP: Duration = Duration::from_millis(15);
/// And while the game is played on it.
const GAP_GAME: Duration = Duration::from_millis(100);
/// Bytes a second for all pictures together.
const RATE: u64 = 2_000_000;
/// So many seconds of the rate may go out at once, after a time of less.
const BURST: f64 = 4.0;
/// Video goes on while no more than so many seconds of the rate are owed: the sharp picture of a short stop is large, and
/// paid off while flying on.
const OWED: f64 = 2.0;

/// Pixels of a picture that stays, with quality and effort as WebP.
const STILL: (f64, (f32, i32)) = (1920.0 * 1080.0, (90.0, 2));
/// While the view moves it is video: the bytes a second it takes at least for so many pixels.
const MOVING: [(u64, f64); 4] = [
    (500_000, 1600.0 * 900.0),
    (250_000, 1280.0 * 720.0),
    (120_000, 960.0 * 540.0),
    (0, 640.0 * 360.0),
];
/// Instead of video, for browsers that cannot show it.
const PLAIN: (f64, (f32, i32)) = (640.0 * 360.0, (45.0, 0));
/// And quality and effort of the small pictures of what agents see.
const SEEN: (f32, i32) = (60.0, 2);

/// Pages of one user that may be open for pictures at once, and pages that may be about to say whose they are.
const PAGES: usize = 3;
const STRANGERS: usize = 16;
/// A page that asks for nothing this long is let go; it comes back by itself.
const IDLE: Duration = Duration::from_secs(120);
/// Who no longer takes pictures, or never says who they are.
const PATIENCE: Duration = Duration::from_secs(10);
/// A token that was taken back ends the pictures within this time.
const TRUST: Duration = Duration::from_secs(1);

/// What went out, to hold it to what the owner allows.
struct Meter {
    /// Bytes that may go out now; below zero after a large picture.
    credit: f64,
    filled: Instant,
    drawn: Option<Instant>,
}

impl Meter {
    /// How long until a picture may go out; None when it may now. `owed`: seconds of the rate it may be short of.
    fn wait(&mut self, rate: u64, gap: Duration, at: Instant, owed: f64) -> Option<Duration> {
        let rate = rate.max(1) as f64;
        let since = at.saturating_duration_since(self.filled).as_secs_f64();
        self.credit = (self.credit + since * rate).min(rate * BURST);
        self.filled = at;
        let short = -rate * owed - self.credit;
        let for_bytes = (short >= 0.0).then(|| Duration::from_secs_f64((1.0 + short) / rate));
        let for_card = self
            .drawn
            .and_then(|d| gap.checked_sub(at.saturating_duration_since(d)))
            .filter(|w| !w.is_zero());
        for_bytes.max(for_card)
    }

    fn take(&mut self, bytes: usize) {
        self.credit -= bytes as f64;
    }
}

struct Web {
    session: Arc<Session>,
    /// Pictures are made one at a time, in the order asked.
    turn: Arc<tokio::sync::Mutex<()>>,
    strangers: Semaphore,
    /// The pages that are open for pictures.
    pages: Mutex<Vec<Page>>,
    meter: Mutex<Meter>,
}

struct Page {
    number: u64,
    user: String,
    moved: Option<Instant>,
}

/// Takes the page off the list when it is gone.
struct Open<'a>(&'a Web, u64);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.pages.lock().retain(|p| p.number != self.1);
    }
}

impl Web {
    /// None when that user has enough pages open.
    fn enter(&self, user: &str) -> Option<Open<'_>> {
        let mut pages = self.pages.lock();
        if pages.iter().filter(|p| p.user == user).count() >= PAGES {
            return None;
        }
        let number = pages.iter().map(|p| p.number).max().unwrap_or(0) + 1;
        pages.push(Page {
            number,
            user: user.to_owned(),
            moved: None,
        });
        Some(Open(self, number))
    }

    /// The part of the rate for the video of a page: those that move share it.
    fn share(&self, page: u64) -> u64 {
        let mut pages = self.pages.lock();
        let now = Instant::now();
        if let Some(p) = pages.iter_mut().find(|p| p.number == page) {
            p.moved = Some(now);
        }
        let moves = |p: &&Page| {
            p.moved
                .is_some_and(|m| now.duration_since(m) < Duration::from_secs(3))
        };
        RATE / pages.iter().filter(moves).count().max(1) as u64
    }

    fn json(&self, value: &Value) -> Response {
        let text = value.to_string();
        self.meter.lock().take(text.len());
        let headers = [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ];
        (headers, text).into_response()
    }
}

/// The page itself, which holds nothing of any project and needs no token.
pub fn pages() -> Router {
    fn file(kind: &'static str, content: &'static str) -> Response {
        let headers = [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "no-cache"),
            (header::CONTENT_SECURITY_POLICY, POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ];
        (headers, content).into_response()
    }
    Router::new()
        .route("/", get(async || file("text/html; charset=utf-8", PAGE)))
        .route("/web/app.js", get(async || file("text/javascript", SCRIPT)))
        .route("/web/style.css", get(async || file("text/css", STYLE)))
        .route("/web/icons/{name}", get(icon))
}

/// An icon as the window has it.
async fn icon(Path(name): Path<String>) -> Response {
    let found = AllAssets.load(&format!("icons/{name}")).ok().flatten();
    let Some(found) = found.filter(|_| name.ends_with(".svg")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let headers = [
        (header::CONTENT_TYPE, "image/svg+xml"),
        (header::CACHE_CONTROL, "max-age=604800"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (headers, found.into_owned()).into_response()
}

/// What the page asks with a token, which `with_token` of the MCP server looks at first; and the pictures, where the page
/// sends the token itself: a browser cannot put it in the headers of a WebSocket.
pub fn api(session: Arc<Session>) -> (Router, Router) {
    let web = Arc::new(Web {
        session,
        turn: Default::default(),
        strangers: Semaphore::new(STRANGERS),
        pages: Default::default(),
        meter: Mutex::new(Meter {
            credit: 0.0,
            filled: Instant::now() - Duration::from_secs(60),
            drawn: None,
        }),
    });
    let asked = Router::new()
        .route("/web/state", get(state))
        .route("/web/places", get(places))
        .route("/web/seen", post(seen))
        .layer(DefaultBodyLimit::max(1024))
        .with_state(web.clone());
    let watched = Router::new().route("/web/live", get(live)).with_state(web);
    (asked, watched)
}

/// What went wrong, without where the project lies.
fn in_words(who: &Remote, e: &anyhow::Error) -> String {
    let dir = who.project.display().to_string();
    format!("{e:#}").replace(&dir, "the project")
}

fn refused(who: &Remote, e: anyhow::Error) -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, in_words(who, &e)).into_response()
}

/// Runs what reads the world or the disk away from the network threads, while the project stays the user's.
async fn held<T: Send + 'static>(
    web: Arc<Web>,
    who: Remote,
    work: impl FnOnce(&Web) -> Result<T> + Send + 'static,
) -> Result<T> {
    let done = tokio::task::spawn_blocking(move || {
        let _held = web.session.hold_for(&who)?;
        let _call = web.session.call()?;
        work(&web)
    });
    done.await.map_err(|e| anyhow!("failed: {e}"))?
}

fn camera_json(c: &Camera) -> Value {
    match c.flat {
        Some(size) => json!({"above": [c.at.x, c.at.y, size]}),
        None => json!({"eye": c.eye.to_array(), "at": c.at.to_array()}),
    }
}

async fn state(State(web): State<Arc<Web>>, Extension(who): Extension<Remote>) -> Response {
    let user = who.user.clone();
    let done = held(web, who.clone(), move |web| {
        let world = web.session.world()?;
        let settings = web.session.settings();
        let settings = settings.ok_or_else(|| anyhow!("no project is open"))?;
        let agents: Vec<Value> = web
            .session
            .agents()
            .into_iter()
            .map(|a| {
                let (icon, sign) = ui::sign_of(&a);
                // What the person at the window looks at is not theirs to see.
                let hidden = a.seen.as_ref().is_some_and(|s| s.of_person);
                let seen = a.seen.as_ref().filter(|_| !hidden);
                json!({
                    "name": a.name,
                    "color": a.color.map(|c| (c * 255.0).round() as u8),
                    "purpose": ui::purpose_of(&a),
                    "doing": a.doing,
                    "icon": icon.path().trim_start_matches("icons/"),
                    "sign": sign,
                    "edits": a.edits,
                    "ago": a.last.elapsed().as_secs(),
                    "seen": seen.map(|s| s.number),
                    "view": seen.map(|s| camera_json(&s.camera)),
                    "focus": a.focus.filter(|_| !hidden).map(|f| f.to_array()),
                })
            })
            .collect();
        let (rev, start) = {
            let w = world.read();
            (w.rev, camera_json(&Camera::start(&w)))
        };
        let told = json!({
            "project": settings.name,
            "user": user,
            "rev": rev,
            "start": start,
            "agents": agents,
        });
        Ok(web.json(&told))
    });
    done.await.unwrap_or_else(|e| refused(&who, e))
}

async fn places(State(web): State<Arc<Web>>, Extension(who): Extension<Remote>) -> Response {
    let done = held(web, who.clone(), |web| {
        let world = web.session.world()?;
        let w = world.read();
        let labels: Vec<Value> = labels::read(&w)?
            .iter()
            .map(|l| {
                let (low, high) = l.bounds();
                let size = (high[0] - low[0]).max(high[1] - low[1]);
                json!({"name": l.name, "at": l.middle().to_array(), "size": size})
            })
            .collect();
        let changes: Vec<Value> = w
            .history
            .iter()
            .rev()
            .take(20)
            .map(|c| {
                let ago = now().saturating_sub(c.at);
                json!({"by": &*c.by, "why": &*c.why, "what": c.summary(), "ago": ago})
            })
            .collect();
        Ok(web.json(&json!({"labels": labels, "changes": changes})))
    });
    done.await.unwrap_or_else(|e| refused(&who, e))
}

/// What the page wants to see.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wanted {
    /// Comes back with the picture; every next one is higher.
    id: u32,
    eye: Option<[f32; 3]>,
    at: Option<[f32; 3]>,
    /// Instead: a map view straight down, as [x, y, height of the picture in metres].
    above: Option<[f32; 3]>,
    /// Of the window of the browser; the picture has that shape.
    width: u32,
    height: u32,
    /// Nothing moves: a sharp picture.
    still: bool,
    #[serde(default)]
    roads: bool,
    #[serde(default)]
    labels: bool,
    #[serde(default)]
    agents: bool,
    #[serde(default)]
    edits: bool,
    #[serde(default)]
    collision: bool,
}

impl Wanted {
    fn camera(&self) -> Result<Camera> {
        let near = |p: &[f32; 3]| p.iter().all(|v| v.is_finite() && v.abs() <= 1e6);
        let camera = match (&self.above, &self.eye, &self.at) {
            (Some(a @ [x, y, size]), None, None) if near(a) => {
                Camera::above(*x, *y, 0.0, size.clamp(10.0, 12_000.0))
            }
            (None, Some(eye), Some(at)) if near(eye) && near(at) && eye != at => Camera {
                eye: Vec3::from(*eye),
                at: Vec3::from(*at),
                fov: 60.0,
                flat: None,
            },
            _ => bail!("give `eye` and `at`, or `above`"),
        };
        Ok(camera)
    }

    /// Width and height of the picture, both even: never more than `most` pixels, whatever is asked.
    fn size(&self, most: f64) -> (u32, u32) {
        let asked_w = f64::from(self.width.clamp(160, 4096));
        let asked_h = f64::from(self.height.clamp(120, 4096));
        // Neither side over 2048, without changing the shape.
        let shrink = (most / (asked_w * asked_h)).sqrt();
        let shrink = shrink.min(2048.0 / asked_w.max(asked_h)).min(1.0);
        let side = |v: f64| ((v * shrink) as u32).clamp(64, 2048) & !1;
        (side(asked_w), side(asked_h))
    }
}

/// Draws one picture, and gives the number of the change it shows.
fn picture(
    web: &Web,
    wanted: &Wanted,
    camera: Camera,
    (width, height): (u32, u32),
) -> Result<(Picture, u64)> {
    let world = web.session.world()?;
    let mut view = View {
        camera,
        width,
        height,
        mode: match wanted.collision {
            true => Mode::Collision,
            false => Mode::Game,
        },
        marked: vec![],
        lines: vec![],
        flats: vec![],
        on_top: false,
    };
    let rev = {
        let w = world.read();
        if wanted.roads {
            let (c, r) = overlay::center_of(&camera);
            overlay::roads(&w, c, r, &mut view.lines, &mut view.flats);
        }
        if wanted.agents {
            let mut agents = web.session.agents();
            // Nor the outline of the view one looks through.
            let same = |c: &Camera| {
                c.flat.is_some() == camera.flat.is_some()
                    && c.eye.distance(camera.eye) < 0.05
                    && c.axes().2.dot(camera.axes().2) > 0.9999
            };
            let shown = |s: &Arc<Seen>| !s.of_person && !same(&s.camera);
            agents.retain(|a| a.seen.as_ref().is_none_or(shown));
            overlay::viewpoints(&agents, &mut view.lines);
        }
        if wanted.edits {
            overlay::fresh_edits(&w, &web.session.agents(), 600, &mut view.lines);
        }
        // The page writes the names itself.
        if wanted.labels {
            overlay::labelled(&labels::read(&w)?, &mut view.lines);
            view.on_top = camera.flat.is_some();
        }
        w.rev
    };
    Ok((web.session.renderer.draw(view)?, rev))
}

/// Asks the page to come back later.
fn later(wait: Duration) -> Response {
    let body = json!({"wait_ms": wait.as_millis() as u64}).to_string();
    let kind = [(header::CONTENT_TYPE, "application/json")];
    (StatusCode::TOO_MANY_REQUESTS, kind, body).into_response()
}

/// The first thing a page says.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    token: String,
    /// It can show H.264.
    video: bool,
}

/// Why the server ends it; the page knows these numbers.
const NO_TOKEN: u16 = 4001;
const TOO_MANY: u16 = 4002;

/// Pictures for one page: it says what it wants to see, as often as that changes, and gets the latest of it.
async fn live(State(web): State<Arc<Web>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(async move |mut socket| {
            let (code, reason) = match watch(&web, &mut socket).await {
                Ok(why) => why,
                Err(_) => return,
            };
            let reason = reason.into();
            let end = Message::Close(Some(CloseFrame { code, reason }));
            timeout(PATIENCE, socket.send(end)).await.ok();
        })
}

/// The next text the page sends; an error when it is gone.
async fn heard(socket: &mut WebSocket) -> Result<Utf8Bytes> {
    loop {
        match socket.recv().await {
            Some(Ok(Message::Text(text))) => return Ok(text),
            // The library answers pings itself.
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            _ => bail!("gone"),
        }
    }
}

async fn authenticated(web: &Arc<Web>, token: &str) -> Option<Remote> {
    let (web, token) = (web.clone(), token.to_owned());
    // Reads the disk.
    tokio::task::spawn_blocking(move || web.session.authenticate(&token))
        .await
        .ok()
        .flatten()
}

/// Until the page is gone (an error) or there is a reason to end it.
async fn watch(web: &Arc<Web>, socket: &mut WebSocket) -> Result<(u16, &'static str)> {
    let hello: Hello = {
        let Ok(_stranger) = web.strangers.try_acquire() else {
            return Ok((TOO_MANY, "too many at once"));
        };
        serde_json::from_str(&timeout(PATIENCE, heard(socket)).await??)?
    };
    let Some(mut who) = authenticated(web, &hello.token).await else {
        return Ok((NO_TOKEN, "that token fits no user"));
    };
    let mut trusted = Instant::now();
    let Some(open) = web.enter(&who.user) else {
        return Ok((TOO_MANY, "too many pages are open with this token"));
    };
    let mut video = None;
    loop {
        let Ok(text) = timeout(IDLE, heard(socket)).await else {
            return Ok((1000, "idle"));
        };
        let mut text = text?;
        let mut received = text.len();
        // A sharp picture waits until all before it is paid for.
        let owed = match serde_json::from_str::<Wanted>(&text) {
            Ok(w) if !w.still => OWED,
            _ => 0.0,
        };
        // One picture at a time for all who look, in the order asked.
        let turn = web.turn.clone().lock_owned().await;
        loop {
            let gap = if game_runs() { GAP_GAME } else { GAP };
            let wait = web.meter.lock().wait(RATE, gap, Instant::now(), owed);
            match wait {
                Some(wait) => tokio::time::sleep(wait.min(PATIENCE)).await,
                None => break,
            }
        }
        // What was asked meanwhile replaces it.
        while let Ok(newer) = timeout(Duration::ZERO, heard(socket)).await {
            text = newer?;
            received += text.len();
        }
        let wanted: Wanted = serde_json::from_str(&text)?;
        let id = wanted.id;
        if trusted.elapsed() > TRUST {
            match authenticated(web, &hello.token).await {
                Some(again) => who = again,
                None => return Ok((NO_TOKEN, "that token fits no user any more")),
            }
            trusted = Instant::now();
        }
        let before = video.take();
        let (page, plain) = (open.1, !hello.video);
        let done = held(web.clone(), who.clone(), move |web| {
            // Held to the end here: one who hangs up does not make room for the next while this one is being drawn.
            let _turn = turn;
            web.meter.lock().drawn = Some(Instant::now());
            web.session.asked();
            let share = web.share(page);
            let (out, video) = shown(web, &wanted, before, plain, share)?;
            web.meter.lock().take(out.len());
            Ok((out, video))
        });
        let answer = match done.await {
            Ok((out, after)) => {
                video = after;
                Message::binary(out)
            }
            Err(e) => Message::text(json!({"id": id, "error": in_words(&who, &e)}).to_string()),
        };
        let bytes = users::Bytes {
            sent: match &answer {
                Message::Binary(b) => b.len() as u64,
                Message::Text(t) => t.len() as u64,
                _ => 0,
            },
            received: received as u64,
        };
        web.session.count(&who, bytes);
        timeout(PATIENCE, socket.send(answer)).await??;
    }
}

/// A video, and where its last picture was taken from.
type Going = (Video, Camera);

/// How a picture is sent: kind (0 the start of a video, 1 its next picture, 2 WebP), id, number of the change, picture.
fn message(kind: u8, id: u32, rev: u64, picture: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + picture.len());
    out.push(kind);
    out.extend(id.to_le_bytes());
    out.extend(rev.to_le_bytes());
    out.extend(picture);
    out
}

/// The picture that is wanted, ready to send, and the video for the next one.
fn shown(
    web: &Web,
    wanted: &Wanted,
    video: Option<Going>,
    plain: bool,
    share: u64,
) -> Result<(Vec<u8>, Option<Going>)> {
    let camera = wanted.camera()?;
    if wanted.still || plain {
        let (most, how) = if wanted.still { STILL } else { PLAIN };
        let (p, rev) = picture(web, wanted, camera, wanted.size(most))?;
        let out = crate::mcp::webp(&p.pixels, p.width, p.height, how)?;
        return Ok((message(2, wanted.id, rev, &out), video));
    }
    let form = form(wanted, share);
    let (p, rev) = picture(web, wanted, camera, (form.width, form.height))?;
    let (mut video, last) = match video {
        Some((video, last)) if video.form == form => (video, last),
        _ => (Video::new(form)?, camera),
    };
    let at = video.began.elapsed();
    let (out, whole) = video.add(&p, elsewhere(&last, &camera), at)?;
    let kind = if whole { 0 } else { 1 };
    Ok((message(kind, wanted.id, rev, &out), Some((video, camera))))
}

/// What the video of a page is made for when `share` bytes a second are for it.
fn form(wanted: &Wanted, share: u64) -> Form {
    let most = MOVING.iter().find(|(least, _)| share >= *least);
    let (width, height) = wanted.size(most.map_or(0.0, |m| m.1));
    // The rest is for the sharp pictures and what else the page asks.
    let bytes = (share * 85 / 100).max(10_000);
    Form {
        width,
        height,
        bits_per_s: bytes as u32 * 8,
        per_s: if game_runs() { 10 } else { 60 },
    }
}

/// Nothing of the one picture is likely to be in the other.
fn elsewhere(a: &Camera, b: &Camera) -> bool {
    match (a.flat, b.flat) {
        (Some(a_size), Some(b_size)) => {
            let near = a.at.truncate().distance(b.at.truncate()) < a_size.max(b_size) / 2.0;
            !near || !(0.5..2.0).contains(&(a_size / b_size))
        }
        (None, None) => a.eye.distance(b.eye) > 60.0 || a.axes().2.dot(b.axes().2) < 0.7,
        _ => true,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeenBy {
    agent: String,
    width: u32,
}

/// The latest picture an agent got, small, as the window shows it beside the map.
async fn seen(
    State(web): State<Arc<Web>>,
    Extension(who): Extension<Remote>,
    body: Body,
) -> Response {
    let wanted: SeenBy = match serde_json::from_slice(&body) {
        Ok(w) => w,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let done = held(web, who.clone(), move |web| {
        let agents = web.session.agents();
        let agent = agents.into_iter().find(|a| a.name == wanted.agent);
        let Some(seen) = agent.and_then(|a| a.seen).filter(|s| !s.of_person) else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        let wait = web
            .meter
            .lock()
            .wait(RATE, Duration::ZERO, Instant::now(), 0.0);
        if let Some(wait) = wait {
            return Ok(later(wait));
        }
        let width = wanted.width.clamp(64, 640).min(seen.width);
        let height = (width * seen.height / seen.width.max(1)).clamp(1, width * 2);
        let full = image::RgbaImage::from_raw(seen.width, seen.height, seen.pixels.to_vec());
        let full = full.ok_or_else(|| anyhow!("that picture is damaged"))?;
        // Blue and red are swapped, which does not matter for the size.
        let small = image::imageops::thumbnail(&full, width, height);
        let out = crate::mcp::webp(&small, width, height, SEEN)?;
        web.meter.lock().take(out.len());
        let headers = [
            (header::CONTENT_TYPE, "image/webp"),
            (header::CACHE_CONTROL, "no-store"),
        ];
        Ok((headers, out).into_response())
    });
    done.await.unwrap_or_else(|e| refused(&who, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meter(at: Instant) -> Meter {
        Meter {
            credit: 0.0,
            filled: at - Duration::from_secs(60),
            drawn: None,
        }
    }

    #[test]
    fn pictures_stay_within_the_rate() {
        let start = Instant::now();
        let (mut m, rate) = (meter(start), 400_000);
        let (mut at, mut sent) = (start, 0);
        while at < start + Duration::from_secs(60) {
            if m.wait(rate, GAP, at, 0.0).is_none() {
                m.drawn = Some(at);
                m.take(150_000);
                sent += 150_000;
            }
            at += Duration::from_millis(10);
        }
        let most = rate * 60 + (rate as f64 * BURST) as u64 + 150_000;
        assert!(sent <= most, "{sent}");
        assert!(sent >= rate * 59, "{sent}");
    }

    #[test]
    fn small_pictures_do_not_come_faster_than_the_card_should_draw() {
        let start = Instant::now();
        let mut m = meter(start);
        assert!(m.wait(400_000, GAP, start, 0.0).is_none());
        m.drawn = Some(start);
        m.take(100);
        let soon = start + Duration::from_millis(5);
        assert_eq!(
            m.wait(400_000, GAP, soon, 0.0),
            Some(Duration::from_millis(10))
        );
    }

    #[test]
    fn video_goes_on_after_a_large_picture_but_not_without_end() {
        let start = Instant::now();
        let mut m = meter(start);
        assert!(m.wait(400_000, GAP, start, 0.0).is_none());
        m.take(2_300_000);
        assert!(m.wait(400_000, GAP, start, OWED).is_none());
        assert!(m.wait(400_000, GAP, start, 0.0).is_some());
        m.take(200_000);
        assert!(m.wait(400_000, GAP, start, OWED).is_some());
    }

    fn ask(mut v: Value) -> Wanted {
        v["id"] = json!(1);
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_picture_is_no_larger_than_its_kind_whatever_is_asked() {
        let w = ask(json!({"above": [0, 0, 100], "width": 9000, "height": 9001, "still": true}));
        for most in [STILL.0, PLAIN.0, MOVING[1].1] {
            let (width, height) = w.size(most);
            assert!(f64::from(width * height) <= most, "{width} x {height}");
            assert_eq!((width % 2, height % 2), (0, 0));
        }
        let odd =
            ask(json!({"eye": [0, 0, 1], "at": [0, 0, 1], "width": 1, "height": 1, "still": true}));
        assert!(odd.camera().is_err());
        assert_eq!(odd.size(STILL.0), (160, 120));
    }

    #[test]
    fn video_takes_less_than_its_share_and_is_smaller_when_that_is_little() {
        let w = ask(json!({"above": [0, 0, 100], "width": 1920, "height": 1080, "still": false}));
        let mut last = 0;
        for share in [100_000, 200_000, 400_000, 700_000, 3_000_000] {
            let f = form(&w, share);
            assert!(u64::from(f.bits_per_s) / 8 < share, "{f:?}");
            assert!(f.width >= last, "{f:?}");
            last = f.width;
        }
        assert_eq!(last, 1600);
    }

    #[test]
    fn a_jump_starts_the_video_again_and_flying_does_not() {
        let at = |x: f32, turn: f32| Camera {
            eye: Vec3::new(x, 0.0, 10.0),
            at: Vec3::new(x + turn.cos(), turn.sin(), 10.0),
            fov: 60.0,
            flat: None,
        };
        assert!(!elsewhere(&at(0.0, 0.0), &at(4.0, 0.2)));
        assert!(elsewhere(&at(0.0, 0.0), &at(500.0, 0.0)));
        assert!(elsewhere(&at(0.0, 0.0), &at(0.0, 2.0)));
        let above = |x, size| Camera::above(x, 0.0, 0.0, size);
        assert!(!elsewhere(&above(0.0, 300.0), &above(20.0, 320.0)));
        assert!(elsewhere(&above(0.0, 300.0), &above(900.0, 300.0)));
        assert!(elsewhere(&above(0.0, 300.0), &at(0.0, 0.0)));
    }
}
