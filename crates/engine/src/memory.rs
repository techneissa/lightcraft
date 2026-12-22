//! Memory accounting: what each cache holds, and what the catalog's records take beside them
//! (`library.memory`, and `ui.inspect` → `memory` with the frontend's own caches added).
//!
//! The numbers are the caches' own bookkeeping (pixels held), not the process's resident size: the
//! allocator keeps freed pages for reuse and the GPU driver maps device buffers, so `ps`/`time -l`
//! report more. A binary built with a heap profiler installs [`set_heap_stats`] (e.g.
//! `lightcraft-cli` with `--features dhat-heap`) to add live/peak heap bytes.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use serde::Serialize;

/// The memory budget: one number from which every cache's share is derived.
///
/// - half for the engine's caches (decoded sources and rendered previews), evicted least recently
///   used *across* them ([`crate::media::MediaCache`]);
/// - a quarter for the working memory of decodes in flight ([`work_gate`]);
/// - an eighth for the GPU renderer's pool of recycled buffers (trimmed when the app is idle).
///
/// Where the GPU can't say how much memory is free, one band of its noise reduction takes a quarter
/// (transient: a full-size render or export filters the frame in bands of that size).
///
/// The rest is headroom for what isn't cached (renders in progress, the UI's other memory). The
/// UI's own caches take shares of the budget on top of those, which may add up to more than the
/// budget: a quarter for the idle per-view stage caches and a quarter for the grid's thumbnail
/// textures (`ui.inspect` → `memory` reports both). The catalog is no cache: the budget doesn't
/// limit it, and [`MemoryReport::catalog`] reports it beside them. An export batch may, in
/// addition, hold up to twice the budget in photos rendering side by side ([`export_gate`]):
/// transient memory, given back when the batch ends. Default: a quarter of the machine's RAM
/// ([`total_ram`]: a container's or cgroup's memory limit when smaller), at most 1.5 GiB
/// (`LIGHTCRAFT_MEMORY_MB` overrides it).
pub fn default_budget() -> usize {
    if let Some(mb) = std::env::var("LIGHTCRAFT_MEMORY_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|m| *m >= 64) {
        return mb << 20;
    }
    budget_for(total_ram())
}

/// The automatic budget for `total` bytes the process may use: a quarter of it, at most 1.5 GiB
/// (1.5 GiB when unknown). No floor: under a small cgroup limit (128 MiB) a floor above the quarter
/// would let the caches alone outgrow the limit, and the kernel kills the process.
fn budget_for(total: Option<usize>) -> usize {
    let cap = 3usize << 29; // 1.5 GiB
    match total {
        // at least a byte: 0 means "not computed yet" to [`budget`]
        Some(ram) => (ram / 4).clamp(1, cap),
        None => cap,
    }
}

/// Memory the process may use (bytes), when the platform tells us without native calls: physical
/// RAM, held on Linux to the memory limit of the process's cgroup (a container, a Flatpak, a
/// systemd scope with `MemoryMax`, a CI runner) when that is smaller.
pub(crate) fn total_ram() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        lightcraft_sysmem::effective_total().map(|b| usize::try_from(b).unwrap_or(usize::MAX))
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/sysctl").args(["-n", "hw.memsize"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(target_os = "freebsd")]
    {
        let out = std::process::Command::new("/sbin/sysctl").args(["-n", "hw.physmem"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    {
        None
    }
}

/// Memory the system can give now without swapping (bytes), when the platform tells us without native calls: free and
/// reclaimable memory on Linux, held to the room left under the process's cgroup limit when that is smaller; the
/// installed memory elsewhere ([`total_ram`]; macOS compresses and purges memory, so "free" says little there). `None`
/// when it is not known: the caller then applies its own fallback bound.
pub(crate) fn available_ram() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        lightcraft_sysmem::available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        total_ram().map(|b| b as u64)
    }
}

static BUDGET: AtomicUsize = AtomicUsize::new(0);

/// The current budget (bytes).
pub fn budget() -> usize {
    match BUDGET.load(Ordering::Relaxed) {
        0 => {
            let b = default_budget();
            BUDGET.store(b, Ordering::Relaxed);
            apply(b);
            b
        }
        b => b,
    }
}

/// Back to the automatic budget ([`default_budget`], which may be under the 64 MiB an explicit
/// budget needs: a quarter of a small cgroup limit). Returns it.
pub fn reset_budget() -> usize {
    BUDGET.store(0, Ordering::Relaxed);
    budget()
}

