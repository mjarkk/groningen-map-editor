//! The graphics card and its memory. The desktop, the game and any number of copies of this program share one card, and a full one
//! freezes the whole desktop. So every program looks at what is really free before it loads something.

use std::fs::{self, File};
use std::path::PathBuf;
#[cfg(not(target_os = "macos"))]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;

use crate::system::is_running;

const MB: u64 = 1 << 20;
const MACOS: bool = cfg!(target_os = "macos");
const LINUX: bool = cfg!(target_os = "linux");
/// Stays free for the desktop. More with a server than with the window, so that servers give way first.
const RESERVE_WINDOW: u64 = 2000 * MB;
const RESERVE_SERVER: u64 = 3000 * MB;
/// The window takes as much as leaves enough for others: so much, when so much stays free.
const STEPS: [(u64, u64); 4] = [
    (3000 * MB, 4000 * MB),
    (2250 * MB, 3250 * MB),
    (1500 * MB, 2500 * MB),
    (1000 * MB, 2000 * MB),
];
/// From here on nothing has to go soon.
pub const PLENTY: u64 = 2250 * MB;
const MOST_SERVER: u64 = 900 * MB;
/// The window while the game runs; servers get nothing then.
const MOST_BESIDE_GAME: u64 = 450 * MB;
/// With this the window still draws most of what it shows, with coarser textures.
const LEAST: u64 = 350 * MB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Goes before servers.
    Window,
    /// Keeps memory between pictures only when no other server does, and gives its memory back when nobody asks for pictures.
    Server,
}

/// Bytes, as the driver counts them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    /// Not used by any program.
    pub free: u64,
    pub ours: u64,
}

impl std::fmt::Display for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "video memory: {} MB of this program, {} MB of all programs, {} MB free of {}",
            self.ours / MB,
            (self.total - self.free) / MB,
            self.free / MB,
            self.total / MB
        )
    }
}

pub struct Card {
    pub adapter: wgpu::Adapter,
    /// Whether the driver tells how much memory is free. Its list of what it can is long, and every picture asks.
    #[cfg(not(target_os = "macos"))]
    tells: OnceLock<bool>,
}

impl Card {
    /// Takes no video memory yet. Only the window gets the real card: tests and copies that ended while they were drawing are
    /// thought to have hung the driver, and with it the whole computer (28 Dec 2026). They draw on the processor.
    /// Only Linux has a driver for that, so elsewhere everybody gets the real card.
    pub fn find(role: Role) -> Result<Self> {
        let on_processor = role == Role::Server && LINUX;
        if on_processor {
            only_processor()?;
        }
        let mut options = wgpu::InstanceDescriptor::new_without_display_handle();
        options.backends = match MACOS {
            true => wgpu::Backends::METAL,
            false => wgpu::Backends::VULKAN,
        };
        // The last safety net, when others fill the card while a picture is being made.
        options.memory_budget_thresholds.for_resource_creation = Some(95);
        let instance = wgpu::Instance::new(options);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| anyhow!("no usable graphics card: {e}"))?;
        if on_processor && adapter.get_info().device_type != wgpu::DeviceType::Cpu {
            bail!("a server draws on the processor only, and the driver for that did not start");
        }
        Ok(Self {
            adapter,
            #[cfg(not(target_os = "macos"))]
            tells: OnceLock::new(),
        })
    }

    /// None when the driver cannot tell.
    pub fn memory(&self) -> Option<Memory> {
        if self.adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            return None;
        }
        #[cfg(target_os = "macos")]
        return super::macos::memory(&self.adapter);
        #[cfg(not(target_os = "macos"))]
        vulkan_memory(&self.adapter, &self.tells)
    }
}

