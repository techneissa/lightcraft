//! The fork's additions to `pool.rs`.

use std::hash::Hash;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::{Entry, Job, JobPool, Queue, Shared};

/// What a slot gets instead of a result when its job panics: the result of a failed job, given the
/// panic's message (see [`JobPool::submit_or`]).
pub type Failure<R> = Box<dyn FnOnce(String) -> R + Send>;

/// Work a job leaves for after its result is handed over ([`JobPool::submit_or_then`]).
pub type Then = Box<dyn FnOnce() + Send>;

impl<S: Copy + Eq + Hash, R> Queue<S, R> {
    /// `slot` has no running job any more: whether a job was waiting for it and may start now.
    pub(super) fn free(&mut self, slot: S) -> bool {
        self.busy.remove(&slot);
        let Some(order) = self.pending.get(&slot).map(Entry::order) else { return false };
        self.ready.insert(order, slot);
        true
    }
}

impl<S: Copy + Eq + Hash + Send + 'static, R: Send + 'static> JobPool<S, R> {
    /// [`Self::submit`], and if `job` panics the slot still gets a result: `fail(message)` is sent
    /// under the same slot and key, so whoever waits for the job learns it failed instead of
    /// waiting for ever. The worker lives on and the slot is free for its next job.
    pub fn submit_or(&mut self, slot: S, key: u64, priority: u32, job: Job<R>, fail: Failure<R>) {
        self.queue_job(slot, key, priority, job, Some(fail), None);
    }

    /// [`Self::submit_or`] for a job that leaves work for after its result: `then_of` takes that work out of the
    /// result, and the worker runs it once the result is handed over, before it takes another job (a grid thumbnail
    /// shown at once, and the photo's view preview made from the same decode after it). A panic in it is logged.
    pub fn submit_or_then(&mut self, slot: S, key: u64, priority: u32, job: Job<R>, fail: Failure<R>, then_of: fn(&mut R) -> Option<Then>) {
        self.queue_job(slot, key, priority, job, Some(fail), Some(then_of));
    }

    /// Let the job running for `slot` go on without its slot: the slot's next job starts at once beside it, instead of
    /// waiting for it to end, and its result is dropped when it does. For a job whose result nobody will use, told to
    /// stop by its caller, that can't stop until it reaches its next check (a decode in progress). At most `most` let go
    /// of are running at once, so stepping fast can't pile them up. Whether one was let go of (not: no job of `slot` is
    /// running, or `most` already are).
    pub fn release_running(&self, slot: S, most: usize) -> bool {
        {
            let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            let mut released = self.shared.released.lock().unwrap_or_else(|e| e.into_inner());
            let Some(&run) = queue.busy.get(&slot) else { return false };
            if released.len() >= most {
                return false;
            }
            released.push(run);
            queue.free(slot);
        }
        self.shared.cv.notify_all();
        true
    }

    /// Jobs let go of ([`Self::release_running`]) still running.
    pub fn released_running(&self) -> usize {
        self.shared.released.lock().map(|r| r.len()).unwrap_or(0)
    }
}

/// Run `job`; a panic is its failure: `fail`'s result (none without one, or when that panics too).
/// On wasm32 (built with `panic = "abort"`) nothing can be caught and this just runs the job.
pub(super) fn run_guarded<R>(job: Job<R>, fail: Option<Failure<R>>) -> Option<R> {
    let payload = match catch_unwind(AssertUnwindSafe(job)) {
        Ok(result) => return Some(result),
        Err(payload) => payload,
    };
    let message = format!("a job panicked: {}", panic_message(payload.as_ref()));
    // (a job with a fallback hands the message to its result, which the caller reports; only a job without one is
    // logged here)
    if fail.is_none() {
        log::error!("job pool: {message}");
    }
    catch_unwind(AssertUnwindSafe(move || fail.map(|f| f(message)))).unwrap_or(None)
}

/// Run the work a job left for after its result; a panic in it is logged (the result was handed over already).
pub(super) fn run_then(then: Option<Then>) {
    if let Some(then) = then
        && let Err(payload) = catch_unwind(AssertUnwindSafe(then))
    {
        log::error!("job pool: the work after a job panicked: {}", panic_message(payload.as_ref()));
    }
}

/// The text of a panic payload (`panic!("…")` gives a `&str` or a `String`).
pub(super) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    match (payload.downcast_ref::<&str>(), payload.downcast_ref::<String>()) {
        (Some(s), _) => (*s).to_string(),
        (_, Some(s)) => s.clone(),
        _ => "unknown panic".into(),
    }
}

/// Whether run `run` was let go of ([`JobPool::release_running`]): its result is dropped.
pub(super) fn is_released<S, R>(shared: &Shared<S, R>, run: u64) -> bool {
    shared.released.lock().map(|r| r.contains(&run)).unwrap_or(false)
}