/// Change the budget (bytes, at least 64 MiB) for the process: the decode gate and the GPU pool
/// follow at once; sessions apply their cache share with [`crate::Session::set_memory_budget`].
pub fn set_budget(bytes: usize) -> usize {
    let b = bytes.max(64 << 20);
    BUDGET.store(b, Ordering::Relaxed);
    apply(b);
    b
}

fn apply(b: usize) {
    if let Some(g) = GATE.get() {
        g.set_limit(b / 4);
    }
    if let Some(g) = EXPORT_GATE.get() {
        g.set_limit(export_share(b));
    }
    lightcraft_gpu::set_pool_limit((b / 8) as u64);
    lightcraft_gpu::set_band_budget((b / 4) as u64);
}

/// Share of the budget for the engine's caches.
pub fn cache_share(budget: usize) -> usize {
    budget / 2
}

struct GateState {
    held: u128,
    limit: usize,
    urgent_waiters: usize,
}

/// A weighted semaphore over bytes of working memory: [`WorkGate::acquire`] waits while other
/// holders already use the limit (one holder may always proceed, whatever its size).
pub struct WorkGate {
    /// Bytes held, the limit, and waiting interactive callers. Held is a `u128`: callers weigh
    /// work with saturating maths, so a permit may hold `usize::MAX`, and the exact total of
    /// several such permits still fits, so releasing one in any order leaves the others counted
    /// (issue #2576).
    state: Mutex<GateState>,
    cv: Condvar,
}

/// Bytes held from a [`WorkGate`] until dropped.
pub struct Permit<'a> {
    gate: &'a WorkGate,
    bytes: usize,
}

impl WorkGate {
    pub fn new(limit: usize) -> WorkGate {
        WorkGate { state: Mutex::new(GateState { held: 0, limit, urgent_waiters: 0 }), cv: Condvar::new() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_limit(&self, limit: usize) {
        self.lock().limit = limit;
        self.cv.notify_all();
    }

    /// Wake waiting threads (e.g. after a background job was promoted to interactive).
    pub fn wake_all(&self) {
        let _g = self.lock();
        self.cv.notify_all();
    }

    /// Bytes held now (at most `usize::MAX`) and the limit.
    pub fn usage(&self) -> (usize, usize) {
        let g = self.lock();
        (usize::try_from(g.held).unwrap_or(usize::MAX), g.limit)
    }

    /// Hold `bytes`, waiting until they fit (or nothing else is held). Even `usize::MAX` bytes on
    /// a gate whose limit is `usize::MAX` make the next holder wait.
    pub fn acquire(&self, bytes: usize) -> Permit<'_> {
        let mut g = self.lock();
        while (g.held > 0 && g.held.saturating_add(bytes as u128) > g.limit as u128) || (is_background() && g.urgent_waiters > 0) {
            let _wait = note_waiting();
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.held = g.held.saturating_add(bytes as u128);
        Permit { gate: self, bytes }
    }

    /// Hold `bytes` for the current thread: interactive threads (or background jobs promoted to
    /// interactive via [`promote_background`]) proceed without waiting; background threads wait
    /// until `bytes` fit and no interactive caller is queued ahead of them, giving up (`None`)
    /// once `stop` says so.
    pub fn acquire_for_current(&self, bytes: usize, stop: impl Fn() -> bool) -> Option<Permit<'_>> {
        let mut g = self.lock();
        while is_background() && ((g.held > 0 && g.held.saturating_add(bytes as u128) > g.limit as u128) || g.urgent_waiters > 0) {
            if stop() {
                return None;
            }
            let _wait = note_waiting();
            g = self.cv.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        }
        if is_background() && stop() {
            return None;
        }
        g.held = g.held.saturating_add(bytes as u128);
        Some(Permit { gate: self, bytes })
    }

    /// Hold `bytes` respecting the gate's memory limit even for interactive callers (e.g. Core
    /// Image macOS raw decodes), while letting interactive or promoted callers jump ahead of
    /// queued background work. Gives up (`None`) once `stop` says so.
    pub fn acquire_priority(&self, bytes: usize, stop: impl Fn() -> bool) -> Option<Permit<'_>> {
        let mut g = self.lock();
        let mut counted_urgent = false;
        loop {
            if stop() {
                if counted_urgent {
                    g.urgent_waiters -= 1;
                    if g.urgent_waiters == 0 {
                        self.cv.notify_all();
                    }
                }
                return None;
            }
            let urgent = !is_background();
            if urgent && !counted_urgent {
                g.urgent_waiters += 1;
                counted_urgent = true;
            }
            let fits = g.held == 0 || g.held.saturating_add(bytes as u128) <= g.limit as u128;
            if fits && (urgent || g.urgent_waiters == 0) {
                if counted_urgent {
                    g.urgent_waiters -= 1;
                    if g.urgent_waiters == 0 {
                        self.cv.notify_all();
                    }
                }
                g.held = g.held.saturating_add(bytes as u128);
                return Some(Permit { gate: self, bytes });
            }
            let _wait = note_waiting();
            g = self.cv.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// [`Self::acquire`] that gives up (`None`) once `stop` says so while it waits: a wait that may outlast the work's
    /// point. Work that fits at once is let in without asking `stop`.
    pub fn acquire_unless(&self, bytes: usize, stop: impl Fn() -> bool) -> Option<Permit<'_>> {
        let mut g = self.lock();
        let mut waited = false;
        while g.held > 0 && g.held.saturating_add(bytes as u128) > g.limit as u128 {
            if stop() {
                return None;
            }
            g = self.cv.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
            waited = true;
        }
        if waited && stop() {
            return None;
        }
        g.held = g.held.saturating_add(bytes as u128);
        Some(Permit { gate: self, bytes })
    }

    /// Hold `bytes` without waiting (interactive work): counted, so background work waits for it.
    pub fn acquire_urgent(&self, bytes: usize) -> Permit<'_> {
        let mut g = self.lock();
        g.held = g.held.saturating_add(bytes as u128);
        Permit { gate: self, bytes }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut g = self.gate.lock();
        g.held = g.held.saturating_sub(self.bytes as u128);
        drop(g);
        self.gate.cv.notify_all();
        // a decode's memory was just let go: the allocator keeps those pages, so they are asked back once quiet (#304)
        crate::idle::note_work();
    }
}

