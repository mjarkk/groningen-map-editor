//! What differs between Linux, macOS and Windows below the window: processes, signals, rights on files and messages to the person. What the
//! graphics card says is in `render/card.rs`.

#[cfg_attr(unix, path = "system/unix.rs")]
#[cfg_attr(windows, path = "system/windows.rs")]
mod os;

pub use os::{
    Leash, allow_to_run, alone, confined, create_private, end_now, is_running, look_for_terminal, notify, on_end, replace_by,
};

#[cfg(windows)]
pub use os::{programs, wait_for_the_one_before, without_terminal};
