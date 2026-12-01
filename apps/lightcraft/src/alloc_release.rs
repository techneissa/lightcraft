//! Give memory the system allocator keeps after frees back to the system
//! ([`lightcraft_engine::memory::set_release_hook`]). The platform call lives in
//! `lightcraft-sysmem`, the workspace's only crate allowed `unsafe`.

/// Install the allocator release hook and the OS memory-pressure listener.
pub fn install() {
    lightcraft_engine::memory::set_release_hook(release);
    lightcraft_sysmem::watch_memory_pressure(on_memory_pressure);
}

/// Warn: give back the GPU's recycled buffers and the allocator's free pages, which cost nothing to make again.
/// Critical: also let go of every AI model and cache not in use; the next mask loads its models again.
fn on_memory_pressure(level: lightcraft_sysmem::Pressure) {
    let freed = match level {
        lightcraft_sysmem::Pressure::Critical => lightcraft_engine::idle::release_all(),
        lightcraft_sysmem::Pressure::Warn => Vec::new(),
    };
    lightcraft_engine::gpu::trim_pool(0);
    release();
    log::info!("memory pressure ({level:?}): GPU pool and free pages given back; models released: {}", freed.join(", "));
}

fn release() {
    let _ = lightcraft_sysmem::release_free_memory();
}

/// Measured on macOS 27 only (no other version was tried): freed large blocks stay in the process's memory (up to
/// 2 GB: every raw decode's pixels) and `malloc_zone_pressure_relief` returns none of it. Starting with `MallocLargeCache=0`, which libmalloc reads
/// only at process start, hands them back at once. So the first start replaces itself with the same program and
/// arguments and that variable (same process, same window-server identity; no unsafe); the second start sees the
/// variable and goes on. There is no version check: on a macOS where pressure relief works the variable only turns
/// off libmalloc's cache of large blocks, which the render times did not show (a render of a 61 MP raw, interleaved
/// with and without it). `LIGHTCRAFT_KEEP_MALLOC_CACHE=1` keeps the allocator as it is (issue #304).
#[cfg(target_os = "macos")]
pub fn restart_without_large_cache() {
    use std::os::unix::process::CommandExt;
    if std::env::var_os("MallocLargeCache").is_some() || std::env::var_os("LIGHTCRAFT_KEEP_MALLOC_CACHE").is_some() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut args = std::env::args_os();
    let mut command = std::process::Command::new(exe);
    if let Some(name) = args.next() {
        command.arg0(name);
    }
    // (only returns when the program could not be started: this one goes on as it is)
    let _ = command.args(args).env("MallocLargeCache", "0").exec();
}

#[cfg(not(target_os = "macos"))]
pub fn restart_without_large_cache() {}