thread_local! {
    static BACKGROUND: Cell<bool> = const { Cell::new(false) };
    static URGENT_FLAG: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    static WAITING_FLAG: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    static STOP_FLAG: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Marks the current background job as parked on a gate/wait condition until dropped.
pub(crate) struct WaitingGuard(Option<Arc<AtomicBool>>);

impl Drop for WaitingGuard {
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

/// Note that the current thread is parked waiting (at [`work_gate`] or behind a gated decode)
/// until the returned guard is dropped.
pub(crate) fn note_waiting() -> WaitingGuard {
    let flag = WAITING_FLAG.with(|w| w.borrow().clone());
    if let Some(f) = &flag {
        f.store(true, Ordering::Release);
    }
    WaitingGuard(flag)
}

/// Run `f` as background work (grid thumbnails, neighbour prefetch): its decodes wait at the
/// [`work_gate`] while interactive work holds the memory.
pub fn in_background<R>(f: impl FnOnce() -> R) -> R {
    /// Puts the thread's flag back when `f` returns or unwinds: a pool worker that survives a panicking job must not
    /// run its next, interactive job as background work.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            BACKGROUND.with(|b| b.set(self.0));
        }
    }
    let _restore = Restore(BACKGROUND.with(|b| b.replace(true)));
    f()
}

/// Like [`in_background`], tracking whether the job is currently parked at a gate (`waiting`),
/// allowing [`promote_background`] on `urgent` to turn the running job interactive, and
/// [`stop_background`] on `stop` to cancel a wait at the gate.
pub fn in_background_tracked<R>(urgent: Arc<AtomicBool>, waiting: Arc<AtomicBool>, stop: Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    struct Restore(bool, Option<Arc<AtomicBool>>, Option<Arc<AtomicBool>>, Option<Arc<AtomicBool>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            BACKGROUND.with(|b| b.set(self.0));
            URGENT_FLAG.with(|u| *u.borrow_mut() = self.1.take());
            WAITING_FLAG.with(|w| *w.borrow_mut() = self.2.take());
            STOP_FLAG.with(|s| *s.borrow_mut() = self.3.take());
        }
    }
    let prev_bg = BACKGROUND.with(|b| b.replace(true));
    let prev_flag = URGENT_FLAG.with(|u| u.replace(Some(urgent)));
    let prev_wait = WAITING_FLAG.with(|w| w.replace(Some(waiting)));
    let prev_stop = STOP_FLAG.with(|s| s.replace(Some(stop)));
    let _restore = Restore(prev_bg, prev_flag, prev_wait, prev_stop);
    f()
}