#[cfg(not(target_os = "macos"))]
fn vulkan_memory(adapter: &wgpu::Adapter, tells: &OnceLock<bool>) -> Option<Memory> {
    use ash::vk;
    // Sound: only reads from the driver, and the instance and the card live as long as the adapter.
    unsafe {
        let hal = adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
        let instance = hal.shared_instance().raw_instance();
        let card = hal.raw_physical_device();
        let tells = tells.get_or_init(|| {
            let known = instance.enumerate_device_extension_properties(card).unwrap_or_default();
            let name = ash::ext::memory_budget::NAME;
            known.iter().any(|e| e.extension_name_as_c_str() == Ok(name))
        });
        if !tells {
            return None;
        }
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut all = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
        instance.get_physical_device_memory_properties2(card, &mut all);
        let heaps = all.memory_properties;
        let heaps = &heaps.memory_heaps[..heaps.memory_heap_count as usize];
        // Small extra heaps are windows on the same memory.
        let (i, heap) = heaps
            .iter()
            .enumerate()
            .filter(|(_, h)| h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
            .max_by_key(|(_, h)| h.size)?;
        // The budget is what this program could have: what is free and what it has.
        Some(Memory {
            total: heap.size,
            free: budget.heap_budget[i].saturating_sub(budget.heap_usage[i]),
            ours: budget.heap_usage[i],
        })
    }
}

/// Lets this process load no other Vulkan driver than Mesa's lavapipe. The driver of the real card is not even opened.
fn only_processor() -> Result<()> {
    static DONE: std::sync::Once = std::sync::Once::new();
    let arch = std::env::consts::ARCH;
    let names = [format!("lvp_icd.{arch}.json"), "lvp_icd.json".to_owned()];
    let driver = ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"]
        .iter()
        .flat_map(|d| names.iter().map(move |n| PathBuf::from(d).join(n)))
        .find(|f| f.is_file())
        .context(
            "a server draws with lavapipe, which is not installed (Fedora: mesa-vulkan-drivers)",
        )?;
    let half = std::thread::available_parallelism().map_or(4, |n| n.get().div_ceil(2));
    // Sound: servers and tests read no environment from C while the drawing thread starts its first card.
    DONE.call_once(|| unsafe {
        std::env::set_var("VK_DRIVER_FILES", driver);
        std::env::remove_var("VK_ICD_FILENAMES");
        std::env::set_var("LP_NUM_THREADS", half.min(16).to_string());
    });
    Ok(())
}

/// Is BeamNG running? Looked up at most every two seconds.
pub fn game_runs() -> bool {
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let look = || programs().iter().any(|p| p.starts_with("BeamNG"));
    let mut last = LAST.lock();
    let Some((at, runs)) = *last else {
        let runs = look();
        *last = Some((Instant::now(), runs));
        return runs;
    };
    match at.elapsed().as_secs() {
        0..2 => runs,
        // It takes some milliseconds, which shows while somebody moves through the map. So the next one who asks gets the answer.
        2..10 => {
            *last = Some((Instant::now(), runs));
            std::thread::spawn(move || {
                let runs = look();
                *LAST.lock() = Some((Instant::now(), runs));
            });
            runs
        }
        _ => {
            let runs = look();
            *last = Some((Instant::now(), runs));
            runs
        }
    }
}

#[cfg(target_os = "macos")]
use super::macos::programs;

#[cfg(windows)]
use crate::system::programs;

#[cfg(not(any(target_os = "macos", windows)))]
fn programs() -> Vec<String> {
    let all = fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter_map(|e| fs::read_to_string(e.path().join("comm")).ok())
        .collect()
}

/// How much this program may take.
pub struct Share {
    role: Role,
    /// For tests: never more than this.
    most: Option<u64>,
    /// Tells the other servers that this one uses the card.
    sign: Option<PathBuf>,
}

fn folder() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let dir = base.join("groningen-map-editor-servers");
    fs::create_dir_all(&dir).with_context(|| format!("cannot make {}", dir.display()))?;
    Ok(dir)
}

impl Share {
    pub fn new(role: Role) -> Self {
        let most = std::env::var("AGENTIC_VIDEO_MB").ok();
        Self {
            role,
            most: most.and_then(|m| m.parse::<u64>().ok()).map(|m| m * MB),
            sign: None,
        }
    }

    pub fn reserve(&self) -> u64 {
        match self.role {
            Role::Window => RESERVE_WINDOW,
            Role::Server => RESERVE_SERVER,
        }
    }

