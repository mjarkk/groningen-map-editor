//! Draws pictures of the world without a window. One thread owns the graphics card; everyone else sends it jobs.

mod card;
mod gpu;
#[cfg(target_os = "macos")]
mod macos;
mod parts;
mod scene;
mod texture;

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use glam::{Mat4, Vec3};
use parking_lot::{Condvar, Mutex, RwLock};

use crate::model::World;
use card::{Card, Share};
pub use card::{Memory, Role, game_runs};
use gpu::{Gpu, Turn};

/// The user's screen height in the game; detail levels are picked as they would be there.
const GAME_HEIGHT: f32 = 1440.0;
/// The game's mesh quality "High".
const GAME_DETAIL: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub eye: Vec3,
    pub at: Vec3,
    /// Vertical, in degrees.
    pub fov: f32,
    /// Height of the picture in metres for a view without perspective.
    pub flat: Option<f32>,
}

impl Camera {
    pub fn above(x: f32, y: f32, ground: f32, metres: f32) -> Self {
        let at = Vec3::new(x, y, ground);
        Self {
            eye: at + Vec3::Z * 400.0,
            at,
            fov: 60.0,
            flat: Some(metres),
        }
    }

    /// From above and behind a place, at an angle.
    pub fn looking_at(at: Vec3) -> Self {
        Self {
            eye: at + Vec3::new(-60., -90., 55.),
            at,
            fov: 60.,
            flat: None,
        }
    }

    /// Where one who opens the map begins: at a spawn point.
    pub fn start(world: &World) -> Self {
        let spawn = world
            .objects
            .values()
            .find(|o| &*o.class == "SpawnSphere")
            .map(|o| o.position());
        Self::looking_at(spawn.unwrap_or_default())
    }

    /// Right, up and forward.
    pub fn axes(&self) -> (Vec3, Vec3, Vec3) {
        let forward = (self.at - self.eye).normalize_or(Vec3::Y);
        let right = match forward.z.abs() > 0.9999 {
            true => Vec3::X,
            false => forward.cross(Vec3::Z).normalize(),
        };
        (right, right.cross(forward), forward)
    }

    /// Depth runs from 1 (near) to 0 (far).
    pub fn clip(&self, aspect: f32) -> Mat4 {
        let (_, up, _) = self.axes();
        let view = Mat4::look_at_rh(self.eye, self.at, up);
        let lens = match self.flat {
            Some(h) => {
                let (w, h) = (h * aspect / 2.0, h / 2.0);
                Mat4::orthographic_rh(-w, w, -h, h, 1000.0, 0.1)
            }
            None => Mat4::perspective_infinite_reverse_rh(self.fov.to_radians(), aspect, 0.08),
        };
        lens * view
    }

    #[cfg(test)]
    pub fn planes(&self, aspect: f32) -> [glam::Vec4; 6] {
        scene::planes(&self.clip(aspect))
    }

    /// Pixel position and depth in metres; None behind the camera.
    pub fn project(&self, p: Vec3, width: f32, height: f32) -> Option<(f32, f32, f32)> {
        let depth = (p - self.eye).dot(self.axes().2);
        if depth <= 0.08 {
            return None;
        }
        let c = self.clip(width / height) * p.extend(1.0);
        let n = c.truncate() / c.w;
        Some(((n.x * 0.5 + 0.5) * width, (0.5 - n.y * 0.5) * height, depth))
    }