/// Promote a background job running under [`in_background_tracked`] to interactive and wake
/// [`work_gate`] so it proceeds ahead of queued background work.
pub fn promote_background(urgent: &AtomicBool) {
    urgent.store(true, Ordering::Release);
    work_gate().wake_all();
}

/// Tell a background job running under [`in_background_tracked`] to stop and wake [`work_gate`]
/// so a job parked at the memory gate exits its wait immediately.
pub fn stop_background(stop: &AtomicBool) {
    stop.store(true, Ordering::Release);
    work_gate().wake_all();
}

/// Whether the current background job has been told to stop.
pub fn is_stopped() -> bool {
    STOP_FLAG.with(|s| s.borrow().as_ref().is_some_and(|f| f.load(Ordering::Acquire)))
}

/// Is this thread running background work ([`in_background`])?
pub fn is_background() -> bool {
    BACKGROUND.with(Cell::get) && !URGENT_FLAG.with(|u| u.borrow().as_ref().is_some_and(|f| f.load(Ordering::Acquire)))
}

/// The process-wide gate for decodes and import probes (limit: a quarter of the budget).
pub fn work_gate() -> &'static WorkGate {
    GATE.get_or_init(|| WorkGate::new(budget() / 4))
}

static GATE: OnceLock<WorkGate> = OnceLock::new();

/// The process-wide gate for the photos of an export batch rendering side by side
/// ([`crate::export::run_batch`]; limit: twice the budget). Separate from [`work_gate`], which the
/// decodes inside each export take: one gate held across the other's acquire could deadlock.
pub fn export_gate() -> &'static WorkGate {
    EXPORT_GATE.get_or_init(|| WorkGate::new(export_share(budget())))
}

fn export_share(budget: usize) -> usize {
    budget.saturating_mul(2)
}

static EXPORT_GATE: OnceLock<WorkGate> = OnceLock::new();

/// Entries and bytes held by one cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub count: usize,
    pub bytes: usize,
}

impl Usage {
    pub fn new(count: usize, bytes: usize) -> Usage {
        Usage { count, bytes }
    }
}

/// Heap bytes as counted by an instrumented allocator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeapUsage {
    /// Live heap bytes now.
    pub current: u64,
    /// Highest live heap bytes so far.
    pub peak: u64,
}

/// Device buffers of the GPU renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuUsage {
    /// Every device buffer that exists.
    pub allocated: u64,
    /// Of which recycled buffers waiting in the free pool.
    pub pooled: u64,
    /// Of which buffers released since their thread's last submit.
    pub retired: u64,
    /// The most device bytes allocated at once since launch.
    pub peak: u64,
}

/// What the engine's caches hold, and what the catalog's records take beside them.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryReport {
    /// Decoded thumbnail-level sources (≤ 512 px, linear float).
    pub thumb_sources: Usage,
    /// Decoded preview-level sources (≤ 2560 px, linear float) of the current and prefetched photos.
    pub preview_sources: Usage,
    /// The last full-resolution original (exports, 1:1).
    pub full_source: Usage,
    /// Rendered thumbnails and view renders (8-bit) in memory.
    pub rendered: Usage,
    /// Sum of the above.
    pub engine_bytes: usize,
    pub gpu: GpuUsage,
    /// The memory budget (see [`budget`]) and the engine caches' share of it.
    pub budget: usize,
    pub cache_budget: usize,
    /// Working memory of decodes / probes in flight and its limit ([`work_gate`]).
    pub work_bytes: usize,
    pub work_limit: usize,
    /// The photos the catalog holds, and the least their records take, beside the caches: not in
    /// `engine_bytes`, and no share of the budget limits it. The strings and lists a record owns
    /// come on top of the fixed part counted here ([`catalog_usage`]).
    pub catalog: Usage,
    /// Live/peak heap when the binary counts allocations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap: Option<HeapUsage>,
}

static HEAP: OnceLock<fn() -> HeapUsage> = OnceLock::new();
static RELEASE: OnceLock<fn()> = OnceLock::new();

/// Install a hook that hands memory the allocator keeps after frees back to the system (first
/// call wins). The macOS allocator keeps freed large blocks resident (reusable, but counted in
/// the resident size) until the system runs short; the apps install
/// `malloc_zone_pressure_relief` so the resident size follows what is actually held.
pub fn set_release_hook(f: fn()) {
    let _ = RELEASE.set(f);
}

