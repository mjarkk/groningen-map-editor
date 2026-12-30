use std::ffi::{CStr, c_int, c_void};
use std::ptr::null_mut;

use objc2_metal::MTLDevice as _;

use super::card::Memory;

pub fn memory(adapter: &wgpu::Adapter) -> Option<Memory> {
    // Sound: only reads from the driver, and the card lives as long as the adapter.
    let hal = unsafe { adapter.as_hal::<wgpu::hal::api::Metal>()? };
    let card = hal.raw_device();
    let ours = card.currentAllocatedSize() as u64;
    let most = card.recommendedMaxWorkingSetSize();
    let budget = most.saturating_sub(ours);
    if !card.hasUnifiedMemory() {
        return Some(Memory {
            total: most,
            free: budget,
            ours,
        });
    }
    // Metal counts only this program, while every program takes from the same memory.
    let total: u64 = number(c"hw.memsize")?;
    let percent: u32 = number(c"kern.memorystatus_level")?;
    Some(Memory {
        total,
        free: budget.min(total / 100 * u64::from(percent)),
        ours,
    })
}

fn number<T: bytemuck::Pod>(name: &CStr) -> Option<T> {
    let mut value = T::zeroed();
    let mut size = size_of::<T>();
    // Sound: the system writes at most `size` bytes, and any bytes are a valid number.
    let failed = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &mut size,
            null_mut(),
            0,
        )
    };
    (failed == 0 && size == size_of::<T>()).then_some(value)
}

/// File names of the running programs of this user, as they were started: Wine and CrossOver put the Windows program there,
/// while the system itself only knows their loader.
pub fn programs() -> Vec<String> {
    let mut ids = vec![0 as c_int; 16_384];
    let bytes = size_of_val(&ids[..]) as c_int;
    // Sound: the system writes at most `bytes`.
    let count = unsafe { libc::proc_listallpids(ids.as_mut_ptr().cast(), bytes) };
    ids.truncate(count.max(0) as usize);
    let most: c_int = number(c"kern.argmax").unwrap_or(1 << 20);
    let mut buffer = vec![0u8; most as usize];
    ids.into_iter()
        .filter_map(|id| {
            let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, id];
            let mut size = buffer.len();
            let to: *mut c_void = buffer.as_mut_ptr().cast();
            // Sound: the system writes at most `size` bytes.
            let failed =
                unsafe { libc::sysctl(name.as_mut_ptr(), 3, to, &mut size, null_mut(), 0) };
            (failed == 0).then(|| started_as(&buffer[..size]))?
        })
        .collect()
}

/// The system gives the number of arguments, the path of the program, zeros, and then the arguments.
fn started_as(data: &[u8]) -> Option<String> {
    let mut texts = data.get(4..)?.split(|b| *b == 0).filter(|t| !t.is_empty());
    let first = texts.nth(1)?;
    let name = first.rsplit(|b| matches!(b, b'/' | b'\\')).next()?;
    Some(String::from_utf8_lossy(name).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt as _;

    #[test]
    fn a_windows_program_goes_by_its_own_name() {
        let name = format!("Sleeper{}.x64.exe", std::process::id());
        let mut child = std::process::Command::new("/bin/sleep")
            .arg0(format!("C:\\Games\\Some Folder\\{name}"))
            .arg("30")
            .spawn()
            .unwrap();
        let found = programs().contains(&name);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(found);
    }
}
