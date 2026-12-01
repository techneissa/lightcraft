//! Give memory the system allocator keeps after frees back to the operating system.
//!
//! macOS's allocator keeps freed large blocks mapped as "reusable": they no longer count in the
//! process's memory footprint but stay in its resident size until the system runs short. After a
//! raw decode (hundreds of MB of temporaries) that made the resident size climb towards the sum of
//! everything ever decoded. `malloc_zone_pressure_relief` (libSystem) returns those pages now.
//! Elsewhere (glibc, Windows) blocks this large are unmapped when freed: nothing to do.
//!
//! This is LightCraft's only crate allowed `unsafe` (one FFI call, in `macos`). Its API is safe,
//! and on failure or on other platforms it simply releases nothing.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

/// Return free allocator pages to the system. Returns the number of bytes released (always 0 on
/// platforms where freed large blocks are already unmapped). Safe to call at any time, from any
/// thread.
pub fn release_free_memory() -> usize {
    #[cfg(target_os = "macos")]
    {
        macos::release()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// How short of memory the system says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressure {
    /// Memory is getting short: let go of what is cheap to make again.
    Warn,
    /// Memory is critically short: let go of everything idle.
    Critical,
}

/// Install a process-wide listener that calls `on_pressure` when the OS reports memory pressure
/// (warning or critical). Only the first call takes effect; returns `true` when a listener is
/// active on this platform (`false` on platforms without one, or if already installed).
pub fn watch_memory_pressure(on_pressure: fn(Pressure)) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::watch_memory_pressure(on_pressure)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = on_pressure;
        false
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    const DISPATCH_MEMORYPRESSURE_WARN: usize = 0x02;
    const DISPATCH_MEMORYPRESSURE_CRITICAL: usize = 0x04;
    const DISPATCH_QUEUE_PRIORITY_DEFAULT: isize = 0;

    static HANDLER: OnceLock<fn(super::Pressure)> = OnceLock::new();

    unsafe extern "C" {
        /// libSystem malloc: release free memory of `zone` (all zones when null) back to the
        /// system, up to `goal` bytes (0 = as much as possible). Returns the bytes released.
        fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;

        static _dispatch_source_type_memorypressure: c_void;
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
        fn dispatch_source_create(kind: *const c_void, handle: usize, mask: usize, queue: *mut c_void) -> *mut c_void;
        fn dispatch_source_set_event_handler_f(source: *mut c_void, handler: extern "C" fn(*mut c_void));
        fn dispatch_resume(object: *mut c_void);
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_source_get_data(source: *mut c_void) -> usize;
    }

    /// `source`: the memory-pressure source itself (its context, set when it was made).
    extern "C" fn handle_pressure(source: *mut c_void) {
        // SAFETY: `source` is the dispatch source this handler was set on (its context is itself, set before
        // `dispatch_resume`, and it lives for the process), so reading its pending data is valid here.
        let flags = unsafe { dispatch_source_get_data(source) };
        let level = if flags & DISPATCH_MEMORYPRESSURE_CRITICAL != 0 {
            super::Pressure::Critical
        } else if flags & DISPATCH_MEMORYPRESSURE_WARN != 0 {
            super::Pressure::Warn
        } else {
            return;
        };
        if let Some(f) = HANDLER.get() {
            let f = *f;
            let _ = std::panic::catch_unwind(move || f(level));
        }
    }

    pub fn release() -> usize {
        // SAFETY: `malloc_zone_pressure_relief` is a documented, thread-safe libSystem function
        // (malloc/malloc.h). A null zone means "every zone" and a goal of 0 means "as much as
        // possible". It only returns already-free pages to the system: it reads and writes no
        // memory we own, takes no pointers we must keep alive, and has no failure mode beyond
        // releasing 0 bytes.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) }
    }

    pub fn watch_memory_pressure(on_pressure: fn(super::Pressure)) -> bool {
        if HANDLER.set(on_pressure).is_err() {
            return false;
        }
        // SAFETY: GCD's memory-pressure dispatch source is a documented libSystem API
        // (<dispatch/source.h>, macOS 10.9+). `dispatch_get_global_queue` returns a static
        // process-wide concurrent queue; `dispatch_source_create` with
        // `_dispatch_source_type_memorypressure` returns a retained source (or null on failure,
        // checked below). Its context is the source itself, which `handle_pressure` (an
        // `extern "C"` function that catches panics) reads the pressure level from. The source is
        // intentionally kept alive for the process's lifetime via `dispatch_resume`.
        unsafe {
            let queue = dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT, 0);
            let source = dispatch_source_create(
                std::ptr::addr_of!(_dispatch_source_type_memorypressure),
                0,
                DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL,
                queue,
            );
            if source.is_null() {
                return false;
            }
            dispatch_set_context(source, source);
            dispatch_source_set_event_handler_f(source, handle_pressure);
            dispatch_resume(source);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::release_free_memory;

    #[test]
    fn releasing_with_nothing_freed_is_harmless() {
        // Twice in a row: the second call usually has nothing left to release.
        let _ = release_free_memory();
        let _ = release_free_memory();
    }

    #[test]
    fn freed_large_blocks_can_be_released_and_memory_stays_usable() {
        // Allocate and free well over the allocator's large-block threshold, then release.
        let blocks: Vec<Vec<u8>> = (0..8).map(|i| vec![i as u8; 16 << 20]).collect();
        let sum: u64 = blocks.iter().map(|b| u64::from(b[b.len() - 1])).sum();
        assert_eq!(sum, (0..8u64).sum());
        drop(blocks);
        let released = release_free_memory();
        if cfg!(not(target_os = "macos")) {
            assert_eq!(released, 0);
        }
        // The allocator must still work normally afterwards.
        let again = vec![7u8; 16 << 20];
        assert_eq!(again[again.len() - 1], 7);
    }

    #[test]
    fn concurrent_calls_are_safe() {
        let handles: Vec<_> = (0..4).map(|_| std::thread::spawn(release_free_memory)).collect();
        for h in handles {
            assert!(h.join().is_ok());
        }
    }
}