/// Return freed memory to the system now (after large temporaries were dropped: a decode, an
/// import). No-op without a hook.
pub fn release() {
    if let Some(f) = RELEASE.get() {
        f();
    }
}

/// Install the heap counter of an instrumented binary (first call wins).
pub fn set_heap_stats(f: fn() -> HeapUsage) {
    let _ = HEAP.set(f);
}

/// Live/peak heap bytes, when the binary installed a counter.
pub fn heap_stats() -> Option<HeapUsage> {
    HEAP.get().map(|f| f())
}

/// The GPU renderer's device buffers.
pub fn gpu_usage() -> GpuUsage {
    let g = lightcraft_gpu::memory();
    GpuUsage { allocated: g.allocated, pooled: g.pooled, retired: g.retired, peak: g.peak }
}

/// What the catalog's `photos` records take at least: each one's fixed part, the [`lightcraft_catalog::Photo`]
/// and the counts of the `Arc` it lives in. Counting the strings and lists they own would walk the
/// whole catalog, which takes seconds in a library of a million photos.
pub fn catalog_usage(photos: usize) -> Usage {
    const RECORD: usize = std::mem::size_of::<lightcraft_catalog::Photo>() + 2 * std::mem::size_of::<usize>();
    Usage::new(photos, photos.saturating_mul(RECORD))
}

impl crate::Session {
    /// What the engine's caches hold now.
    pub fn memory_report(&self) -> MemoryReport {
        let (thumb_sources, preview_sources, full_source) = self.media.usage();
        let (n, b) = self.media.rendered.mem_usage();
        let rendered = Usage::new(n, b);
        MemoryReport {
            thumb_sources,
            preview_sources,
            full_source,
            rendered,
            engine_bytes: thumb_sources.bytes + preview_sources.bytes + full_source.bytes + rendered.bytes,
            gpu: gpu_usage(),
            budget: budget(),
            cache_budget: self.media.budget(),
            work_bytes: work_gate().usage().0,
            work_limit: work_gate().usage().1,
            catalog: catalog_usage(self.catalog.len()),
            heap: heap_stats(),
        }
    }

    /// Set the memory budget (bytes; process-wide) and apply this session's cache share.
    pub fn set_memory_budget(&mut self, bytes: usize) -> usize {
        let b = set_budget(bytes);
        self.media.set_budget(cache_share(b));
        b
    }

    /// [`reset_budget`] for the process, and this session's cache share with it.
    pub fn reset_memory_budget(&mut self) -> usize {
        let b = reset_budget();
        self.media.set_budget(cache_share(b));
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inside a container or a systemd scope with `MemoryMax`, the budget is sized from the limit,
    /// not the machine's RAM (#3072).
    #[test]
    #[cfg(target_os = "linux")]
    fn total_ram_honours_the_cgroup_limit() {
        let ram = total_ram().unwrap();
        let info = std::fs::read_to_string("/proc/meminfo").unwrap();
        let physical = lightcraft_sysmem::limits::meminfo_bytes(&info, "MemTotal").unwrap();
        assert!(ram as u64 <= physical);
        let Some(limit) = lightcraft_sysmem::limits::cgroup_memory().limit else {
            lightcraft_testkit::skip!(System, "no cgroup memory limit on this process (run it under `systemd-run --user --scope -p MemoryMax=2G`)");
            return;
        };
        assert!(ram as u64 <= limit, "total_ram {ram} above the cgroup limit {limit}");
    }

    /// The budget stays a quarter of a small limit, not raised to a floor above it (#3072).
    #[test]
    fn the_budget_is_a_quarter_of_the_total_at_most_1_5_gib() {
        const MIB: usize = 1 << 20;
        assert_eq!(budget_for(Some(128 * MIB)), 32 * MIB, "a 128 MiB cgroup limit");
        assert_eq!(budget_for(Some(512 * MIB)), 128 * MIB);
        // 4 GiB and up don't fit a 32-bit usize (wasm32)
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(budget_for(Some(4096 * MIB)), 1024 * MIB);
            assert_eq!(budget_for(Some(64 * 1024 * MIB)), 1536 * MIB, "capped");
        }
        assert_eq!(budget_for(None), 1536 * MIB, "unknown");
        assert_eq!(budget_for(Some(0)), 1, "never the 0 that means not computed");
    }

