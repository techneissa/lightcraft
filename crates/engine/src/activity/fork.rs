//! The fork's additions to `activity.rs`.

use std::sync::atomic::Ordering;

use serde::Serialize;

use super::{Activity, Cancel, Entry, Lane, TaskGuard, TaskHandle, capped, lock};

/// Reasons kept per batch for its summary (the first ones; `failed` says how many there were).
pub(super) const MAX_REASONS: usize = 20;

/// Summaries of finished batches kept for the frontends ([`Activity::finished`]).
pub(super) const MAX_FINISHED: usize = 20;

/// What a batch did, kept when its row goes (`activity.list` → `finished`; the desktop app shows it once as a
/// message: "AI Denoise: 198 done, 2 failed").
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSummary {
    /// The batch row's id.
    pub id: u64,
    /// Increases with every summary: a frontend shows the ones above the last `seq` it saw.
    pub seq: u64,
    pub kind: &'static str,
    pub label: String,
    /// Items (photos) finished, failed ones included.
    pub done: u64,
    pub failed: u64,
    /// Items the batch had when it ended (more than `done` when it was cancelled or stopped early).
    pub total: u64,
    pub cancelled: bool,
    /// Why items failed: the first few, each a name and a reason.
    pub reasons: Vec<String>,
    pub seconds: f64,
    /// The job says how it went itself (an export's own message): frontends don't repeat it.
    pub reported: bool,
}

/// What sets one row of the activity list apart from another of its kind.
#[derive(Default)]
pub(super) struct Row {
    pub(super) lane: Option<Lane>,
    pub(super) parent: Option<u64>,
    pub(super) batch: bool,
    pub(super) background: bool,
}

impl Entry {
    pub(super) fn mark_first(&self, done: u64) {
        if done > 0 {
            let mut first = lock(&self.first);
            if first.is_none() {
                *first = Some((web_time::Instant::now(), done));
            }
        }
    }

    /// One more item finished (`why`: it failed, and why). A total that was short grows with it.
    pub(super) fn item(&self, why: Option<&str>) {
        let done = self.done.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let _ = self.total.try_update(Ordering::Relaxed, Ordering::Relaxed, |t| (t > 0 && t < done).then_some(done));
        self.mark_first(done);
        if let Some(why) = why {
            self.count_failed(why);
        }
    }

    pub(super) fn count_failed(&self, why: &str) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        let mut r = lock(&self.reasons);
        if r.len() < MAX_REASONS {
            r.push(capped(why));
        }
    }

    /// Time left: the time per item measured since the first one was done (or since the start, while only the first
    /// ones are), times the items left.
    pub(super) fn eta_ms(&self, done: u64, total: u64) -> Option<u64> {
        if total == 0 || done == 0 || done >= total {
            return None;
        }
        let left = (total - done) as f64;
        let (at, first_done) = (*lock(&self.first))?;
        let per_item = if done > first_done {
            at.elapsed().as_secs_f64() / (done - first_done) as f64
        } else {
            self.started.elapsed().as_secs_f64() / done as f64
        };
        let ms = per_item * left * 1000.0;
        ms.is_finite().then(|| ms.clamp(0.0, 1e15) as u64)
    }

    pub(super) fn summary(&self, seq: u64) -> BatchSummary {
        BatchSummary {
            id: self.id,
            seq,
            kind: self.kind,
            label: lock(&self.label).clone(),
            done: self.done.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
            cancelled: self.is_cancelled(),
            reasons: lock(&self.reasons).clone(),
            seconds: self.started.elapsed().as_secs_f64(),
            reported: self.reported.load(Ordering::Relaxed),
        }
    }
}

impl Activity {
    /// Register short work that needs no row of its own: the app's preparation of photos (previews, faces, the
    /// full-size view…), AI model work for the photo being edited and its model loading, short checks. It is listed
    /// like any other (`activity.list` marks it `background`), but the desktop app shows it as the ring in the top
    /// bar and not as a row in the activity stack. A job a person starts over many files and waits for uses
    /// [`Activity::start`].
    pub fn start_background(&self, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        self.register(kind, label, cancel, Row { lane: Lane::of(kind), background: true, ..Row::default() })
    }

    /// Register a batch: one row for a job over many photos, counting them ([`TaskGuard::item_done`],
    /// [`TaskGuard::item_failed`]) with the time left, and leaving a [`BatchSummary`] when it ends.
    pub fn start_batch(&self, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        self.register(kind, label, cancel, Row { lane: Lane::of(kind), batch: true, ..Row::default() })
    }

    /// [`Activity::start_batch`] for work the app starts by itself over many photos ([`Activity::start_background`]):
    /// shown in the ring, its photos counted (fork: AI masks found again on pasted photos, `fork/adaptive-masks.md`).
    pub fn start_background_batch(&self, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        self.register(kind, label, cancel, Row { lane: Lane::of(kind), batch: true, background: true, ..Row::default() })
    }

    /// Register a row under row `parent` (one photo of a batch), background when its parent is. A `parent` that has
    /// ended meanwhile makes it a row of its own.
    pub fn start_child(&self, parent: u64, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        let found = lock(&self.inner.tasks).iter().find(|e| e.id == parent).map(|e| e.background);
        self.register(
            kind,
            label,
            cancel,
            Row { lane: Lane::of(kind), parent: found.map(|_| parent), background: found.unwrap_or(false), ..Row::default() },
        )
    }

    /// Summaries of the batches that ended lately, oldest first (at most [`MAX_FINISHED`]).
    pub fn finished(&self) -> Vec<BatchSummary> {
        lock(&self.inner.finished).iter().cloned().collect()
    }
}

impl TaskGuard {
    /// A batch: one item (photo) finished. `done` counts up by one; a total that was short grows with it.
    pub fn item_done(&self) {
        self.entry.item(None);
    }

    /// A batch: one item failed (`why`: its name and the reason, kept for the summary). Counted in `done` too.
    pub fn item_failed(&self, why: &str) {
        self.entry.item(Some(why));
    }

    /// Items done so far (as [`TaskInfo::done`]).
    pub fn done(&self) -> u64 {
        self.entry.done.load(Ordering::Relaxed)
    }

    /// A batch whose progress is set with [`TaskGuard::progress`] (done counts every item): one of them failed.
    pub fn count_failed(&self, why: &str) {
        self.entry.count_failed(why);
    }

    /// The job says how it went itself (an export's message): its summary is marked `reported`.
    pub fn reports_itself(&self) {
        self.entry.reported.store(true, Ordering::Relaxed);
    }

    /// A row under this one (one photo of the batch), sharing its cancel flag: cancelling the batch stops it too.
    pub fn child(&self, kind: &'static str, label: &str) -> TaskGuard {
        let cancel = match &self.entry.cancel {
            Some(flag) => Cancel::Flag(flag.clone()),
            None => Cancel::No,
        };
        self.activity.register(
            kind,
            label,
            cancel,
            Row { lane: Lane::of(kind), parent: Some(self.entry.id), background: self.entry.background, ..Row::default() },
        )
    }
}

impl TaskHandle {
    /// [`TaskGuard::item_done`] from another thread.
    pub fn item_done(&self) {
        self.entry.item(None);
    }

    /// [`TaskGuard::item_failed`] from another thread.
    pub fn item_failed(&self, why: &str) {
        self.entry.item(Some(why));
    }
}