    /// Start and direction of the line of sight through a pixel.
    pub fn ray(&self, x: f32, y: f32, width: f32, height: f32) -> (Vec3, Vec3) {
        let (right, up, forward) = self.axes();
        let (nx, ny) = (x / width * 2.0 - 1.0, 1.0 - y / height * 2.0);
        let aspect = width / height;
        match self.flat {
            Some(h) => (
                self.eye + right * nx * h * aspect / 2.0 + up * ny * h / 2.0,
                forward,
            ),
            None => {
                let t = (self.fov.to_radians() / 2.0).tan();
                (
                    self.eye,
                    (forward + right * nx * t * aspect + up * ny * t).normalize(),
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Textures, sun and shadows.
    #[default]
    Game,
    /// One grey for everything, to judge shape.
    Clay,
    /// What a car can hit: green the visible mesh, orange a simple hidden one. The rest is left out.
    Collision,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Line {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub color: [f32; 4],
    pub pixels: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Flat {
    pub pos: [f32; 3],
    pub color: [f32; 4],
}

#[derive(Clone, Debug)]
pub struct View {
    pub camera: Camera,
    pub width: u32,
    pub height: u32,
    pub mode: Mode,
    /// Objects painted over in a colour (alpha: how strongly).
    pub marked: Vec<(u64, [f32; 4])>,
    pub lines: Vec<Line>,
    /// Triangles, three corners each.
    pub flats: Vec<Flat>,
    /// Lines and flats are visible through walls.
    pub on_top: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub objects: usize,
    pub draws: usize,
    pub triangles: u64,
    pub loaded_mb: u64,
    /// For want of video memory the textures have half the size, a quarter and so on.
    pub coarser: u32,
    /// Not even that was enough, so models are simpler than they would be.
    pub simpler: bool,
    pub millis: f32,
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Blue, green, red, alpha.
    pub pixels: Vec<u8>,
    pub stats: Stats,
    /// Which state of the world it shows.
    pub rev: u64,
}

type Reply = Box<dyn FnOnce(Result<Picture>) + Send>;
struct Job {
    view: View,
    reply: Reply,
    asked: Instant,
    for_window: bool,
    /// How often the person went first while this was being made.
    pauses: u32,
}

/// What the drawing thread has to do next.
struct Task<'a> {
    view: &'a View,
    for_window: bool,
    /// It may stop when the person asks for a picture, to go on after that.
    gives_way: bool,
}

/// Who moves through the map asks for the next picture so soon after the last one. An agent waits for that, but not longer than
/// `LONGEST_WAIT` in all.
const NEXT_SOON: Duration = Duration::from_millis(30);
const LONGEST_WAIT: Duration = Duration::from_millis(400);
/// After so many pauses a picture is finished in one go, or it might never be.
const MOST_PAUSES: u32 = 40;

#[derive(Default)]
struct Queue {
    /// The person at the window goes first.
    window: VecDeque<Job>,
    agents: VecDeque<Job>,
    closed: bool,
    /// What ended the drawing thread.
    fault: Option<String>,
}

impl Queue {
    /// Why no picture can be made any more.
    fn refuses(&self) -> Option<String> {
        match (self.closed, &self.fault) {
            (true, _) => Some("the program is closing".into()),
            (_, Some(what)) => Some(format!(
                "drawing has stopped because of a fault in the program ({what}). The map is safe, and editing and saving go on; \
                 pictures come back when the program is started again"
            )),
            _ => None,
        }
    }

    fn take_all(&mut self) -> Vec<Reply> {
        let jobs = self.window.drain(..).chain(self.agents.drain(..));
        jobs.map(|j| j.reply).collect()
    }
}

type Jobs = Arc<(Mutex<Queue>, Condvar)>;

/// The work of the drawing thread: `paint` makes a picture, or tidies up when there is none to make, and tells whether it wants
/// to tidy up later. No picture for a task means that it gave way to the person, and is to be asked again. A panic ends this, and
/// everybody who waits for a picture gets to know.
fn work_off(jobs: &Jobs, mut paint: impl FnMut(Option<Task>) -> (Option<Result<Picture>>, bool)) {
    let next = |busy: bool, window: Option<Instant>| -> Option<Option<Job>> {
        let mut q = jobs.0.lock();
        loop {
            if q.closed {
                return None;
            }
            if let Some(job) = q.window.pop_front() {
                return Some(Some(job));
            }
            if let Some(job) = q.agents.front() {
                let soon = window.and_then(|w| NEXT_SOON.checked_sub(w.elapsed()));
                match soon.filter(|_| job.asked.elapsed() < LONGEST_WAIT) {
                    Some(rest) => drop(jobs.1.wait_for(&mut q, rest)),
                    None => return Some(q.agents.pop_front()),
                }
                continue;
            }
            match busy {
                true if jobs.1.wait_for(&mut q, LOOK_AROUND).timed_out() => return Some(None),
                true => {}
                false => jobs.1.wait(&mut q),
            }
        }
    };
    let mut waiting: Option<Job> = None;
    let work = || {
        let mut busy = false;
        let mut window = None;
        while let Some(job) = next(busy, window) {
            waiting = job;
            let (picture, again) = paint(waiting.as_ref().map(|j| Task {
                view: &j.view,
                for_window: j.for_window,
                gives_way: !j.for_window && j.pauses < MOST_PAUSES,
            }));
            busy = again;
            let Some(mut job) = waiting.take() else { continue };
            if job.for_window {
                window = Some(Instant::now());
            }
            if let Some(picture) = picture {
                (job.reply)(picture);
                continue;
            }
            job.pauses += 1;
            let mut q = jobs.0.lock();
            match q.refuses() {
                Some(why) => {
                    drop(q);
                    (job.reply)(Err(anyhow!("{why}")));
                }
                None => q.agents.push_front(job),
            }
        }
    };
    let Err(panic) = catch_unwind(AssertUnwindSafe(work)) else {
        return;
    };
    let text = panic.downcast_ref::<&str>().map(|s| s.to_string());
    let text = text.or_else(|| panic.downcast_ref::<String>().cloned());
    let mut q = jobs.0.lock();
    q.fault = Some(text.unwrap_or_else(|| "a panic without a message".into()));
    let replies: Vec<Reply> = waiting.map(|j| j.reply).into_iter().chain(q.take_all()).collect();
    let why = q.refuses().unwrap_or_default();
    drop(q);
    crate::desktop::tell(&why);
    for reply in replies {
        // One that panics does not keep the others from their answer.
        catch_unwind(AssertUnwindSafe(|| reply(Err(anyhow!("{why}"))))).ok();
    }
}

/// The world to draw and the folder with its textures.
pub type Shown = Arc<RwLock<Option<(Arc<RwLock<World>>, PathBuf)>>>;

/// After so long without a picture a server gives its video memory back, and the window what it did not show lately when memory is
/// short.
const IDLE: Duration = Duration::from_secs(60);
/// And when there is plenty.
const IDLE_WINDOW: Duration = Duration::from_secs(600);
/// Between two looks at the card while this program has memory of it.
const LOOK_AROUND: Duration = Duration::from_secs(3);
/// So long a picture waits for other programs to leave some memory.
const PATIENCE: Duration = Duration::from_secs(20);
/// Enough to start with.
const START: u64 = 200 << 20;

pub struct Renderer {
    queue: Jobs,
    card: Arc<Mutex<Option<Card>>>,
    /// Gives whether the card was let go.
    thread: Mutex<Option<JoinHandle<bool>>>,
}

/// What the drawing thread has.
struct Painter {
    role: Role,
    card: Arc<Mutex<Option<Card>>>,
    share: Share,
    gpu: Option<Gpu>,
    drawn: Instant,
}

impl Painter {
    fn memory(&self) -> Option<Memory> {
        self.card.lock().as_ref()?.memory()
    }

    fn start(&mut self) -> Result<()> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let mut card = self.card.lock();
        if card.is_none() {
            *card = Some(Card::find(self.role)?);
        }
        let Some(card) = &*card else { return Ok(()) };
        let now = card.memory();
        if self.share.allowed(now) < START {
            if self.role == Role::Server && game_runs() {
                bail!(
                    "BeamNG runs, and has the graphics card to itself; pictures come back when it is closed"
                );
            }
            let now = now.map_or(String::new(), |m| m.to_string());
            let reserve = self.share.reserve() >> 20;
            bail!(
                "no room on the graphics card for a picture now ({now}; {reserve} stay free for the desktop)"
            );
        }
        self.gpu = Some(Gpu::new(card)?);
        self.share.arrive()
    }

    fn stop(&mut self) {
        self.share.leave();
        let gpu = self.gpu.take();
        if gpu.as_ref().is_some_and(Gpu::is_lost) {
            // Taking down a card that hangs would hang too. The next picture starts it again.
            std::mem::forget(gpu);
        }
    }

    /// None when it stopped because of `hurry`.
    fn draw(&mut self, world: &Arc<RwLock<World>>, dir: &Path, task: &Task, hurry: &dyn Fn() -> bool) -> Result<Option<Picture>> {
        let begin = Instant::now();
        if self.role == Role::Server && game_runs() {
            self.stop();
        }
        let _turn = loop {
            let turn = self.share.turn()?;
            match self.start() {
                Ok(()) => break turn,
                Err(e) if self.card.lock().is_none() || begin.elapsed() > PATIENCE => {
                    return Err(e);
                }
                Err(_) => {}
            }
            drop(turn);
            std::thread::sleep(Duration::from_millis(500));
        };
        let Some(gpu) = &mut self.gpu else {
            bail!("the graphics card did not start");
        };
        let (card, share) = (&self.card, &self.share);
        let memory = || {
            let now = card.lock().as_ref().and_then(Card::memory);
            (share.allowed(now), now.map_or(0, |m| m.ours))
        };
        let turn = Turn { for_window: task.for_window, memory: &memory, hurry };
        let draw = AssertUnwindSafe(|| gpu.draw(world, dir, task.view, &turn));
        let picture = catch_unwind(draw)
            .unwrap_or_else(|_| Err(anyhow!("drawing failed; the program's log says why")));
        if gpu.is_lost() {
            self.stop();
        } else if picture.is_err() {
            gpu.forget();
        }
        if !self.share.keeps() {
            self.stop();
        }
        self.drawn = Instant::now();
        picture
    }

    /// Between pictures.
    fn tidy(&mut self) {
        let game = game_runs();
        let memory = self.memory();
        let short = memory.is_some_and(|m| m.free < self.share.reserve());
        let allowed = self.share.allowed(memory);
        let idle = self.drawn.elapsed();
        match (self.role, &mut self.gpu) {
            (Role::Server, _) if game || short || idle > IDLE => self.stop(),
            // Its last picture stays in the window.
            (Role::Window, _) if game => self.stop(),
            (_, Some(gpu)) => {
                if let Some(m) = memory.filter(|m| m.ours > allowed) {
                    let other = m.ours.saturating_sub(gpu.loaded_bytes());
                    gpu.shrink(allowed.saturating_sub(other));
                    let left = self.card.lock().as_ref().and_then(Card::memory);
                    if short && idle > LOOK_AROUND && left.is_some_and(|m| m.ours > allowed) {
                        return self.stop();
                    }
                }
                let plenty = allowed >= card::PLENTY;
                let most = if plenty { IDLE_WINDOW } else { IDLE };
                let now = Instant::now();
                // Counted from the last picture, which stays loaded.
                let since = now.checked_sub(most.max(idle + LOOK_AROUND));
                gpu.unload_older(since.unwrap_or(now));
            }
            _ => {}
        }
    }
}

impl Renderer {
    /// The graphics card is touched only with the first picture.
    pub fn start(shown: Shown, role: Role) -> Result<Self> {
        let queue = Jobs::default();
        let card = Arc::new(Mutex::new(None));
        let mut painter = Painter {
            role,
            card: card.clone(),
            share: Share::new(role),
            gpu: None,
            drawn: Instant::now(),
        };
        let jobs = queue.clone();
        let work = move || {
            work_off(&jobs, |task| {
                let Some(task) = task else {
                    painter.tidy();
                    return (None, painter.gpu.is_some());
                };
                let start = Instant::now();
                let project = shown.read().clone();
                let picture = match project {
                    None => {
                        painter.stop();
                        Err(anyhow!("no project is open"))
                    }
                    Some((world, dir)) => {
                        let hurry = || task.gives_way && !jobs.0.lock().window.is_empty();
                        painter.draw(&world, &dir, &task, &hurry)
                    }
                };
                let picture = picture.map(|p| {
                    let mut p = p?;
                    p.stats.millis = start.elapsed().as_secs_f32() * 1000.0;
                    Some(p)
                });
                (picture.transpose(), painter.gpu.is_some())
            });
            // After a panic the card may be in any state.
            catch_unwind(AssertUnwindSafe(|| painter.stop())).is_ok()
        };
        let thread = std::thread::Builder::new()
            .name("renderer".into())
            .spawn(work)?;
        Ok(Self {
            queue,
            card,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Gives the video memory back, once no project is shown any more.
    pub fn let_go(&self) {
        let view = View {
            camera: Camera::above(0.0, 0.0, 0.0, 100.0),
            width: 16,
            height: 16,
            mode: Mode::Game,
            marked: vec![],
            lines: vec![],
            flats: vec![],
            on_top: false,
        };
        self.request(view, true, |_| {});
    }

    /// Of the whole card, as the driver counts it now. None before the first picture, or when the driver cannot tell.
    pub fn memory(&self) -> Option<Memory> {
        self.card.lock().as_ref()?.memory()
    }

    /// Why there are no pictures any more, when the drawing thread ended by a fault.
    pub fn fault(&self) -> Option<String> {
        let q = self.queue.0.lock();
        q.fault.as_ref().and_then(|_| q.refuses())
    }

    /// Finishes the picture in progress, refuses all others and waits until the card is let go. A program that ends while its
    /// renderer still has the card crashes in the driver. False when the drawing did not end within `patience`, or did not let
    /// the card go: then the driver must not be touched any more, not even by its own exit handlers.
    pub fn close(&self, patience: Duration) -> bool {
        let refused = {
            let mut q = self.queue.0.lock();
            q.closed = true;
            q.take_all()
        };
        self.queue.1.notify_all();
        for reply in refused {
            reply(Err(anyhow!("the program is closing")));
        }
        let mut slot = self.thread.lock();
        let Some(thread) = slot.take() else {
            return true;
        };
        if thread.thread().id() == std::thread::current().id() {
            return true;
        }
        let start = Instant::now();
        while !thread.is_finished() {
            if start.elapsed() > patience {
                *slot = Some(thread);
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let let_go = thread.join().unwrap_or(false);
        let card = self.card.lock().take();
        if !let_go {
            std::mem::forget(card);
        }
        let_go
    }

    pub fn request(
        &self,
        view: View,
        for_window: bool,
        reply: impl FnOnce(Result<Picture>) + Send + 'static,
    ) {
        let mut q = self.queue.0.lock();
        if let Some(why) = q.refuses() {
            drop(q);
            return reply(Err(anyhow!("{why}")));
        }
        let list = if for_window {
            &mut q.window
        } else {
            &mut q.agents
        };
        list.push_back(Job {
            view,
            reply: Box::new(reply),
            asked: Instant::now(),
            for_window,
            pauses: 0,
        });
        self.queue.1.notify_one();
    }

    pub fn draw(&self, view: View) -> Result<Picture> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.request(view, false, move |p| {
            tx.send(p).ok();
        });
        rx.recv_timeout(Duration::from_secs(60))
            .map_err(|_| anyhow!("the renderer did not answer"))?
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.close(Duration::from_secs(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> View {
        View {
            camera: Camera::above(0.0, 0.0, 0.0, 10.0),
            width: 16,
            height: 16,
            mode: Mode::Game,
            marked: vec![],
            lines: vec![],
            flats: vec![],
            on_top: false,
        }
    }

    fn job(for_window: bool, reply: impl FnOnce(Result<Picture>) + Send + 'static) -> Job {
        Job { view: view(), reply: Box::new(reply), asked: Instant::now(), for_window, pauses: 0 }
    }

    #[test]
    fn the_person_goes_first_while_a_picture_for_an_agent_is_made() {
        let jobs = Jobs::default();
        let (tell, told) = std::sync::mpsc::channel();
        let say = |who: &'static str| {
            let (tell, jobs) = (tell.clone(), jobs.clone());
            move |p: Result<Picture>| {
                tell.send((who, p.err().unwrap().to_string())).unwrap();
                jobs.0.lock().closed = who == "agent";
            }
        };
        jobs.0.lock().agents.push_back(job(false, say("agent")));
        let mut portions = 0;
        work_off(&jobs, |task| {
            let Some(task) = task else { return (None, false) };
            if task.for_window {
                return (Some(Err(anyhow!("drawn after {portions}"))), false);
            }
            portions += 1;
            // The person moves all the time.
            jobs.0.lock().window.push_back(job(true, say("window")));
            let done = !task.gives_way;
            (done.then(|| Err(anyhow!("drawn after {portions}"))), false)
        });
        let said: Vec<_> = told.try_iter().collect();
        assert_eq!(said.len() as u32, MOST_PAUSES + 1);
        assert_eq!(said[0], ("window", "drawn after 1".into()));
        assert_eq!(*said.last().unwrap(), ("agent", format!("drawn after {}", MOST_PAUSES + 1)));
    }

    #[test]
    fn a_picture_that_gave_way_is_answered_when_the_program_closes() {
        let jobs = Jobs::default();
        let (tell, told) = std::sync::mpsc::channel();
        jobs.0.lock().agents.push_back(job(false, move |p| tell.send(p.err().unwrap().to_string()).unwrap()));
        work_off(&jobs, |_| {
            jobs.0.lock().closed = true;
            (None, false)
        });
        assert_eq!(told.try_recv().unwrap(), "the program is closing");
    }

    #[test]
    fn a_panic_while_drawing_answers_everybody_who_waits() {
        let jobs = Jobs::default();
        let (tell, told) = std::sync::mpsc::channel();
        for who in ["first", "second"] {
            let tell = tell.clone();
            let reply = move |p: Result<Picture>| {
                tell.send((who, p.err().unwrap().to_string())).unwrap();
                panic!("nobody listens to {who}");
            };
            jobs.0.lock().agents.push_back(job(false, reply));
        }
        work_off(&jobs, |_| panic!("no such texture"));
        let said: Vec<_> = told.try_iter().collect();
        assert_eq!([said[0].0, said[1].0], ["first", "second"]);
        assert!(said.iter().all(|s| s.1.contains("(no such texture)")));
        assert!(jobs.0.lock().fault.is_some());
    }

    #[test]
    fn after_a_fault_requests_are_refused_at_once_and_the_end_is_in_order() {
        for role in [Role::Server, Role::Window] {
            let r = Renderer::start(Shown::default(), role).unwrap();
            assert!(r.fault().is_none());
            r.request(view(), false, |_| panic!("out of range"));
            while r.fault().is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            let start = Instant::now();
            let e = r.draw(view()).err().unwrap().to_string();
            assert!(e.contains("out of range") && e.contains("saving"), "{e}");
            assert!(start.elapsed() < Duration::from_secs(1));
            assert!(r.close(Duration::from_secs(5)));
            let e = r.draw(view()).err().unwrap().to_string();
            assert_eq!(e, "the program is closing");
        }
    }

    #[test]
    fn a_projected_point_lies_on_the_ray_through_its_pixel() {
        let point = Vec3::new(12.0, 30.0, 2.0);
        for flat in [None, Some(80.0)] {
            let c = Camera {
                eye: Vec3::new(1., 2., 9.),
                at: Vec3::new(10., 40., 1.),
                fov: 50.,
                flat,
            };
            let (x, y, _) = c.project(point, 800., 600.).unwrap();
            let (from, dir) = c.ray(x, y, 800., 600.);
            assert!((point - from).cross(dir).length() < 0.01, "{flat:?}");
        }
    }
}
