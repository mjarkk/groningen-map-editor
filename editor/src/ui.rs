use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use glam::Vec3;
use gpui::{prelude::FluentBuilder as _, *};
use parking_lot::Mutex;

use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Root, Selectable as _, Sizable as _, Theme, ThemeMode, TitleBar,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::Popover,
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit_assets::IconName;

use crate::desktop;
use crate::labels;
use crate::mcp::{self, Served};
use crate::overlay;
use crate::render::{Camera, Mode, Picture, View, game_runs};
use crate::session::{Agent, Eyes, Session};
use crate::update::{self, State};
use shared::grid::Tile;

mod config;
mod download;
mod enter;

/// Often enough to see edits come in, rare enough to cost nothing when nobody works.
pub(crate) const LOOK_FOR_CHANGES: Duration = Duration::from_millis(150);
const WIDEST_IN_MOTION: f32 = 1600.0;
const WIDEST: f32 = 3440.0;
/// The list goes to two columns when it is this many times longer than what fits.
const TWO_COLUMNS_FROM: f32 = 2.5;
const CARD_TEXT: f32 = 50.0;
const CAPTION: f32 = 56.0;
const GAP: f32 = 8.0;
/// How long a message stays over the window, and the speed of flying after it was scrolled.
const NOTICE: Duration = Duration::from_secs(8);
const SPED: Duration = Duration::from_millis(1500);
/// An agent that did something so lately is at work: going back asks first.
const AT_WORK: Duration = Duration::from_secs(120);
pub(crate) const SAVE_KEYS: &str = if cfg!(target_os = "macos") { "⌘S" } else { "Ctrl+S" };

#[cfg(target_os = "macos")]
actions!(groningen_map_editor, [Quit]);

/// macOS ends the process inside `run`, so all that must happen at the end happens here. It also comes by when the program is
/// quit from the Dock or the user logs out, which cannot be refused any more.
#[cfg(target_os = "macos")]
fn fit_into_macos(session: &Arc<Session>, cx: &mut App) {
    let last = session.clone();
    cx.on_app_quit(move |_| {
        if let Err(e) = desktop::end_anyway(&last) {
            desktop::notify(&format!("{e:#}"));
        }
        std::future::ready(())
    })
    .detach();
    let last = session.clone();
    cx.on_action(move |_: &Quit, _| end_beside(&last));
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    cx.set_menus([Menu::new("Groningen Map Editor")
        .items([MenuItem::action("Quit Groningen Map Editor", Quit)])]);
    cx.activate(true);
}

/// The window waits for the picture in progress; `Editor` quits when all is ended.
fn end_beside(session: &Arc<Session>) {
    let session = session.clone();
    std::thread::spawn(move || desktop::end(&session));
}

/// Shown when a newer version is installed than the one that runs.
fn update_button(update: &State) -> Button {
    let label = match update {
        State::Ready(v) => format!("Update available: {v}"),
        _ => "Update available".into(),
    };
    let button = Button::new("restart").small().primary().label(label);
    button.tooltip("It is installed. A click saves and restarts; agents can go on right after")
}

