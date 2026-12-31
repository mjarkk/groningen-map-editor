use std::ffi::CStr;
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