    /// Automatic (`app.memoryBudget {mb: 0}`) goes back to the default budget, which under a cgroup
    /// limit below 256 MiB is less than the 64 MB an explicit budget needs (#3072).
    #[test]
    fn mb_0_goes_back_to_the_automatic_budget() {
        let mut s = crate::Session::new();
        let r = s.execute("app.memoryBudget", &serde_json::json!({"mb": 0}));
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(budget(), default_budget());
        assert!(s.execute("app.memoryBudget", &serde_json::json!({"mb": 32})).is_err(), "an explicit budget is still at least 64 MB");
    }
}

#[cfg(test)]
mod background_flag_tests {
    use super::*;

    /// A pool worker survives a panicking background job (#227); its next job must not run as background work.
    #[test]
    fn a_panicking_background_job_leaves_the_thread_interactive() {
        let r = std::panic::catch_unwind(|| in_background(|| panic!("a background job failed")));
        assert!(r.is_err());
        assert!(!is_background());
    }

    #[test]
    fn promoting_a_waiting_background_job_wakes_it_past_the_gate() {
        let gate = Arc::new(WorkGate::new(100));
        let held = gate.acquire(100);
        let urgent = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (got_tx, got_rx) = std::sync::mpsc::channel();
        let g = gate.clone();
        let u = urgent.clone();
        let w = waiting.clone();
        let s = stop.clone();
        let t = std::thread::spawn(move || {
            in_background_tracked(u, w, s, || {
                let _ = entered_tx.send(());
                let _p = g.acquire_for_current(100, is_stopped).expect("not stopped");
                let _ = got_tx.send(!is_background());
            });
        });
        entered_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !waiting.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(waiting.load(Ordering::Acquire), "tracked as waiting while parked on gate");
        urgent.store(true, Ordering::Release);
        gate.wake_all();
        assert!(got_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), "promoted waiter bypasses gate");
        drop(held);
        t.join().unwrap();
        assert!(!waiting.load(Ordering::Acquire), "waiting flag cleared after acquiring permit");
    }

    #[test]
    fn stopping_a_waiting_background_job_exits_the_gate() {
        for use_priority in [false, true] {
            let gate = Arc::new(WorkGate::new(100));
            let held = gate.acquire(100);
            let urgent = Arc::new(AtomicBool::new(false));
            let waiting = Arc::new(AtomicBool::new(false));
            let stop = Arc::new(AtomicBool::new(false));
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let g = gate.clone();
            let u = urgent.clone();
            let w = waiting.clone();
            let s = stop.clone();
            let t = std::thread::spawn(move || {
                in_background_tracked(u, w, s, || {
                    let permit = if use_priority { g.acquire_priority(100, is_stopped) } else { g.acquire_for_current(100, is_stopped) };
                    let _ = done_tx.send(permit.is_none());
                });
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !waiting.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            assert!(waiting.load(Ordering::Acquire), "parked at gate (priority={use_priority})");
            stop.store(true, Ordering::Release);
            gate.wake_all();
            assert!(done_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), "exited gate without permit (priority={use_priority})");
            drop(held);
            t.join().unwrap();
            assert!(!waiting.load(Ordering::Acquire), "waiting flag cleared");
        }
    }

    #[test]
    fn acquire_priority_lets_interactive_waiter_go_before_background_waiter() {
        let gate = Arc::new(WorkGate::new(100));
        let held = gate.acquire(100);
        let order = Arc::new(Mutex::new(Vec::new()));
        let (bg_started_tx, bg_started_rx) = std::sync::mpsc::channel();
        let (fg_started_tx, fg_started_rx) = std::sync::mpsc::channel();
        let (fg_done_tx, fg_done_rx) = std::sync::mpsc::channel();

        let g1 = gate.clone();
        let o1 = order.clone();
        let bg = std::thread::spawn(move || {
            in_background(|| {
                let _ = bg_started_tx.send(());
                let _p = g1.acquire_priority(100, || false).expect("not stopped");
                o1.lock().unwrap().push("bg");
            });
        });
        bg_started_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();

        let g2 = gate.clone();
        let o2 = order.clone();
        let fg = std::thread::spawn(move || {
            let _ = fg_started_tx.send(());
            let _p = g2.acquire_priority(100, || false).expect("not stopped");
            o2.lock().unwrap().push("fg");
            let _ = fg_done_tx.send(());
        });
        fg_started_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        // Wait until the interactive thread is registered as an urgent waiter.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while gate.lock().urgent_waiters == 0 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(gate.lock().urgent_waiters, 1);

        drop(held);
        fg_done_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        fg.join().unwrap();
        bg.join().unwrap();
        assert_eq!(*order.lock().unwrap(), vec!["fg", "bg"]);
    }
}