pub(crate) fn quit(session: &Session, cx: &mut App) {
    #[cfg(target_os = "macos")]
    if session.starts_again()
        && let Ok(bundle) = desktop::bundle()
    {
        cx.set_restart_path(bundle);
        return cx.restart();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = session;
    cx.quit()
}

/// Opens the map, after signing in when that is needed, and shows it until the last window is closed.
pub fn run(session: Arc<Session>) {
    gpui_platform::application()
        .with_assets(gpui_kit_assets::AllAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            #[cfg(target_os = "macos")]
            fit_into_macos(&session, cx);
            // One window takes the place of the other: the new one is there before the old one goes.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let window = enter::open(session, false, cx);
            cx.spawn(async move |cx| {
                if let Err(e) = window.await {
                    eprintln!("cannot open a window: {e:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}

pub(crate) fn window_options(
    wanted: Size<Pixels>,
    smallest: Size<Pixels>,
    cx: &App,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, wanted, cx))),
        window_min_size: Some(smallest),
        titlebar: Some(TitleBar::title_bar_options()),
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some(desktop::APP_ID.into()),
        ..Default::default()
    }
}

/// Of every window of the program: closing it ends the program.
pub(crate) fn set_up(session: &Arc<Session>, window: &mut Window, cx: &mut App) {
    window.set_window_title("Groningen Map Editor");
    let last = session.clone();
    window.on_window_should_close(cx, move |_, _| {
        end_beside(&last);
        false
    });
}

/// The window of the open map.
pub(crate) fn open_editor(
    session: Arc<Session>,
    served: Served,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Root>>> {
    let options = window_options(size(px(1600.), px(950.)), size(px(800.), px(500.)), cx);
    cx.open_window(options, move |window, cx| {
        set_up(&session, window, cx);
        let view = cx.new(|cx| Editor::new(session, served, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    })
}

/// Everything a picture depends on; the same key means the same picture.
#[derive(Clone, PartialEq)]
struct Key {
    camera: Camera,
    width: u32,
    height: u32,
    world: Option<PathBuf>,
    rev: u64,
    agents: Vec<(String, u64, u64)>,
    show: [bool; 5],
    /// `Online::news` while the tiles are shown.
    tiles: u64,
    /// Corners drawn so far, and whether they are closed.
    outline: (usize, bool),
    mode: Mode,
}

struct Label {
    text: String,
    color: [f32; 3],
    x: f32,
    y: f32,
    outside: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Watching {
    Agents,
    Map,
    Config,
}

/// What the program last had to say, over the window until it was read or is old.
struct Notice {
    text: String,
    since: Instant,
    gone: bool,
}

/// What the views without a map change by: the world, each agent's picture, rest and edits, and the tiles.
type News = (u64, Vec<(String, u64, u64, u64)>, u64);

/// What an agent of somebody else sees, drawn on this computer.
struct Sees {
    /// From where, and which version of the tile there.
    of: (Camera, u32),
    number: u64,
    picture: Option<image::RgbaImage>,
}

struct Editor {
    session: Arc<Session>,
    /// Where agents on this computer connect to.
    address: String,
    /// Stopped when the map is left.
    served: Arc<Mutex<Option<Served>>>,
    /// The project the fields below are about.
    of: Option<PathBuf>,
    focus: FocusHandle,
    camera: Camera,
    speed: f32,
    keys: HashSet<String>,
    last_step: Option<Instant>,
    drag: Option<Point<Pixels>>,
    moved: Instant,
    /// Place and size of the picture in the window, and pixels per unit.
    area: (Bounds<Pixels>, f32),
    frame: Option<Arc<RenderImage>>,
    drawn: Option<Key>,
    waiting: bool,
    problem: Option<SharedString>,
    roads: bool,
    viewpoints: bool,
    edits: bool,
    labelled: bool,
    /// The borders of the tiles are drawn.
    bordered: bool,
    /// Corners of an area that is being drawn.
    outline: Option<Vec<[f32; 3]>>,
    /// The outline is closed and waits for its name.
    naming: bool,
    /// Where that name is typed.
    area_input: Entity<InputState>,
    /// Where the button went down, to tell a click from a drag.
    pressed: Option<Point<Pixels>>,
    mode: Mode,
    follow: Option<String>,
    /// Per agent: number of its picture, width it was made for, picture.
    thumbs: HashMap<String, (u64, u32, Arc<RenderImage>)>,
    others_see: HashMap<String, Sees>,
    /// When such a picture was last asked for, and whether it is still to come.
    asked_other: Option<(Instant, bool)>,
    list_height: f32,
    /// Size of the agents view, and pixels per unit.
    grid: (Size<Pixels>, f32),
    watching: Watching,
    section: config::Section,
    /// The agent last flown to: another click on it follows it.
    flown: Option<String>,
    notice: Notice,
    /// When the speed of flying was last changed.
    sped: Option<Instant>,
    news: News,
    copied: bool,
    /// More is shown about the download that goes on.
    download_open: bool,
    /// As last drawn, to notice that one ended.
    downloading: bool,
    outdated: bool,
    update: State,
    _tick: Task<()>,
    _enter: Subscription,
}

fn image_of(width: u32, height: u32, pixels: Vec<u8>) -> Option<Arc<RenderImage>> {
    // GPUI wants blue first as well, whatever the type says.
    let buffer = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

fn rgb_of(c: [f32; 3]) -> Rgba {
    Rgba {
        r: c[0],
        g: c[1],
        b: c[2],
        a: 1.0,
    }
}

fn dot(color: [f32; 3]) -> Div {
    div().size_3().flex_none().rounded_full().bg(rgb_of(color))
}

pub(crate) fn purpose_of(a: &Agent) -> String {
    a.purpose.clone().unwrap_or("nothing changed yet".into())
}

/// Icon and explanation of what an agent did last.
pub(crate) fn sign_of(a: &Agent) -> (IconName, String) {
    let sign = |icon, text: &str| (icon, text.to_owned());
    match a.doing.as_str() {
        "looking" => sign(IconName::Eye, "Looking"),
        "searching" => sign(IconName::Search, "Searching objects"),
        "searching models" => sign(IconName::Boxes, "Searching models"),
        "materials" => sign(IconName::Palette, "Working on materials"),
        "measuring" => sign(IconName::MousePointerClick, "Picking a point"),
        "measuring heights" => sign(IconName::Ruler, "Measuring heights"),
        "checking" => sign(IconName::ListChecks, "Checking for faults"),
        "reading history" => sign(IconName::ScrollText, "Reading the history"),
        "exporting" => sign(IconName::Upload, "Exporting"),
        "project" => sign(IconName::FolderOpen, "Working on the project"),
        d if d.starts_with("undid") => sign(IconName::Undo2, "Undoing a change"),
        _ if a.purpose.as_ref() == Some(&a.doing) => sign(IconName::Pencil, "Editing"),
        d => sign(IconName::Pencil, d),
    }
}

/// When an agent last did something: `now`, `40 s`, `3 min`. Pictures and marks move on every ten seconds, and so does this.
fn ago(a: &Agent) -> String {
    match a.last.elapsed().as_secs() {
        0..10 => "now".into(),
        s @ 10..60 => format!("{s} s"),
        s => format!("{} min", s / 60),
    }
}

fn totals(a: &Agent) -> String {
    if a.looks + a.edits == 0 {
        return "has not looked or changed anything here".into();
    }
    format!("{} looks and {} edits in total", a.looks, a.edits)
}

fn counts(a: &Agent) -> Div {
    let count = |icon, n: usize| {
        h_flex()
            .gap_1()
            .child(Icon::new(icon).xsmall())
            .child(n.to_string())
    };
    h_flex()
        .flex_none()
        .gap_2()
        // Of agents of other people the numbers are not known.
        .when(a.looks + a.edits > 0, |d| {
            d.child(count(IconName::Eye, a.looks))
                .child(count(IconName::SquarePen, a.edits))
        })
}

fn activity(id: (&'static str, usize), a: &Agent, muted: Hsla) -> impl IntoElement + use<> {
    let (icon, text) = sign_of(a);
    let tip = totals(a);
    h_flex()
        .id(id)
        .flex_none()
        .gap_1()
        .text_xs()
        .text_color(muted)
        .child(Icon::new(icon).xsmall())
        .child(
            div()
                .max_w(px(180.))
                .truncate()
                .child(format!("{text} · {}", ago(a))),
        )
        .child(div().w_1())
        .child(counts(a))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// Choices side by side, of which one is chosen.
fn segmented<V: Copy + PartialEq + 'static>(
    id: &'static str,
    choices: &[(V, SharedString)],
    chosen: V,
    cx: &mut Context<Editor>,
    pick: fn(&mut Editor, V, &mut Context<Editor>),
) -> Div {
    let back = cx.theme().background;
    let choices = choices
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, (value, label))| {
            Button::new((id, i))
                .ghost()
                .small()
                .selected(value == chosen)
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    pick(this, value, cx)
                }))
        });
    let choices: Vec<_> = choices.collect();
    h_flex()
        .flex_none()
        .gap(px(2.))
        .p(px(2.))
        .rounded_lg()
        .bg(back)
        .children(choices)
}

/// Width and height of a tile, so that `n` of them fill `w` by `h` with the largest pictures.
/// Pictures stay between 4:3 and 2:1: agents mostly send 16:9, and more would be cut off.
fn tiles(n: usize, w: f32, h: f32) -> (f32, f32) {
    let n = n.max(1);
    let room = |columns: usize| {
        let (rows, columns) = (n.div_ceil(columns) as f32, columns as f32);
        (
            ((w - GAP * (columns + 1.0)) / columns).max(0.0),
            ((h - GAP * (rows + 1.0)) / rows - CAPTION).max(0.0),
        )
    };
    let seen = |(wide, high): (f32, f32)| high.min(wide * 9.0 / 16.0);
    let (wide, high) = (1..=n)
        .map(room)
        .max_by(|a, b| seen(*a).total_cmp(&seen(*b)))
        .unwrap_or_default();
    // Below this nothing can be seen any more; the view scrolls instead.
    if seen((wide, high)) < 135.0 {
        return (240.0, 135.0 + CAPTION);
    }
    let high = high.min(wide * 0.75);
    (wide.min(high * 2.0).floor(), (high + CAPTION).floor())
}

#[cfg(test)]
mod tests {
    use super::{CAPTION, GAP, tiles};

    #[test]
    fn tiles_fill_the_view_without_running_over() {
        for n in 1..=24 {
            let (w, h) = (1600.0, 900.0);
            let (tw, th) = tiles(n, w, h);
            let columns = ((w - GAP) / (tw + GAP)).floor() as usize;
            let rows = n.div_ceil(columns) as f32;
            assert!(
                rows * (th + GAP) + GAP <= h + 1.0 && th > CAPTION,
                "{n}: {tw} x {th}"
            );
        }
        assert_eq!(tiles(500, 1600.0, 900.0).0, 240.0);
        assert!(tiles(0, 0.0, 0.0).0 > 0.0);
    }
}

impl Editor {
    fn new(
        session: Arc<Session>,
        served: Served,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let area_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name of the area"));
        let named = cx.subscribe_in(
            &area_input,
            window,
            |this, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.save_area(window, cx);
                }
            },
        );
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_FOR_CHANGES).await;
                let ended = this.update(cx, |this, cx| {
                    if this.session.ended() {
                        quit(&this.session, cx);
                        return true;
                    }
                    let update = update::state();
                    // The installed program can also be replaced by `--install`.
                    let ready = matches!(update, State::Ready(_));
                    let outdated = this.outdated || ready || desktop::replaced();
                    if this.update != update || this.outdated != outdated {
                        (this.update, this.outdated) = (update, outdated);
                        cx.notify();
                    }
                    this.see_others(cx);
                    let changed = if this.map_shown() {
                        this.key().is_some_and(|k| this.wants(&k))
                    } else {
                        let news = this.news();
                        let changed = news != this.news;
                        this.news = news;
                        changed
                    };
                    let slowed = this.sped.is_some_and(|t| t.elapsed() > SPED);
                    if slowed {
                        this.sped = None;
                    }
                    if changed
                        || slowed
                        || this.busy()
                        || this.downloading
                        || this.session.online.download().is_some()
                        || this.says() != this.notice.text
                        || this.stale()
                    {
                        cx.notify();
                    }
                    false
                });
                if ended.unwrap_or(true) {
                    return;
                }
            }
        });
        let mut me = Self {
            session,
            address: served.address.clone(),
            served: Arc::new(Mutex::new(Some(served))),
            of: None,
            focus,
            camera: Camera {
                eye: Vec3::new(0., -200., 120.),
                at: Vec3::ZERO,
                fov: 60.,
                flat: None,
            },
            speed: 30.0,
            keys: HashSet::new(),
            last_step: None,
            drag: None,
            moved: Instant::now(),
            area: (Bounds::default(), 1.0),
            frame: None,
            drawn: None,
            waiting: false,
            problem: None,
            roads: false,
            viewpoints: true,
            edits: true,
            labelled: false,
            bordered: true,
            outline: None,
            naming: false,
            area_input,
            pressed: None,
            mode: Mode::Game,
            follow: None,
            thumbs: HashMap::new(),
            others_see: HashMap::new(),
            asked_other: None,
            list_height: 0.0,
            grid: Default::default(),
            watching: Watching::Agents,
            section: Default::default(),
            flown: None,
            notice: Notice {
                text: String::new(),
                since: Instant::now(),
                gone: true,
            },
            sped: None,
            news: Default::default(),
            copied: false,
            download_open: false,
            downloading: false,
            outdated: false,
            update: State::default(),
            _tick: tick,
            _enter: named,
        };
        me.go_to_start();
        me
    }

    fn busy(&self) -> bool {
        self.session.busy.load(Ordering::Acquire)
    }

    /// Runs slow work beside the window; its outcome shows in the status line.
    fn work(
        &self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Session) -> anyhow::Result<()> + Send + 'static,
    ) {
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let done = cx.background_spawn(async move {
                let r = job(&session);
                if let Err(e) = &r {
                    session.say(format!("Failed: {e:#}"));
                }
            });
            done.await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
        cx.notify();
    }

    /// An agent may have opened another map.
    fn follow_project(&mut self) {
        let dir = self.session.dir();
        if dir.is_none() || dir == self.of {
            return;
        }
        self.of = dir;
        (self.outline, self.naming, self.flown) = (None, false, None);
    }

    /// Closes the map to sign in as somebody else.
    fn sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.session.agents();
        if !agents.iter().any(|a| a.last.elapsed() < AT_WORK) {
            return self.leave(window, cx);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Agents are at work",
            Some("This stops the MCP server."),
            &["Stay", "Close the map"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                this.update_in(cx, |this, window, cx| this.leave(window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Goes back to the window that asks who you are.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (session, served) = (self.session.clone(), self.served.clone());
        let here = window.window_handle();
        cx.spawn(async move |_, cx| {
            let leaving = session.clone();
            let left =
                cx.background_spawn(
                    async move { leaving.leave(move || drop(served.lock().take())) },
                );
            let done = match left.await {
                Ok(()) => {
                    let enter = cx.update(|cx| enter::open(session.clone(), true, cx));
                    enter.await.map(|_| ())
                }
                Err(e) => Err(e),
            };
            match done {
                Ok(()) => {
                    here.update(cx, |_, window, _| window.remove_window()).ok();
                }
                Err(e) => session.say(format!("Failed: {e:#}")),
            }
        })
        .detach();
    }

    fn go_to_start(&mut self) {
        let Ok(world) = self.session.world() else {
            return;
        };
        self.camera = Camera::start(&world.read());
        self.follow = None;
    }

    fn pick_new(
        &mut self,
        name: String,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    ) {
        let start = crate::library::home().unwrap_or_default();
        let answer = cx.prompt_for_new_path(&start, Some(&name));
        cx.spawn(async move |this, cx| {
            let picked = answer.await;
            this.update(cx, |this, cx| match picked {
                Ok(Ok(Some(path))) => then(this, path, cx),
                Ok(Err(e)) => this
                    .session
                    .say(format!("Cannot show the file window: {e:#}")),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn moving(&self) -> bool {
        self.drag.is_some()
            || !self.keys.is_empty()
            || self.moved.elapsed() < Duration::from_millis(200)
    }

    fn key(&self) -> Option<Key> {
        let dir = self.session.dir()?;
        // An edit in progress holds the world for a moment; the next tick tries again.
        let rev = self.session.world().ok()?.try_read()?.rev;
        let (bounds, scale) = self.area;
        let (w, h) = (
            f32::from(bounds.size.width) * scale,
            f32::from(bounds.size.height) * scale,
        );
        if w < 16.0 || h < 16.0 {
            return None;
        }
        let shrink = (if self.moving() {
            WIDEST_IN_MOTION
        } else {
            WIDEST
        } / w)
            .min(1.0);
        let agents = self.session.everyone();
        Some(Key {
            camera: self.camera,
            width: (w * shrink) as u32,
            height: (h * shrink) as u32,
            world: Some(dir),
            rev,
            // Marks fade slowly: a new picture every ten seconds is enough for that.
            agents: agents
                .iter()
                .map(|a| {
                    (
                        a.name.clone(),
                        a.seen.as_ref().map_or(0, |s| s.number + 1),
                        a.last.elapsed().as_secs() / 10,
                    )
                })
                .collect(),
            show: [
                self.roads,
                self.viewpoints,
                self.edits,
                self.labelled,
                self.bordered,
            ],
            tiles: if self.bordered { self.session.online.news() } else { 0 },
            outline: (self.outline.as_ref().map_or(0, Vec::len), self.naming),
            mode: self.mode,
        })
    }

    /// Beside the running game only what the person does themselves gives a new picture, not the work of the agents.
    fn wants(&self, key: &Key) -> bool {
        let Some(drawn) = &self.drawn else {
            return true;
        };
        let by_person = |k: &Key| (k.camera, k.width, k.height, k.show, k.outline, k.mode);
        match by_person(drawn) == by_person(key) && drawn.world == key.world {
            true => drawn != key && !game_runs(),
            false => true,
        }
    }

    fn request_picture(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key().filter(|k| !self.waiting && self.wants(k)) else {
            return;
        };
        let Ok(world) = self.session.world() else {
            return;
        };
        let mut view = View {
            camera: key.camera,
            width: key.width,
            height: key.height,
            mode: key.mode,
            marked: vec![],
            lines: vec![],
            flats: vec![],
            on_top: false,
        };
        {
            let w = world.read();
            let agents = self.session.everyone();
            if self.roads {
                let (c, r) = overlay::center_of(&key.camera);
                overlay::roads(&w, c, r.max(500.0), &mut view.lines, &mut view.flats);
            }
            if self.edits {
                overlay::fresh_edits(&w, &agents, 300, &mut view.lines);
            }
            if self.viewpoints {
                overlay::viewpoints(&self.elsewhere(&agents), &mut view.lines);
            }
            if self.labelled {
                let all = labels::read(&w).unwrap_or_default();
                overlay::labelled(&all, &mut view.lines);
                // Lines are all on top or none: from above, roofs would hide the outlines.
                view.on_top = key.camera.flat.is_some();
            }
            if self.bordered {
                overlay::tiles(&self.session.online.overview(), &key.camera, &mut view.lines);
                view.on_top |= key.camera.flat.is_some();
            }
            if let Some(corners) = &self.outline {
                overlay::drawing(corners, self.naming, &mut view.lines);
                view.on_top = true;
            }
        }
        self.waiting = true;
        self.drawn = Some(key);
        let (tx, rx) = futures::channel::oneshot::channel();
        self.session.renderer.request(view, true, move |p| {
            tx.send(p).ok();
        });
        cx.spawn(async move |this, cx| {
            let picture = rx.await;
            this.update(cx, |this, cx| {
                this.waiting = false;
                match picture {
                    Ok(Ok(Picture {
                        width,
                        height,
                        pixels,
                        ..
                    })) => {
                        this.problem = None;
                        let old =
                            std::mem::replace(&mut this.frame, image_of(width, height, pixels));
                        if let Some(old) = old {
                            cx.drop_image(old, None);
                        }
                    }
                    Ok(Err(e)) => this.problem = Some(format!("{e:#}").into()),
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn watch(&mut self, to: Watching, cx: &mut Context<Self>) {
        (self.watching, self.copied) = (to, false);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.work(cx, |s| s.save().map(|_| ()));
    }

    fn news(&self) -> News {
        let rev = self.session.world().ok();
        let rev = rev.and_then(|w| w.try_read().map(|w| w.rev));
        let agents = self.session.everyone();
        let agents = agents.into_iter().map(|a| {
            let seen = a.seen.as_ref().map_or(0, |s| s.number + 1);
            let rest = a.last.elapsed().as_secs() / 10;
            (a.name, seen, rest, a.edits as u64)
        });
        (rev.unwrap_or(self.news.0), agents.collect(), self.session.online.news())
    }

    /// A fault of the picture comes before what the project last said.
    fn says(&self) -> String {
        let fault = self.session.renderer.fault().map(|f| f.to_string());
        let fault = fault.or_else(|| self.problem.as_ref().map(ToString::to_string));
        match fault {
            Some(fault) if self.session.dir().is_some() => fault,
            _ => self.session.status(),
        }
    }

    /// Whether what is over the window can go. What went wrong stays until it is dismissed.
    fn stale(&self) -> bool {
        !self.notice.gone
            // A download has a place of its own.
            && (!self.busy() || self.downloading)
            && self.notice.since.elapsed() > NOTICE
            && self.problem.is_none()
            && self.session.renderer.fault().is_none()
            && !self.notice.text.to_lowercase().contains("failed")
    }

    fn hear(&mut self) {
        let says = self.says();
        if says != self.notice.text {
            self.notice = Notice {
                gone: says.is_empty(),
                text: says,
                since: Instant::now(),
            };
        } else if self.stale() {
            self.notice.gone = true;
        }
    }

    fn map_shown(&self) -> bool {
        self.watching == Watching::Map
    }

    fn tell_view(&self) {
        let size = self.area.0.size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let drawn = w >= 16.0 && h >= 16.0;
        *self.session.person.lock() = self.session.dir().map(|_| Eyes {
            camera: self.camera,
            aspect: if drawn { w / h } else { 16.0 / 9.0 },
            on_map: self.map_shown(),
            mode: self.mode,
            roads: self.roads,
        });
    }

    /// Agents with a viewpoint of their own; one that looks through this window has none to show.
    fn elsewhere(&self, agents: &[Agent]) -> Vec<Agent> {
        let same = |a: &Agent| a.seen.as_ref().is_some_and(|s| s.camera == self.camera);
        agents.iter().filter(|a| !same(a)).cloned().collect()
    }

    fn follow_agent(&mut self) {
        let Some(name) = self.follow.clone() else {
            return;
        };
        if let Some(seen) = self.session.agent(&name).and_then(|a| a.seen) {
            self.camera = seen.camera;
        }
    }

    fn step(&mut self, window: &mut Window) {
        let time = self
            .last_step
            .replace(Instant::now())
            .map_or(0.0, |t| t.elapsed().as_secs_f32().min(0.1));
        if self.keys.is_empty() {
            self.last_step = None;
            return;
        }
        let held = |k: &str| self.keys.contains(k) as i32 as f32;
        let (right, up, forward) = self.camera.axes();
        let fast = if window.modifiers().shift { 4.0 } else { 1.0 };
        let shift = match self.camera.flat {
            Some(size) => {
                (right * (held("d") - held("a")) + up * (held("w") - held("s"))) * size * 0.6
            }
            None => {
                (forward * (held("w") - held("s"))
                    + right * (held("d") - held("a"))
                    + Vec3::Z * (held("e") - held("q")))
                    * self.speed
            }
        };
        self.shift(shift * time * fast);
        window.request_animation_frame();
    }

    fn shift(&mut self, by: Vec3) {
        self.camera.eye += by;
        self.camera.at += by;
        self.moved = Instant::now();
        (self.follow, self.flown) = (None, None);
    }

    fn dragged(&mut self, to: Point<Pixels>) {
        let Some(from) = self.drag.replace(to) else {
            return;
        };
        let (dx, dy) = (f32::from(to.x - from.x), f32::from(to.y - from.y));
        let height = f32::from(self.area.0.size.height).max(1.0);
        let (right, up, forward) = self.camera.axes();
        if let Some(size) = self.camera.flat {
            self.shift((up * dy - right * dx) * size / height);
            return;
        }
        let yaw = forward.y.atan2(forward.x) - dx * 0.0035;
        let pitch = (forward.z.clamp(-1.0, 1.0).asin() - dy * 0.0035).clamp(-1.54, 1.54);
        let (sin, cos) = yaw.sin_cos();
        self.camera.at =
            self.camera.eye + Vec3::new(cos * pitch.cos(), sin * pitch.cos(), pitch.sin()) * 10.0;
        self.moved = Instant::now();
        (self.follow, self.flown) = (None, None);
    }

    fn scrolled(&mut self, by: f32) {
        match &mut self.camera.flat {
            Some(size) => *size = (*size * (1.0 - by * 0.002)).clamp(10.0, 12_000.0),
            None => {
                self.speed = (self.speed * (1.0 + by * 0.004)).clamp(1.0, 1000.0);
                self.sped = Some(Instant::now());
            }
        }
        self.moved = Instant::now();
    }

    fn toggle_map(&mut self) {
        let c = &self.camera;
        self.camera = match c.flat {
            Some(_) => Camera {
                eye: c.at + Vec3::new(0., -80., 60.),
                at: c.at,
                fov: 60.,
                flat: None,
            },
            None => Camera::above(c.eye.x, c.eye.y, 0.0, 700.0),
        };
        (self.follow, self.flown) = (None, None);
    }

    /// Where a corner of the outline shows in the picture, in units of the window from its corner.
    fn on_screen(&self, p: [f32; 3]) -> Option<(f32, f32)> {
        let size = self.area.0.size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let (x, y, _) = self.camera.project(p.into(), w, h)?;
        (x >= 0.0 && y >= 0.0 && x <= w && y <= h).then_some((x, y))
    }

    /// A click while drawing: another corner, or back on the first one, which closes the outline.
    fn corner(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(corners) = self.outline.as_ref().filter(|_| !self.naming) else {
            return;
        };
        let bounds = self.area.0;
        let (x, y) = (
            f32::from(at.x - bounds.origin.x),
            f32::from(at.y - bounds.origin.y),
        );
        let first = corners.first().and_then(|p| self.on_screen(*p));
        if corners.len() >= 3 && first.is_some_and(|(a, b)| (x - a).hypot(y - b) < 12.0) {
            return self.close_outline(window, cx);
        }
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let (from, dir) = self.camera.ray(x, y, w, h);
        let Ok(world) = self.session.world() else {
            return;
        };
        // The sky has no place on the map.
        let Some(hit) = mcp::first_hit(&world.read(), from, dir) else {
            return;
        };
        if let Some(corners) = &mut self.outline {
            corners.push(hit.pos.into());
        }
        cx.notify();
    }

    fn close_outline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming || self.outline.as_ref().is_none_or(|c| c.len() < 3) {
            return;
        }
        self.naming = true;
        self.keys.clear();
        self.area_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn stop_drawing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.outline, self.naming) = (None, false);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Makes the label; an area that has this name already is drawn anew.
    fn save_area(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.area_input.read(cx).value().trim().to_owned();
        let Some(corners) = self.outline.as_ref().filter(|_| self.naming) else {
            return;
        };
        let Ok(world) = self.session.world() else {
            return;
        };
        let area = labels::Set {
            name,
            // Without heights: the outline lies on the ground, also where a roof was clicked.
            area: Some(corners.iter().map(|p| vec![p[0], p[1]]).collect()),
            ..Default::default()
        };
        match labels::change(&world, "person", &[area], &[]) {
            Ok(_) => self.stop_drawing(window, cx),
            Err(e) => {
                self.session.say(format!("Failed: {e:#}"));
                cx.notify();
            }
        }
    }

    fn fly_to(&mut self, agent: &Agent) {
        self.follow = None;
        match (&agent.seen, agent.focus) {
            (_, Some(f)) if self.camera.flat.is_some() => {
                self.shift(Vec3::new(f.x, f.y, 0.0) - self.camera.at)
            }
            (Some(s), _) if s.camera.flat.is_none() => {
                // A little behind, so that the outline of its view is in sight.
                let back = s.camera.axes().2 * 9.0;
                self.camera = Camera {
                    eye: s.camera.eye - back + Vec3::Z * 3.0,
                    fov: 60.0,
                    ..s.camera
                };
            }
            (Some(s), _) => self.camera = s.camera,
            (None, Some(f)) => {
                self.camera = Camera {
                    eye: f + Vec3::new(-20., -30., 22.),
                    at: f,
                    fov: 60.,
                    flat: None,
                };
            }
            _ => {}
        }
    }

    /// A click on an agent: fly to it, a second one to see what it sees from then on, a third to stop.
    fn visit(&mut self, agent: &Agent) {
        if self.follow.as_ref() == Some(&agent.name) {
            (self.follow, self.flown) = (None, None);
        } else if self.flown.as_ref() == Some(&agent.name) {
            self.follow = Some(agent.name.clone());
        } else {
            self.fly_to(agent);
            self.flown = Some(agent.name.clone());
        }
    }

    /// Names of streets, areas and spots over the picture.
    fn place_names(&self, w: f32, h: f32) -> Vec<Label> {
        let Some(world) = self.session.world().ok().filter(|_| self.labelled) else {
            return vec![];
        };
        let all = labels::read(&world.read()).unwrap_or_default();
        overlay::names(&all, &self.camera, (w, h), 60)
            .into_iter()
            .map(|(text, x, y)| Label {
                x: (x - text.chars().count() as f32 * 3.5 - 8.0).max(0.0),
                y: (y - 9.0).max(0.0),
                text,
                color: overlay::LABEL,
                outside: false,
            })
            .collect()
    }

    fn labels(&self) -> Vec<Label> {
        let size = self.area.0.size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let mut all = self.place_names(w, h);
        if self.bordered {
            let online = &self.session.online;
            let coming = online.download().map_or(vec![], |d| d.tiles);
            let tiles = overlay::tile_names(&online.overview(), &coming, &self.camera, (w, h));
            all.extend(tiles.into_iter().map(|(text, color, x, y)| Label {
                x,
                y,
                text,
                color,
                outside: false,
            }));
        }
        if !self.viewpoints {
            return all;
        }
        let agents = self
            .elsewhere(&self.session.everyone())
            .into_iter()
            .filter_map(|a| {
                let place = match &a.seen {
                    Some(s) if s.camera.flat.is_none() => s.camera.eye,
                    _ => a.focus?,
                };
                let (right, up, forward) = self.camera.axes();
                let (x, y) = match self.camera.project(place, w, h) {
                    Some((x, y, _)) => (x, y),
                    None => {
                        // Behind you: show it at the edge on the side to turn to.
                        let d = place
                            - self.camera.eye
                            - forward * (place - self.camera.eye).dot(forward);
                        (w / 2.0 + d.dot(right) * 1e4, h / 2.0 - d.dot(up) * 1e4)
                    }
                };
                let inside = (4.0..w - 4.0).contains(&x) && (4.0..h - 4.0).contains(&y);
                Some(Label {
                    text: format!("{}: {}", a.name, a.purpose.as_ref().unwrap_or(&a.doing)),
                    color: a.color,
                    x: x.clamp(8.0, (w - 180.0).max(8.0)),
                    y: (y - 30.0).clamp(8.0, (h - 34.0).max(8.0)),
                    outside: !inside,
                })
            });
        all.extend(agents);
        all
    }

    fn thumbnail(
        &mut self,
        a: &Agent,
        width: u32,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let theirs = self.others_see.get(&a.name);
        let (number, full) = match a.seen.as_ref().filter(|s| !s.pixels.is_empty()) {
            Some(seen) => (seen.number, seen.width),
            None => (theirs?.number, theirs?.picture.as_ref()?.width()),
        };
        let width = width.min(full);
        if let Some((n, w, image)) = self.thumbs.get(&a.name)
            && (*n, *w) == (number, width)
        {
            return Some(image.clone());
        }
        let full = match a.seen.as_ref().filter(|s| !s.pixels.is_empty()) {
            Some(seen) => image::RgbaImage::from_raw(seen.width, seen.height, seen.pixels.to_vec())?,
            None => theirs?.picture.clone()?,
        };
        let height = (width * full.height() / full.width().max(1)).clamp(1, width * 2);
        let small = if width == full.width() {
            full
        } else {
            image::imageops::thumbnail(&full, width, height)
        };
        let made = image_of(small.width(), small.height(), small.into_raw())?;
        if let Some((_, _, old)) = self
            .thumbs
            .insert(a.name.clone(), (number, width, made.clone()))
        {
            cx.drop_image(old, None);
        }
        Some(made)
    }

    fn overview(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let me = cx.entity();
        let agents = self.session.everyone();
        let (size, scale) = self.grid;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let (tile_w, tile_h) = tiles(agents.len(), w, h);
        let sharp = ((tile_w * scale / 320.0).ceil() as u32).clamp(1, 8) * 320;
        let agents: Vec<_> = agents
            .into_iter()
            .map(|a| {
                let picture = self.thumbnail(&a, sharp, cx);
                (a, picture)
            })
            .collect();
        let theme = cx.theme();
        let (muted, border, card) = (theme.muted_foreground, theme.border, theme.group_box);
        let empty = agents.is_empty();
        let tiles_here = self.session.online.overview();
        // Where they fit, the tiles stand in the middle.
        let columns = ((w - GAP) / (tile_w + GAP)).floor().max(1.0) as usize;
        let rows = agents.len().div_ceil(columns) as f32;
        let above = ((h - rows * (tile_h + GAP) - GAP) / 2.0).max(0.0);
        let shown: Vec<_> = agents
            .into_iter()
            .enumerate()
            .map(|(i, (a, picture))| {
                let busy = a.last.elapsed() < Duration::from_secs(15);
                let name = a.name.clone();
                v_flex()
                    .id(("watch", i))
                    .flex_none()
                    .w(px(tile_w))
                    .h(px(tile_h))
                    .rounded_md()
                    .border_1()
                    .border_color(if busy { rgb_of(a.color).into() } else { border })
                    .bg(card)
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(0x15171a))
                            .text_xs()
                            .text_color(muted)
                            .map(|d| match picture {
                                Some(p) => d.child(img(p).size_full().object_fit(ObjectFit::Cover)),
                                None => d.child(match a.focus.filter(|_| a.looks == 0) {
                                    Some(f) if tiles_here.here(f).is_none() => {
                                        format!("Tile {} is not on this computer yet", Tile::at([f.x.into(), f.y.into()]))
                                    }
                                    Some(f) => format!("At work in tile {}", Tile::at([f.x.into(), f.y.into()])),
                                    None => "Has not looked at the map yet".to_owned(),
                                }),
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .h(px(CAPTION))
                            .px_3()
                            .gap_2()
                            .child(dot(a.color))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(a.name.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .child(purpose_of(&a)),
                                    ),
                            )
                            .child(activity(("watch-doing", i), &a, muted)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.watching = Watching::Map;
                        this.follow = Some(name.clone());
                        cx.notify();
                    }))
            })
            .collect();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let grid = (bounds.size, window.scale_factor());
                        me.update(cx, |this, cx| {
                            if this.grid != grid {
                                this.grid = grid;
                                cx.notify();
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                h_flex()
                    .size_full()
                    .flex_wrap()
                    .items_start()
                    .content_start()
                    .justify_center()
                    .p(px(GAP))
                    .pt(px(GAP + if empty { 0.0 } else { above }))
                    .gap(px(GAP))
                    .children(shown)
                    .when(empty, |d| {
                        d.child(
                            v_flex()
                                .items_center()
                                .gap_3()
                                .pt(px((h / 2.0 - 70.0).max(0.0)))
                                .child(div().text_lg().child("Nobody is working right now"))
                                .child(div().text_sm().text_color(muted).child(
                                    "Connect Claude Code and its view of the map shows up here.",
                                ))
                                .child(self.copy_command(self.command(), cx)),
                        )
                    })
                    .overflow_y_scrollbar(),
            )
    }

    /// Draws here what the agents of other people see: the server only says from where they look. One picture at a time and not many a second,
    /// after those for the person and for the agents here. What others did not publish yet is not in it.
    fn see_others(&mut self, cx: &mut Context<Self>) {
        const BETWEEN: Duration = Duration::from_millis(500);
        const SIZE: (u32, u32) = (640, 360);
        let asked = self.asked_other.is_some_and(|(at, waiting)| waiting || at.elapsed() < BETWEEN);
        if asked || self.watching == Watching::Config || self.moving() {
            return;
        }
        let mut others = self.session.online.others();
        self.others_see.retain(|name, _| others.iter().any(|a| a.name == *name));
        let tiles = self.session.online.overview();
        others.sort_by_key(|a| (self.others_see.contains_key(&a.name), a.last.elapsed()));
        let next = others.into_iter().find_map(|a| {
            let camera = a.seen.as_ref().map(|s| s.camera).or(a.focus.map(Camera::looking_at))?;
            // Drawn anew when it looks elsewhere, and when that tile was fetched again.
            let version = tiles.here(camera.at)?;
            let of = (camera, version);
            (self.others_see.get(&a.name).map(|s| s.of) != Some(of)).then_some((a.name, of))
        });
        let Some((name, of)) = next.filter(|_| !game_runs()) else {
            return;
        };
        let view = View {
            camera: of.0,
            width: SIZE.0,
            height: SIZE.1,
            mode: Mode::Game,
            marked: vec![],
            lines: vec![],
            flats: vec![],
            on_top: false,
        };
        self.asked_other = Some((Instant::now(), true));
        let (tx, rx) = futures::channel::oneshot::channel();
        self.session.renderer.request(view, false, move |p| {
            tx.send(p).ok();
        });
        cx.spawn(async move |this, cx| {
            let picture = rx.await.ok().and_then(Result::ok);
            this.update(cx, |this, cx| {
                this.asked_other = Some((Instant::now(), false));
                // Without memory for it the picture of before stays; the next one is tried when the agent looks elsewhere.
                let sees = this.others_see.entry(name).or_insert(Sees { of, number: 0, picture: None });
                sees.of = of;
                if let Some(p) = picture {
                    (sees.number, sees.picture) = (sees.number + 1, image::RgbaImage::from_raw(p.width, p.height, p.pixels));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let agents = self.session.everyone();
        let cards: Vec<_> = agents
            .iter()
            .map(|a| (a.clone(), self.thumbnail(a, 480, cx)))
            .collect();
        let theme = cx.theme();
        let (muted, border, card) = (theme.muted_foreground, theme.border, theme.group_box);
        let heading = match cards.len() {
            0 => "Agents".to_owned(),
            1 => "1 agent".to_owned(),
            n => format!("{n} agents"),
        };
        let preview = (396. / cards.len().max(1) as f32).clamp(56., 132.);
        let fit = self.list_height / (preview + CARD_TEXT + GAP);
        let two = fit > 0.0 && cards.len() as f32 > TWO_COLUMNS_FROM * fit;
        let me = cx.entity();
        let agent_cards: Vec<_> = cards
            .into_iter()
            .enumerate()
            .map(|(i, (a, thumb))| {
                let followed = self.follow.as_ref() == Some(&a.name);
                let (_, doing) = sign_of(&a);
                let tip = format!(
                    "{doing}; {}. Click to fly there, again to follow.",
                    totals(&a)
                );
                v_flex()
                    .id(("agent", i))
                    .flex_none()
                    .w(if two { relative(0.485) } else { relative(1.) })
                    .rounded_md()
                    .border_1()
                    .border_color(if followed {
                        rgb_of(a.color).into()
                    } else {
                        border
                    })
                    .bg(card)
                    .overflow_hidden()
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .when_some(thumb, |d, t| {
                        d.child(img(t).w_full().h(px(preview)).object_fit(ObjectFit::Cover))
                    })
                    .child(
                        v_flex()
                            .px_2()
                            .py_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(dot(a.color).size_2())
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .child(a.name.clone()),
                                    )
                                    .child(div().text_xs().text_color(muted).child(ago(&a))),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(
                                        div().flex_1().min_w_0().truncate().child(purpose_of(&a)),
                                    )
                                    .child(counts(&a)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.visit(&a);
                        cx.notify();
                    }))
            })
            .collect();
        v_flex()
            .id("sidebar")
            .w(px(if two { 420. } else { 260. }))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(border)
            .p_3()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(heading))
            .when(agent_cards.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Nobody is working right now."),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let height = f32::from(bounds.size.height);
                                me.update(cx, |this, cx| {
                                    if this.list_height != height {
                                        this.list_height = height;
                                        cx.notify();
                                    }
                                });
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        h_flex()
                            .size_full()
                            .flex_wrap()
                            .items_start()
                            .content_start()
                            .gap(px(GAP))
                            .children(agent_cards)
                            .overflow_y_scrollbar(),
                    ),
            )
    }

    /// The title bar: the project and its menu, what to look at, and an update that waits.
    fn header(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let open = self.session.dir().is_some();
        let unsaved = self.session.unsaved();
        let busy = self.busy();
        let name = self
            .session
            .settings()
            .map_or_else(|| "Groningen Map Editor".into(), |s| s.name);
        let me = cx.entity();
        let project = Button::new("project")
            .ghost()
            .small()
            .label(name)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let (save, config, close) = (me.clone(), me.clone(), me.clone());
                menu.item(
                    PopupMenuItem::new("Save")
                        .disabled(!unsaved)
                        .on_click(move |_, _, cx| save.update(cx, |this, cx| this.save(cx))),
                )
                .item(PopupMenuItem::new("Config").on_click(move |_, _, cx| {
                    config.update(cx, |this, cx| this.watch(Watching::Config, cx))
                }))
                .separator()
                .item(
                    PopupMenuItem::new("Sign in as somebody else…").disabled(busy).on_click(
                        move |_, window, cx| close.update(cx, |this, cx| this.sign_out(window, cx)),
                    ),
                )
            });
        let saved = if unsaved {
            Button::new("save")
                .small()
                .primary()
                .label("Save")
                .tooltip(SAVE_KEYS)
                .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(muted)
                .child("Saved")
                .into_any_element()
        };
        let views = segmented(
            "watching",
            &[
                (Watching::Agents, "Agents".into()),
                (Watching::Map, "Map".into()),
            ],
            self.watching,
            cx,
            Self::watch,
        );
        let restart = self.outdated.then(|| {
            update_button(&self.update)
                .on_click(cx.listener(|this, _, _, cx| {
                    let session = this.session.clone();
                    this.work(cx, move |_| session.restart())
                }))
        });
        let download = self.session.online.download().map(|d| self.download_button(&d, cx));
        h_flex()
            .flex_1()
            .pr_3()
            .gap_3()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(project)
                    .when(open, |d| d.child(saved)),
            )
            .when(open, |d| d.child(views))
            .child(h_flex().flex_1().min_w_0().justify_end().gap_3().children(download).children(restart))
    }

    fn show(&mut self, layer: usize, on: bool, cx: &mut Context<Self>) {
        match layer {
            0 => self.roads = on,
            1 => self.viewpoints = on,
            2 => self.edits = on,
            3 => self.labelled = on,
            4 => self.bordered = on,
            _ => self.mode = if on { Mode::Collision } else { Mode::Game },
        }
        cx.notify();
    }

    /// How the map is looked at, over the picture.
    fn map_controls(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let from = segmented(
            "from",
            &[(false, "3D".into()), (true, "From above".into())],
            self.camera.flat.is_some(),
            cx,
            |this, above, cx| {
                if above != this.camera.flat.is_some() {
                    this.toggle_map();
                    cx.notify();
                }
            },
        );
        let shown = [
            self.roads,
            self.viewpoints,
            self.edits,
            self.labelled,
            self.bordered,
            self.mode == Mode::Collision,
        ];
        let memory = self.session.renderer.memory().map(|m| {
            let size = |b: u64| format!("{:.1} GB", b as f64 / (1u64 << 30) as f64);
            format!("Video memory {}, {} free", size(m.ours), size(m.free))
        });
        let me = cx.entity();
        let focus = self.focus.clone();
        let layers = Popover::new("layers")
            .anchor(Anchor::BottomCenter)
            .trigger(
                Button::new("layers-button")
                    .ghost()
                    .small()
                    .icon(IconName::Layers)
                    .label("Layers"),
            )
            // The keys fly again.
            .on_open_change(move |open, window, cx| {
                if !*open {
                    window.focus(&focus, cx);
                }
            })
            .content(move |_, _, cx| {
                let names = ["Roads", "Viewpoints", "Edits", "Labels", "Tiles", "Collision view"];
                let layers = names.into_iter().enumerate().map(|(i, name)| {
                    let me = me.clone();
                    Checkbox::new(("layer", i))
                        .label(name)
                        .checked(shown[i])
                        .on_click(move |on, _, cx| me.update(cx, |this, cx| this.show(i, *on, cx)))
                });
                let theme = cx.theme();
                v_flex()
                    .w(px(220.))
                    .gap_2()
                    .children(layers)
                    .children(memory.clone().map(|m| {
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(m)
                    }))
            });
        let draw = Button::new("draw")
            .ghost()
            .small()
            .icon(IconName::Pentagon)
            .label("Draw area")
            .selected(self.outline.is_some())
            .on_click(cx.listener(|this, _, window, cx| {
                if this.outline.is_some() {
                    this.stop_drawing(window, cx);
                } else {
                    // What is there already is in sight while drawing.
                    (this.outline, this.labelled) = (Some(vec![]), true);
                    window.focus(&this.focus, cx);
                    cx.notify();
                }
            }));
        let how = match self.camera.flat {
            Some(size) => format!("Drag to move · scroll to zoom · {size:.0} m high"),
            None => format!(
                "Drag to look · WASD, Q and E to fly · Shift faster · scroll: {:.0} m/s · at ({:.0}, {:.0}, {:.0})",
                self.speed, self.camera.eye.x, self.camera.eye.y, self.camera.eye.z
            ),
        };
        let help = Button::new("help")
            .ghost()
            .small()
            .icon(IconName::CircleQuestionMark)
            .tooltip(how);
        let theme = cx.theme();
        let (background, border) = (theme.background, theme.border);
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_3()
            .flex()
            .justify_center()
            .child(
                h_flex()
                    .occlude()
                    // Clicks here are not for the map below.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .p_1()
                    .gap_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(background)
                    .shadow_lg()
                    .child(from)
                    .child(div().w(px(1.)).h_5().mx_1().bg(border))
                    .child(layers)
                    .child(draw)
                    .child(help),
            )
    }

    fn notice(&self, bottom: Pixels, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.notice.gone {
            return None;
        }
        let theme = cx.theme();
        let (background, border) = (theme.background, theme.border);
        let dismiss = Button::new("dismiss")
            .ghost()
            .xsmall()
            .icon(IconName::X)
            .on_click(cx.listener(|this, _, _, cx| {
                this.notice.gone = true;
                cx.notify();
            }));
        Some(
            h_flex()
                .absolute()
                .left_3()
                .bottom(bottom)
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .max_w(px(460.))
                .items_start()
                .gap_2()
                .pl_3()
                .pr_1()
                .py_1()
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(background)
                .shadow_lg()
                .text_xs()
                .child(div().min_w_0().py_0p5().child(self.notice.text.clone()))
                .child(dismiss),
        )
    }

    /// The first time: there is a map on the server and nothing of it here.
    fn nothing_here(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let all = self.session.online.overview();
        let there = all.tiles.values().filter(|t| t.version > 0).count();
        if there == 0 || all.tiles.values().any(|t| t.here.is_some()) {
            return None;
        }
        let theme = cx.theme();
        let (background, border, muted) = (theme.background, theme.border, theme.muted_foreground);
        let card = v_flex()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(px(380.))
            .p_5()
            .gap_3()
            .items_center()
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(background)
            .shadow_lg();
        let card = match self.session.online.download() {
            Some(d) => self.download_card(card, &d, cx),
            None => card
                .child(div().child("The map is not on this computer yet"))
                .child(div().text_xs().text_color(muted).text_center().child(
                    "The whole city is a download of a few GB. Agents can also claim a tile now, and get only that one and the tiles around it.",
                ))
                .child(self.fetch_button("fetch-first", format!("Fetch all {there} tiles")).primary()),
        };
        Some(div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().child(card))
    }

    /// Gets the current version of every tile.
    fn fetch_button(&self, id: &'static str, label: String) -> Button {
        let session = self.session.clone();
        Button::new(id).label(label).disabled(self.busy()).on_click(move |_, _, _| {
            let session = session.clone();
            std::thread::spawn(move || {
                if let Err(e) = session.fetch_tiles(None) {
                    session.say(format!("Failed: {e:#}"));
                }
            });
        })
    }

    fn viewport(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let me = cx.entity();
        let frame = self.frame.clone().filter(|_| self.session.dir().is_some());
        let empty = self.session.dir().is_none();
        let labels = self.labels().into_iter().map(|l| {
            h_flex()
                .absolute()
                .left(px(l.x))
                .top(px(l.y))
                .px_2()
                .py(px(2.))
                .gap_1()
                .max_w(px(260.))
                .rounded_md()
                .bg(rgba(0x000000b0))
                .border_1()
                .border_color(rgb_of(l.color))
                .opacity(if l.outside { 0.6 } else { 1.0 })
                .text_xs()
                .text_color(white())
                .child(div().truncate().child(l.text))
        });
        let labels: Vec<_> = labels.collect();
        let corners = self.outline.iter().flatten().enumerate();
        let corners: Vec<_> = corners
            .filter_map(|(i, p)| {
                let (x, y) = self.on_screen(*p)?;
                // The first one is larger: a click on it closes the outline.
                let size = if i == 0 { 12.0 } else { 8.0 };
                Some(
                    div()
                        .absolute()
                        .left(px(x - size / 2.0))
                        .top(px(y - size / 2.0))
                        .size(px(size))
                        .rounded_full()
                        .border_1()
                        .border_color(white())
                        .bg(rgb_of(overlay::LABEL)),
                )
            })
            .collect();
        let naming = self.naming.then(|| {
            h_flex()
                .absolute()
                .left_3()
                .top_2()
                .p_2()
                .gap_2()
                .rounded_md()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                // Clicks here are not for the map below.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().w(px(260.)).child(Input::new(&self.area_input)))
                .child(
                    Button::new("save-area")
                        .small()
                        .primary()
                        .label("Save")
                        .on_click(cx.listener(|this, _, window, cx| this.save_area(window, cx))),
                )
                .child(
                    Button::new("drop-area")
                        .small()
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, window, cx| this.stop_drawing(window, cx))),
                )
        });
        let drawing = self.outline.is_some() && !self.naming;
        let speed = self.sped.map(|_| format!("{:.0} m/s", self.speed));
        let controls = (!empty).then(|| self.map_controls(cx));
        let fetch = self.nothing_here(cx);
        let notice = self.notice(px(64.), cx);
        div()
            .id("viewport")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(rgb(0x15171a))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let area = (bounds, window.scale_factor());
                        me.update(cx, |this, cx| {
                            if this.area != area {
                                this.area = area;
                                cx.notify();
                            }
                        });
                    },
                    move |bounds, _, window, _| {
                        if let Some(frame) = frame {
                            window.paint_image(bounds, bounds, Corners::default(), frame, 0, false).ok();
                        }
                    },
                )
                .size_full(),
            )
            .children(labels)
            .children(corners)
            .children(naming)
            .when(drawing, |d| {
                d.cursor_crosshair().child(
                    div()
                        .absolute()
                        .left_3()
                        .top_2()
                        .px_2()
                        .rounded_md()
                        .bg(rgba(0x000000b0))
                        .text_xs()
                        .text_color(white())
                        .child("click the corners · click the first one or Enter to finish · Backspace removes one · Esc stops"),
                )
            })
            .children(speed.map(|speed| {
                div()
                    .absolute()
                    .right_3()
                    .top_2()
                    .px_2()
                    .rounded_md()
                    .bg(rgba(0x000000b0))
                    .text_xs()
                    .text_color(white())
                    .child(speed)
            }))
            .children(controls)
            .children(fetch)
            .children(notice)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.drag = Some(e.position);
                    this.pressed = Some(e.position);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                match e.pressed_button {
                    Some(MouseButton::Left) => this.dragged(e.position),
                    _ => this.drag = None,
                }
                if this.drag.is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, window, cx| {
                    this.drag = None;
                    let still = this.pressed.take().is_some_and(|from| {
                        f32::from(e.position.x - from.x).hypot(f32::from(e.position.y - from.y))
                            < 4.0
                    });
                    if still {
                        this.corner(e.position, window, cx);
                    }
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                this.scrolled(f32::from(e.delta.pixel_delta(px(40.)).y));
                cx.notify();
            }))
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // macOS does not tell that a key was let go while Cmd is held or another program is in front.
        let unheard = window.modifiers().platform || !window.is_window_active();
        if unheard || !self.focus.is_focused(window) {
            self.keys.clear();
        }
        self.follow_project();
        self.step(window);
        self.follow_agent();
        self.tell_view();
        self.hear();
        self.downloading = self.session.online.download().is_some();
        if self.download_open && !self.downloading {
            // What had the keys is gone.
            self.download_open = false;
            window.focus(&self.focus, cx);
        }
        if self.map_shown() {
            self.request_picture(cx);
        }
        let theme = cx.theme();
        let (background, foreground) = (theme.background, theme.foreground);
        let header = self.header(cx);
        // Over the map it is part of the picture, above what is at the bottom there.
        let notice = (!self.map_shown())
            .then(|| self.notice(px(12.), cx))
            .flatten();
        v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                let flying =
                    ["w", "a", "s", "d", "q", "e"].contains(&k.key.to_lowercase().as_str());
                // There the letters are typed into a name.
                let typing = this.naming;
                let drawing = this.map_shown() && this.outline.is_some();
                if this.watching == Watching::Config && k.key == "escape" {
                    return this.watch(Watching::Map, cx);
                }
                if drawing && k.key == "escape" {
                    return this.stop_drawing(window, cx);
                }
                if drawing && !this.naming && k.key == "enter" {
                    return this.close_outline(window, cx);
                }
                if drawing && !this.naming && k.key == "backspace" {
                    if let Some(corners) = &mut this.outline {
                        corners.pop();
                    }
                    return cx.notify();
                }
                if flying
                    && !typing
                    && !k.modifiers.control
                    && !k.modifiers.alt
                    && !k.modifiers.platform
                {
                    this.keys.insert(k.key.to_lowercase());
                    cx.notify();
                } else if k.key == "s" && k.modifiers.secondary(cx) {
                    this.save(cx);
                } else if k.key == "tab" && k.modifiers.control {
                    let to = match this.watching {
                        Watching::Map => Watching::Agents,
                        Watching::Agents | Watching::Config => Watching::Map,
                    };
                    this.watch(to, cx);
                }
            }))
            .on_key_up(cx.listener(|this, e: &KeyUpEvent, _, cx| {
                this.keys.remove(&e.keystroke.key.to_lowercase());
                cx.notify();
            }))
            .child(TitleBar::new().child(header))
            .child(
                h_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .map(|d| match self.watching {
                        Watching::Map => d.child(self.sidebar(cx)).child(self.viewport(cx)),
                        Watching::Config => d.child(self.config_view(cx)),
                        Watching::Agents => d.child(self.overview(cx)),
                    })
                    .children(notice),
            )
    }
}
