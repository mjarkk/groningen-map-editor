//! Keeps the C library from holding on to memory that was given back.

/// Before the first other thread starts. Otherwise every thread gets a pool of its own of which freed parts stay in use, and after
/// the first large block that is freed, large blocks come from there too: 4 GB after half an hour of work.
pub fn limit_pools() {
    #[cfg(target_env = "gnu")]
    // Sound: only sets numbers of the allocator.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 8);
        // Such blocks go back to the system as soon as they are freed.
        libc::mallopt(libc::M_MMAP_THRESHOLD, 512 << 10);
    }
}

/// Gives free pages between used ones back to the system.
pub fn give_back() {
    #[cfg(target_env = "gnu")]
    // Sound: may be called at any time from any thread.
    unsafe {
        libc::malloc_trim(1 << 20);
    }
}