    /// One server at a time loads and draws, so that ten of them do not all count on the same free memory. Holds until it is
    /// dropped. The window never waits for a server.
    pub fn turn(&self) -> Result<Option<File>> {
        if self.role == Role::Window {
            return Ok(None);
        }
        let file = File::create(folder()?.join("turn"))?;
        let start = Instant::now();
        while file.try_lock().is_err() {
            if start.elapsed() > Duration::from_secs(45) {
                bail!("other servers of this program keep the graphics card busy; try again later");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(Some(file))
    }

    pub fn arrive(&mut self) -> Result<()> {
        if self.role == Role::Server && self.sign.is_none() {
            let sign = folder()?.join(std::process::id().to_string());
            fs::write(&sign, "")?;
            self.sign = Some(sign);
        }
        Ok(())
    }

    pub fn leave(&mut self) {
        if let Some(sign) = self.sign.take() {
            fs::remove_file(sign).ok();
        }
    }

    /// Only one server keeps its memory between pictures, and only one draws at a time. So all of them together never have more
    /// than two shares, and each picture can still be drawn in full.
    pub fn keeps(&self) -> bool {
        if self.role == Role::Window {
            return true;
        }
        let signs = folder().and_then(|d| Ok(fs::read_dir(d)?));
        for f in signs.into_iter().flatten().flatten() {
            let name = f.file_name();
            let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            if !is_running(pid) {
                fs::remove_file(f.path()).ok();
            } else if pid != std::process::id() {
                return false;
            }
        }
        true
    }

    /// Bytes this program may have in all.
    pub fn allowed(&self, now: Option<Memory>) -> u64 {
        let most = self.most.unwrap_or(u64::MAX);
        allowed(self.role, now, game_runs()).min(most)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.leave();
    }
}

fn allowed(role: Role, now: Option<Memory>, beside_game: bool) -> u64 {
    let (reserve, most) = match (role, beside_game) {
        (Role::Window, false) => {
            let have = now.map_or(u64::MAX, |n| n.ours + n.free);
            let step = STEPS.iter().find(|(take, leave)| have >= take + leave);
            (RESERVE_WINDOW, step.unwrap_or(&STEPS[3]).0)
        }
        // The game fills the card as far as it likes; what it leaves is not for this program.
        (Role::Window, true) => (RESERVE_WINDOW, MOST_BESIDE_GAME),
        (Role::Server, true) => return 0,
        (Role::Server, false) => (RESERVE_SERVER, MOST_SERVER),
    };
    let Some(now) = now else { return most };
    let have = now.ours + now.free;
    let room = have.saturating_sub(reserve);
    // The window keeps working a while longer: a coarse picture tells more than none.
    let room = match role {
        Role::Window if have > LEAST + reserve / 4 => room.max(LEAST),
        _ => room,
    };
    room.min(most)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_give_way_first() {
        let card = |free, ours| {
            Some(Memory {
                total: 16_000 * MB,
                free: free * MB,
                ours: ours * MB,
            })
        };
        let (window, server) = (Role::Window, Role::Server);
        assert_eq!(allowed(window, card(9000, 0), false), 3000 * MB);
        assert_eq!(allowed(window, card(4000, 3000), false), 3000 * MB);
        assert_eq!(allowed(window, card(6900, 0), false), 2250 * MB);
        assert_eq!(allowed(window, card(2000, 2000), false), 1500 * MB);
        assert_eq!(allowed(window, card(2600, 0), false), 600 * MB);
        assert_eq!(allowed(server, card(9000, 0), false), MOST_SERVER);
        // Too little for everybody: what a server has must go, the window goes on with little.
        assert_eq!(allowed(server, card(1200, 600), false), 0);
        assert_eq!(allowed(window, card(1200, 600), false), LEAST);
        assert_eq!(allowed(window, card(300, 100), false), 0);
        assert_eq!(allowed(server, card(2600, 600), false), 200 * MB);
        assert_eq!(allowed(server, card(9000, 0), true), 0);
        assert_eq!(allowed(window, card(9000, 0), true), MOST_BESIDE_GAME);
    }
}
