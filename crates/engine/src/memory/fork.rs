//! The fork's additions to `memory.rs`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{BACKGROUND, Permit, STOP_FLAG, URGENT_FLAG, WAITING_FLAG, WorkGate, is_background, work_gate};

pub(super) struct GateState {
    pub(super) held: u128,
    pub(super) limit: usize,
    pub(super) urgent_waiters: usize,
}

impl WorkGate {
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
}

/// Marks the current background job as parked on a gate/wait condition until dropped.
pub(crate) struct WaitingGuard(pub(super) Option<Arc<AtomicBool>>);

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

#[cfg(test)]
mod background_flag_tests;
