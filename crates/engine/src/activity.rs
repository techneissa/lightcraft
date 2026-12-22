//! Background tasks in flight (issue #345): imports, exports, preview builds, downloads, the face scan… Each one
//! registers here while it runs, so every frontend can show them in one place (the desktop app's activity stack) and
//! cancel the ones that can be cancelled (`activity.list`, `activity.cancel`).
//!
//! A job holds a [`TaskGuard`] for as long as it runs; dropping it — when the job ends, fails or its thread unwinds
//! from a panic — removes the row, so a dead worker never leaves a stuck bar. Jobs keep the cancel flag they already
//! check between files or photos: the guard adopts it ([`Cancel::Flag`]), so the stack's ✕, `activity.cancel` and the
//! job's own Cancel all set the same atomic. Numbers are worded by the frontend from `done`, `total` and [`Unit`]; a
//! detail set here is a name (a file, a model), never a sentence, so the frontend can translate everything else.
//!
//! **Batches**: a job that works through many photos (AI Denoise, export…)
//! holds one parent row made with [`Activity::start_batch`]. It counts the photos done and failed
//! ([`TaskGuard::item_done`], [`TaskGuard::item_failed`]), estimates the time left from the measured time per photo
//! ([`TaskInfo::eta_ms`]), and leaves a [`BatchSummary`] when it ends ("200 done, 2 failed", with the reasons). The
//! per-photo rows under it are children ([`TaskGuard::child`], [`Activity::start_child`]): the stack folds them under
//! the parent, and cancelling the parent stops them too.
//!
//! Jobs that must not run side by side share a [`Lane`]. One asked for while its lane is busy can wait in line
//! ([`Activity::enqueue`]): it keeps what it was asked ([`Request`], the command and its parameters) and runs it
//! when the jobs ahead of it are over ([`crate::Session::start_waiting`]), planning its work then, not when it was
//! asked. Nothing waits across another library: the files may have changed meanwhile.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde_json::Value;

/// The longest label or detail kept, in characters (a file name can be anything).
const MAX_TEXT: usize = 200;
/// Reasons kept per batch for its summary (the first ones; `failed` says how many there were).
const MAX_REASONS: usize = 20;
/// Summaries of finished batches kept for the frontends ([`Activity::finished`]).
const MAX_FINISHED: usize = 20;
/// The most tasks waiting in line, in all lanes.
pub const MAX_WAITING: usize = 100;

/// Jobs that must not run side by side: one waits for those ahead of it to end. Kinds without a lane run as they
/// always did (and are refused while one of their kind runs, where that is the rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Lane {
    /// Build Previews and Build / Discard Smart Previews: one preview build at a time (`Session::preview_build`).
    Previews,
}

impl Lane {
    /// The lane of tasks of `kind` ([`TaskInfo::kind`]).
    pub fn of(kind: &str) -> Option<Lane> {
        match kind {
            "previews" | "smartPreviews" => Some(Lane::Previews),
            _ => None,
        }
    }
}

/// What a job was asked: the command and its parameters, with everything that depends on the moment (the
/// selection, the photos in view) written out, so that running it later does the same work.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub command: String,
    pub params: Value,
}

/// A task waiting in line ([`Activity::enqueue`]), as [`Activity::take_ready`] hands it over to be started.
#[derive(Debug)]
pub struct Waiting {
    pub id: u64,
    pub kind: &'static str,
    pub label: String,
    pub lane: Lane,
    pub request: Request,
    queued: web_time::Instant,
}

impl Waiting {
    fn info(&self, place: usize) -> TaskInfo {
        TaskInfo {
            id: self.id,
            kind: self.kind,
            label: self.label.clone(),
            done: 0,
            total: 0,
            unit: Unit::Count,
            detail: String::new(),
            cancellable: true,
            cancelling: false,
            age_ms: millis(self.queued.elapsed()),
            parent: None,
            batch: false,
            failed: 0,
            background: false,
            eta_ms: None,
            waiting: true,
            place,
            lane: Some(self.lane),
        }
    }
}

/// The background tasks in flight. Cheap to clone (one `Arc`), so worker threads can hold it.
#[derive(Clone, Default)]
pub struct Activity {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Oldest first.
    tasks: Mutex<Vec<Arc<Entry>>>,
    /// The tasks waiting in line, in the order they were asked for.
    waiting: Mutex<Vec<Waiting>>,
    /// The id the waiting task being started keeps (its kind, its id): see [`Activity::take_ready`].
    reserved: Mutex<Option<(&'static str, u64)>>,
    next: AtomicU64,
    /// Batches that ended, newest last (at most [`MAX_FINISHED`]).
    finished: Mutex<VecDeque<BatchSummary>>,
}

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

/// How a task can be cancelled.
pub enum Cancel {
    /// Not at all (no ✕): the face scan, AI Denoise.
    No,
    /// With a flag of its own ([`TaskGuard::cancel_flag`]).
    Yes,
    /// With the job's existing flag.
    Flag(Arc<AtomicBool>),
}

/// How the frontend words `done` / `total`: "3 of 25", "12 of 340 MB", "40 %".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    #[default]
    Count,
    Bytes,
    Percent,
}

impl Unit {
    fn from_u8(v: u8) -> Unit {
        match v {
            1 => Unit::Bytes,
            2 => Unit::Percent,
            _ => Unit::Count,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Unit::Count => 0,
            Unit::Bytes => 1,
            Unit::Percent => 2,
        }
    }
}

/// One task as the frontends see it (`activity.list`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInfo {
    pub id: u64,
    /// A stable id: `import`, `export`, `scan`, `previews`, `smartPreviews`, `lightroom`, `merge`, `download`,
    /// `faces`, `facesGpu`, `denoise`, `findMissing`, `applePhotos`, `cache`, `focus`, `geocode`, `move`, `sync`, `recheck`,
    /// `reload`, `revealFiles`, `convertNegatives`, `measureRoll`, `saveMetadata`, `readMetadata`, `macosCheck`, `segment`, `models`.
    pub kind: &'static str,
    /// English; the frontend translates it.
    pub label: String,
    pub done: u64,
    /// 0 while the amount of work isn't known yet (an indeterminate bar).
    pub total: u64,
    pub unit: Unit,
    /// The file, photo or model being worked on, if any.
    pub detail: String,
    pub cancellable: bool,
    /// Cancel was asked for; the job stops at its next check.
    pub cancelling: bool,
    pub age_ms: u64,
    /// The batch row this one belongs to (a photo of an AI Denoise batch); the stack folds it under its parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    /// A batch row ([`Activity::start_batch`]): counts photos, with `failed` and `etaMs`.
    pub batch: bool,
    /// Items that failed so far (counted in `done` too).
    pub failed: u64,
    /// Short work for the photo in front of the person, or the app's own preparation ([`Activity::start_background`]):
    /// the desktop app shows it as the ring in the top bar rather than as a row in the activity stack.
    pub background: bool,
    /// Time left (ms), estimated from the measured time per item; none until an item is done, or while the total
    /// isn't known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_ms: Option<u64>,
    /// It waits in line for the tasks ahead of it in its lane (nothing done yet: `done` and `total` are 0).
    pub waiting: bool,
    /// Its place in its lane's line, from 1; 0 for a running task.
    pub place: usize,
    pub lane: Option<Lane>,
}

/// What sets one row of the activity list apart from another of its kind.
#[derive(Default)]
struct Row {
    lane: Option<Lane>,
    parent: Option<u64>,
    batch: bool,
    background: bool,
}

struct Entry {
    lane: Option<Lane>,
    id: u64,
    kind: &'static str,
    label: Mutex<String>,
    started: web_time::Instant,
    done: AtomicU64,
    total: AtomicU64,
    unit: AtomicU8,
    detail: Mutex<String>,
    cancel: Option<Arc<AtomicBool>>,
    cancellable: AtomicBool,
    /// Held while a cancel is decided ([`Activity::cancel`], [`Activity::cancel_all`]) and while
    /// cancelling is switched ([`TaskGuard::set_cancellable`], [`TaskHandle::set_cancellable`]): a
    /// step that turns it off and then reads the cancel flag either sees a cancel that was
    /// accepted, or makes the cancel fail. Without it a cancel could pass the check, the step
    /// start, and the flag be set after the step's last look at it: accepted but ignored.
    /// The value records whether Activity accepted a cancel for this row.
    gate: Mutex<bool>,
    parent: Option<u64>,
    batch: bool,
    background: bool,
    failed: AtomicU64,
    reasons: Mutex<Vec<String>>,
    /// When the first item was done, and how many were done then: the time per item is measured from there,
    /// so a slow start (loading a model) doesn't stretch the estimate for the rest.
    first: Mutex<Option<(web_time::Instant, u64)>>,
    reported: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn capped(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

impl Entry {
    fn set_cancellable(&self, yes: bool) {
        let _gate = lock(&self.gate);
        self.cancellable.store(yes, Ordering::Relaxed);
    }

    /// Set the cancel flag if the task can be cancelled now (see [`Entry::gate`]).
    fn try_cancel(&self) -> bool {
        let mut accepted = lock(&self.gate);
        match &self.cancel {
            Some(flag) if self.is_cancellable() => {
                *accepted = true;
                flag.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    fn is_cancellable(&self) -> bool {
        self.cancel.is_some() && self.cancellable.load(Ordering::Relaxed)
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
    }

    fn progress(&self, done: u64, total: u64) {
        self.total.store(total, Ordering::Relaxed);
        let done = if total > 0 { done.min(total) } else { done };
        self.done.store(done, Ordering::Relaxed);
        self.mark_first(done);
    }

    fn mark_first(&self, done: u64) {
        if done > 0 {
            let mut first = lock(&self.first);
            if first.is_none() {
                *first = Some((web_time::Instant::now(), done));
            }
        }
    }

    /// One more item finished (`why`: it failed, and why). A total that was short grows with it.
    fn item(&self, why: Option<&str>) {
        let done = self.done.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let _ = self.total.try_update(Ordering::Relaxed, Ordering::Relaxed, |t| (t > 0 && t < done).then_some(done));
        self.mark_first(done);
        if let Some(why) = why {
            self.count_failed(why);
        }
    }

    fn count_failed(&self, why: &str) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        let mut r = lock(&self.reasons);
        if r.len() < MAX_REASONS {
            r.push(capped(why));
        }
    }

    /// Time left: the time per item measured since the first one was done (or since the start, while only the first
    /// ones are), times the items left.
    fn eta_ms(&self, done: u64, total: u64) -> Option<u64> {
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

    fn summary(&self, seq: u64) -> BatchSummary {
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

    fn detail(&self, text: &str) {
        *lock(&self.detail) = capped(text);
    }

    fn info(&self) -> TaskInfo {
        let (done, total) = (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed));
        let unit = Unit::from_u8(self.unit.load(Ordering::Relaxed));
        TaskInfo {
            id: self.id,
            kind: self.kind,
            label: lock(&self.label).clone(),
            done,
            total,
            unit,
            detail: lock(&self.detail).clone(),
            cancellable: self.is_cancellable(),
            cancelling: self.is_cancelled(),
            age_ms: millis(self.started.elapsed()),
            parent: self.parent,
            batch: self.batch,
            failed: self.failed.load(Ordering::Relaxed),
            background: self.background,
            eta_ms: if self.batch && unit == Unit::Count { self.eta_ms(done, total) } else { None },
            waiting: false,
            place: 0,
            lane: self.lane,
        }
    }
}

impl Activity {
    /// Wake the frontend on task transitions, even from a worker thread. Counts and details
    /// can change for every file and are sampled by the frontend on its own schedule.
    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        *lock(&self.inner.wake) = Some(Arc::new(wake));
    }

    pub(crate) fn wake(&self) {
        // Never call into the frontend while holding any of the activity locks.
        let wake = lock(&self.inner.wake).clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Register a task; it is listed until the returned guard is dropped. `label` is English (the frontend
    /// translates it).
    pub fn start(&self, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        self.register(kind, label, cancel, Row { lane: Lane::of(kind), ..Row::default() })
    }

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

    /// The opening scan shares the file writer but does not occupy a user build slot. The app starts it by itself, so it
    /// shows in the ring ([`Activity::start_background`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn smart_refresh(&self) -> TaskGuard {
        self.register("smartPreviews", "Building smart previews", Cancel::No, Row { background: true, ..Row::default() })
    }

    fn register(&self, kind: &'static str, label: &str, cancel: Cancel, row: Row) -> TaskGuard {
        let Row { lane, parent, batch, background } = row;
        // a task that waited in line keeps the id it had there
        let reserved = lock(&self.inner.reserved).take_if(|(k, _)| lane.is_some() && *k == kind).map(|(_, id)| id);
        let id = reserved.unwrap_or_else(|| self.inner.next.fetch_add(1, Ordering::Relaxed).saturating_add(1));
        let cancel = match cancel {
            Cancel::No => None,
            Cancel::Yes => Some(Arc::new(AtomicBool::new(false))),
            Cancel::Flag(flag) => Some(flag),
        };
        let entry = Arc::new(Entry {
            lane,
            id,
            kind,
            label: Mutex::new(capped(label)),
            started: web_time::Instant::now(),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            unit: AtomicU8::new(Unit::Count.to_u8()),
            detail: Mutex::new(String::new()),
            cancellable: AtomicBool::new(cancel.is_some()),
            cancel,
            gate: Mutex::new(false),
            parent,
            batch,
            background,
            failed: AtomicU64::new(0),
            reasons: Mutex::new(Vec::new()),
            first: Mutex::new(None),
            reported: AtomicBool::new(false),
        });
        lock(&self.inner.tasks).push(entry.clone());
        self.wake();
        TaskGuard { activity: self.clone(), entry }
    }

    /// Every task in flight, oldest first, then those waiting in line, in the order they were asked for.
    pub fn list(&self) -> Vec<TaskInfo> {
        let mut rows: Vec<TaskInfo> = lock(&self.inner.tasks).iter().map(|e| e.info()).collect();
        rows.extend(self.waiting());
        rows
    }

    /// The tasks waiting in line, in the order they were asked for, each with its place in its lane.
    pub fn waiting(&self) -> Vec<TaskInfo> {
        let waiting = lock(&self.inner.waiting);
        let mut ahead: Vec<(Lane, usize)> = Vec::new();
        waiting
            .iter()
            .map(|w| {
                let place = match ahead.iter_mut().find(|(lane, _)| *lane == w.lane) {
                    Some((_, n)) => {
                        *n += 1;
                        *n
                    }
                    None => {
                        ahead.push((w.lane, 1));
                        1
                    }
                };
                w.info(place)
            })
            .collect()
    }

    /// Ask task `id` to stop (it stops at its next check), or take it out of the line if it waits. An unknown id
    /// (the task may have just ended) or a task that can't be cancelled is an error.
    pub fn cancel(&self, id: u64) -> Result<(), String> {
        {
            let mut waiting = lock(&self.inner.waiting);
            if let Some(at) = waiting.iter().position(|w| w.id == id) {
                waiting.remove(at);
                drop(waiting);
                self.wake();
                return Ok(());
            }
        }
        let tasks = lock(&self.inner.tasks);
        let entry = tasks.iter().find(|e| e.id == id).ok_or_else(|| format!("no task {id}"))?;
        if !entry.try_cancel() {
            return Err(format!("{} can't be cancelled", lock(&entry.label)));
        }
        drop(tasks);
        self.wake();
        Ok(())
    }

    /// Ask every cancellable task to stop, and empty the line (what waits would start as soon as they stopped);
    /// returns how many were asked or taken out.
    pub fn cancel_all(&self) -> usize {
        let dropped = std::mem::take(&mut *lock(&self.inner.waiting)).len();
        let count = dropped + lock(&self.inner.tasks).iter().filter(|e| e.try_cancel()).count();
        if count > 0 {
            self.wake();
        }
        count
    }

    /// Whether a task of one of `kinds` is in flight. Its guard's lifetime is the answer: a task that
    /// ends, fails or panics stops counting.
    pub fn any_of(&self, kinds: &[&str]) -> bool {
        lock(&self.inner.tasks).iter().any(|e| kinds.contains(&e.kind))
    }

    /// Summaries of the batches that ended lately, oldest first (at most [`MAX_FINISHED`]).
    pub fn finished(&self) -> Vec<BatchSummary> {
        lock(&self.inner.finished).iter().cloned().collect()
    }

    /// Tasks that quitting would cut short: cancellable ones not already stopping.
    pub fn running_cancellable(&self) -> Vec<TaskInfo> {
        lock(&self.inner.tasks).iter().filter(|e| e.is_cancellable() && !e.is_cancelled()).map(|e| e.info()).collect()
    }

    /// Put a task of `kind` in line behind the others of its lane; it runs `request` when its turn comes. Returns
    /// its id and its place in the line. A kind without a lane, or a line already [`MAX_WAITING`] long, is an error.
    pub fn enqueue(&self, kind: &'static str, label: &str, request: Request) -> Result<(u64, usize), String> {
        let lane = Lane::of(kind).ok_or_else(|| format!("{kind} tasks don't wait in line"))?;
        let mut waiting = lock(&self.inner.waiting);
        if waiting.len() >= MAX_WAITING {
            return Err(format!("{MAX_WAITING} tasks are waiting already"));
        }
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        waiting.push(Waiting { id, kind, label: capped(label), lane, request, queued: web_time::Instant::now() });
        let place = waiting.iter().filter(|w| w.lane == lane).count();
        drop(waiting);
        self.wake();
        Ok((id, place))
    }

    /// Whether a task of `lane` runs now.
    pub fn lane_busy(&self, lane: Lane) -> bool {
        lock(&self.inner.tasks).iter().any(|e| e.lane == Some(lane))
    }

    /// Whether a task waits in `lane`'s line.
    pub fn lane_waiting(&self, lane: Lane) -> bool {
        lock(&self.inner.waiting).iter().any(|w| w.lane == lane)
    }

    /// Take the first waiting task whose lane is free out of the line, to be started now. The next task of its
    /// kind started ([`Activity::start`]) keeps its id, until [`Activity::started`] says the attempt is over.
    pub fn take_ready(&self) -> Option<Waiting> {
        self.take_ready_if(|_| true)
    }

    /// [`Activity::take_ready`] among the tasks whose request `runs` can run: each frontend starts what it knows how to
    /// (the engine its commands, the app its own). Only the first in each lane's line is looked at: one the caller
    /// can't run holds its lane, as it would if it had started.
    pub fn take_ready_if(&self, runs: impl Fn(&Request) -> bool) -> Option<Waiting> {
        let mut waiting = lock(&self.inner.waiting);
        let mut held: Vec<Lane> = lock(&self.inner.tasks).iter().filter_map(|e| e.lane).collect();
        let mut at = None;
        for (i, w) in waiting.iter().enumerate() {
            if held.contains(&w.lane) {
                continue;
            }
            if runs(&w.request) {
                at = Some(i);
                break;
            }
            held.push(w.lane);
        }
        let w = waiting.remove(at?);
        *lock(&self.inner.reserved) = Some((w.kind, w.id));
        Some(w)
    }

    /// The attempt to start the task [`Activity::take_ready`] handed over is over (it started, or it could not).
    pub fn started(&self) {
        *lock(&self.inner.reserved) = None;
    }

    /// Another library was opened: what waited in line was about the old one's photos and folders, so the line
    /// empties. Returns how many tasks waited.
    pub fn library_changed(&self) -> usize {
        std::mem::take(&mut *lock(&self.inner.waiting)).len()
    }
}

/// Milliseconds, saturating.
fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// A task's place in the list, held by whoever owns the job; dropping it removes the row.
pub struct TaskGuard {
    activity: Activity,
    entry: Arc<Entry>,
}

impl TaskGuard {
    pub fn id(&self) -> u64 {
        self.entry.id
    }

    /// Change the English label without replacing the row or its cancellation flag.
    pub fn label(&self, text: &str) {
        *lock(&self.entry.label) = capped(text);
    }

    /// `done` of `total` (`total` 0 = not known yet). `done` is kept at most `total`.
    pub fn progress(&self, done: u64, total: u64) {
        self.entry.progress(done, total);
    }

    /// The file, photo or model being worked on (a name, not a sentence).
    pub fn detail(&self, text: &str) {
        self.entry.detail(text);
    }

    pub fn set_unit(&self, unit: Unit) {
        self.entry.unit.store(unit.to_u8(), Ordering::Relaxed);
    }

    /// A step that must not be cut short (the Lightroom import's commit) turns cancelling off for its duration.
    pub fn set_cancellable(&self, yes: bool) {
        self.entry.set_cancellable(yes);
    }

    pub fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
        self.entry.cancel.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.entry.is_cancelled()
    }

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

    /// For progress from another thread; it does not keep the row.
    pub fn handle(&self) -> TaskHandle {
        TaskHandle { entry: self.entry.clone() }
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        let id = self.entry.id;
        lock(&self.activity.inner.tasks).retain(|e| e.id != id);
        // a batch that did something leaves its summary
        if self.entry.batch && self.entry.done.load(Ordering::Relaxed) > 0 {
            let mut finished = lock(&self.activity.inner.finished);
            let seq = finished.back().map_or(1, |b| b.seq.saturating_add(1));
            finished.push_back(self.entry.summary(seq));
            while finished.len() > MAX_FINISHED {
                finished.pop_front();
            }
        }
        self.activity.wake();
    }
}

impl std::fmt::Debug for TaskGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskGuard").field("id", &self.entry.id).field("kind", &self.entry.kind).finish()
    }
}

/// Progress for a task from another thread (see [`TaskGuard::handle`]).
#[derive(Clone)]
pub struct TaskHandle {
    entry: Arc<Entry>,
}

impl TaskHandle {
    pub fn progress(&self, done: u64, total: u64) {
        self.entry.progress(done, total);
    }

    pub fn detail(&self, text: &str) {
        self.entry.detail(text);
    }

    pub fn is_cancelled(&self) -> bool {
        self.entry.is_cancelled()
    }

    /// [`TaskGuard::item_done`] from another thread.
    pub fn item_done(&self) {
        self.entry.item(None);
    }

    /// [`TaskGuard::item_failed`] from another thread.
    pub fn item_failed(&self, why: &str) {
        self.entry.item(Some(why));
    }

    /// The row's id (the parent of rows a worker starts with [`Activity::start_child`]).
    pub fn id(&self) -> u64 {
        self.entry.id
    }

    /// Activity accepted a cancel for this row, even if its worker was already stopping.
    pub(crate) fn cancel_accepted(&self) -> bool {
        *lock(&self.entry.gate)
    }

    /// [`TaskGuard::set_cancellable`] from the worker, at the moment its step starts (an export
    /// handing its files to Apple Photos, which can't be stopped once asked). Read the cancel flag
    /// after turning it off: a cancel accepted before is seen then, any later one is refused.
    pub fn set_cancellable(&self, yes: bool) {
        self.entry.set_cancellable(yes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn guard_drop_removes_the_row() {
        let a = Activity::default();
        let g = a.start("export", "Exporting", Cancel::Yes);
        assert_eq!(a.list().len(), 1);
        drop(g);
        assert!(a.list().is_empty());
    }

    #[test]
    fn a_label_change_keeps_the_row_and_accepted_cancellation() {
        let a = Activity::default();
        let g = a.start("segment", "Queued AI mask paste", Cancel::Yes);
        let id = g.id();
        a.cancel(id).unwrap();
        g.label("Recomputing AI masks");
        assert_eq!(a.list()[0].id, id);
        assert_eq!(a.list()[0].label, "Recomputing AI masks");
        assert!(g.is_cancelled());
        g.label(&"ą".repeat(MAX_TEXT + 10));
        assert_eq!(a.list()[0].label.chars().count(), MAX_TEXT);
    }

    #[test]
    fn guard_drop_on_panic_unwind_removes_the_row() {
        let a = Activity::default();
        let a2 = a.clone();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _g = a2.start("import", "Importing", Cancel::Yes);
            panic!("synthetic worker panic");
        }));
        assert!(r.is_err());
        assert!(a.list().is_empty());
    }

    #[test]
    fn cancel_sets_the_adopted_flag() {
        let a = Activity::default();
        let flag = Arc::new(AtomicBool::new(false));
        let g = a.start("export", "Exporting", Cancel::Flag(flag.clone()));
        a.cancel(g.id()).unwrap();
        assert!(flag.load(Ordering::Relaxed) && g.is_cancelled());
        assert!(a.list()[0].cancelling);
    }

    #[test]
    fn cancel_errors_instead_of_panicking() {
        let a = Activity::default();
        assert!(a.cancel(42).is_err());
        let g = a.start("faces", "Finding faces", Cancel::No);
        assert!(a.cancel(g.id()).is_err());
        let h = a.start("lightroom", "Importing Lightroom catalog", Cancel::Yes);
        h.set_cancellable(false);
        assert!(a.cancel(h.id()).is_err());
        assert!(!h.is_cancelled());
    }

    #[test]
    fn cancel_all_counts_only_cancellable() {
        let a = Activity::default();
        let (_x, _y, _z) = (a.start("export", "E", Cancel::Yes), a.start("import", "I", Cancel::Yes), a.start("faces", "F", Cancel::No));
        assert_eq!(a.cancel_all(), 2);
        assert!(a.running_cancellable().is_empty());
    }

    #[test]
    fn progress_is_clamped_and_detail_capped() {
        let a = Activity::default();
        let g = a.start("export", "E", Cancel::Yes);
        g.progress(12, 10);
        g.detail(&"é".repeat(300));
        let t = &a.list()[0];
        assert_eq!((t.done, t.total), (10, 10));
        assert_eq!(t.detail.chars().count(), 200);
        g.progress(5, 0); // indeterminate keeps done as given
        assert_eq!(a.list()[0].total, 0);
        assert_eq!(a.list()[0].unit, Unit::Count);
        g.set_unit(Unit::Bytes);
        assert_eq!(a.list()[0].unit, Unit::Bytes);
    }

    #[test]
    fn ids_are_unique_and_list_is_oldest_first() {
        let a = Activity::default();
        let (g1, g2) = (a.start("export", "A", Cancel::Yes), a.start("import", "B", Cancel::Yes));
        assert!(g2.id() > g1.id());
        assert_eq!(a.list().iter().map(|t| t.id).collect::<Vec<_>>(), vec![g1.id(), g2.id()]);
    }

    #[test]
    fn poisoned_lock_still_works() {
        let a = Activity::default();
        let a2 = a.clone();
        let _ = std::thread::spawn(move || {
            let _held = a2.inner.tasks.lock().unwrap();
            panic!("synthetic panic while holding the task list");
        })
        .join();
        assert!(a.inner.tasks.is_poisoned());
        let _g = a.start("export", "E", Cancel::Yes);
        assert_eq!(a.list().len(), 1);
    }

    #[test]
    fn any_of_asks_for_the_kinds_in_flight_and_a_dropped_guard_stops_counting() {
        let a = Activity::default();
        assert!(!a.any_of(&["scan", "import"]));
        let scan = a.start("scan", "Reading photos", Cancel::No);
        let other = a.start("export", "Exporting", Cancel::No);
        assert!(a.any_of(&["scan", "import"]) && a.any_of(&["export"]) && !a.any_of(&["import", "sync"]));
        drop(scan);
        assert!(!a.any_of(&["scan", "import"]), "the guard's lifetime is the answer");
        // a task whose thread panics lets go as well
        let a2 = a.clone();
        let _ = std::thread::spawn(move || {
            let _held = a2.start("import", "Importing", Cancel::No);
            panic!("synthetic panic in an import");
        })
        .join();
        assert!(!a.any_of(&["import"]));
        drop(other);
    }

    /// Codex review of #643: a worker that turns cancelling off and then reads the cancel flag
    /// (an export handing its files to Apple Photos) must either see a cancel that was accepted or
    /// make it fail, never let one be accepted and then ignored. Here the test holds the task's gate
    /// as a cancel does while it decides: the worker's switch waits for it, and then sees the cancel.
    #[test]
    fn a_step_that_turns_cancelling_off_sees_or_refuses_every_cancel() {
        let a = Activity::default();
        let flag = Arc::new(AtomicBool::new(false));
        let g = a.start("export", "Exporting", Cancel::Flag(flag.clone()));
        let handle = g.handle();
        let gate = lock(&g.entry.gate); // a cancel deciding
        let (tx, rx) = std::sync::mpsc::channel();
        let (h, f) = (handle.clone(), flag.clone());
        let worker = std::thread::spawn(move || {
            h.set_cancellable(false);
            tx.send(f.load(Ordering::Relaxed)).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err(), "the switch waits for the cancel");
        flag.store(true, Ordering::Relaxed); // the cancel goes through...
        drop(gate);
        assert!(rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), "...and the step sees it");
        worker.join().unwrap();
        // once it is off, cancels are refused
        let g2 = a.start("export", "Exporting", Cancel::Yes);
        g2.handle().set_cancellable(false);
        assert!(a.cancel(g2.id()).is_err());
        assert_eq!(a.cancel_all(), 0, "{:?}", a.list());
    }

    /// a batch counts photos done and failed, estimates the time left from the time per photo,
    /// folds its photos' rows under it, and leaves a summary when it ends.
    #[test]
    fn a_batch_counts_estimates_and_leaves_a_summary() {
        let a = Activity::default();
        let flag = Arc::new(AtomicBool::new(false));
        let b = a.start_batch("denoise", "AI Denoise", Cancel::Flag(flag.clone()));
        b.progress(0, 4);
        let t = a.list()[0].clone();
        assert!(t.batch && t.eta_ms.is_none() && t.failed == 0, "{t:?}");
        let child = b.child("denoise", "AI Denoise");
        assert_eq!(a.list()[1].parent, Some(b.id()));
        assert!(a.list()[1].cancellable, "a child shares the batch's cancel");
        std::thread::sleep(std::time::Duration::from_millis(20));
        b.item_done();
        std::thread::sleep(std::time::Duration::from_millis(20));
        b.handle().item_failed("IMG_2.CR3: the file is damaged");
        let t = a.list()[0].clone();
        assert_eq!((t.done, t.failed, t.total), (2, 1, 4));
        let eta = t.eta_ms.expect("an estimate once photos are done");
        assert!((5..60_000).contains(&eta), "{eta}");
        a.cancel(b.id()).unwrap();
        assert!(child.is_cancelled(), "cancelling the batch stops its photos");
        drop(child);
        drop(b);
        assert!(a.list().is_empty());
        let f = a.finished();
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].done, f[0].failed, f[0].total, f[0].cancelled), (2, 1, 4, true));
        assert_eq!(f[0].reasons, vec!["IMG_2.CR3: the file is damaged".to_string()]);
        // a batch that did nothing leaves nothing; summaries are numbered
        drop(a.start_batch("export", "Exporting", Cancel::Yes));
        let e = a.start_batch("export", "Exporting", Cancel::Yes);
        e.progress(0, 1);
        e.item_done();
        e.item_done(); // more than the total said: it grows
        assert_eq!((a.list()[0].done, a.list()[0].total), (2, 2));
        drop(e);
        let f = a.finished();
        assert_eq!(f.len(), 2);
        assert!(f[1].seq > f[0].seq);
        assert_eq!(f[1].done, 2);
    }

    #[test]
    fn a_child_of_a_batch_that_ended_is_a_row_of_its_own() {
        let a = Activity::default();
        let b = a.start_batch("ai", "Updating AI masks", Cancel::No);
        let id = b.id();
        drop(b);
        let c = a.start_child(id, "ai", "Analyzing photo for AI masks", Cancel::No);
        assert_eq!(a.list()[0].parent, None);
        drop(c);
        // the estimate is never absurd: total unknown, all done
        let b = a.start_batch("export", "E", Cancel::Yes);
        b.item_done();
        assert_eq!(a.list()[0].eta_ms, None, "total unknown");
        b.progress(1, 1);
        assert_eq!(a.list()[0].eta_ms, None, "all done");
        drop(b);
        // summaries are capped, and so are their reasons
        for _ in 0..(MAX_FINISHED + 5) {
            let g = a.start_batch("export", "E", Cancel::Yes);
            g.item_failed(&"x".repeat(500));
        }
        assert_eq!(a.finished().len(), MAX_FINISHED);
        assert_eq!(a.finished()[0].reasons[0].chars().count(), MAX_TEXT);
    }

    #[test]
    fn a_background_task_is_flagged_and_a_task_a_person_started_is_not() {
        let a = Activity::default();
        let _prep = a.start_background("previews", "Preparing photos in the background", Cancel::Yes);
        let _export = a.start("export", "Exporting", Cancel::Yes);
        let flags: Vec<(&str, bool)> = a.list().iter().map(|t| (t.kind, t.background)).collect();
        assert_eq!(flags, vec![("previews", true), ("export", false)]);
        // a photo of a background batch is background too
        let parent = a.list()[0].id;
        let _kid = a.start_child(parent, "previews", "Preparing photos in the background", Cancel::No);
        assert!(a.list()[2].background && a.list()[2].parent == Some(parent));
    }

    #[test]
    fn handle_updates_from_another_thread() {
        let a = Activity::default();
        let g = a.start("previews", "Building previews", Cancel::Yes);
        let h = g.handle();
        std::thread::spawn(move || h.progress(3, 7)).join().unwrap();
        assert_eq!((a.list()[0].done, a.list()[0].total), (3, 7));
    }

    fn request(command: &str) -> Request {
        Request { command: command.into(), params: serde_json::json!({}) }
    }

    #[test]
    fn a_task_of_a_kind_without_a_lane_does_not_wait() {
        let a = Activity::default();
        let e = a.enqueue("export", "Exporting", request("x")).unwrap_err();
        assert!(e.contains("export"), "{e}");
        assert!(a.list().is_empty());
    }

    #[test]
    fn the_line_is_bounded_and_lists_places_per_lane() {
        let a = Activity::default();
        for place in 1..=MAX_WAITING {
            assert_eq!(a.enqueue("previews", "P", request("x")).unwrap().1, place);
        }
        assert!(a.enqueue("smartPreviews", "S", request("x")).unwrap_err().contains("100"));
        let rows = a.list();
        assert_eq!(rows.len(), MAX_WAITING);
        assert!(rows.iter().all(|r| r.waiting && r.lane == Some(Lane::Previews)));
        assert_eq!(rows.iter().map(|r| r.place).collect::<Vec<_>>(), (1..=MAX_WAITING).collect::<Vec<_>>());
    }

    #[test]
    fn a_waiting_task_starts_when_its_lane_is_free_and_keeps_its_id() {
        let a = Activity::default();
        let ahead = a.start("previews", "P", Cancel::Yes);
        let (id, _) = a.enqueue("smartPreviews", "S", request("smart")).unwrap();
        assert!(a.lane_busy(Lane::Previews) && a.lane_waiting(Lane::Previews));
        assert!(a.take_ready().is_none(), "the lane is busy: one preview build at a time");
        drop(ahead);
        assert!(!a.lane_busy(Lane::Previews));
        let w = a.take_ready().expect("the lane is free");
        assert_eq!((w.id, w.request.command.as_str()), (id, "smart"));
        assert!(!a.lane_waiting(Lane::Previews));
        let g = a.start("smartPreviews", "S", Cancel::Yes);
        a.started();
        assert_eq!(g.id(), id, "it keeps the id it had in line");
        assert!(!a.list()[0].waiting);
        assert_ne!(a.start("export", "E", Cancel::Yes).id(), id);
    }

    #[test]
    fn an_attempt_that_did_not_start_a_task_gives_its_id_up() {
        let a = Activity::default();
        let (id, _) = a.enqueue("previews", "P", request("x")).unwrap();
        let w = a.take_ready().unwrap();
        assert_eq!(w.id, id);
        a.started(); // the command failed before starting anything
        assert_ne!(a.start("previews", "P", Cancel::Yes).id(), id, "a later task of the kind doesn't take it");
    }

    #[test]
    fn take_ready_if_skips_what_the_caller_cannot_run_but_keeps_its_lane_held() {
        let a = Activity::default();
        a.enqueue("previews", "mine", request("engine")).unwrap();
        a.enqueue("previews", "next", request("engine")).unwrap();
        assert!(a.take_ready_if(|r| r.command == "other").is_none(), "the first in the lane isn't ours: it holds the lane");
        assert_eq!(a.take_ready_if(|_| true).map(|w| w.label), Some("mine".to_string()));
    }

    #[test]
    fn cancelling_a_waiting_task_removes_it_and_cancel_all_empties_the_line() {
        let a = Activity::default();
        let _running = a.start("previews", "P", Cancel::Yes);
        let (first, _) = a.enqueue("previews", "A", request("x")).unwrap();
        a.enqueue("previews", "B", request("x")).unwrap();
        a.enqueue("smartPreviews", "C", request("x")).unwrap();
        a.cancel(first).unwrap();
        assert!(a.cancel(first).is_err());
        assert_eq!(a.waiting().iter().map(|t| (t.label.as_str(), t.place)).collect::<Vec<_>>(), vec![("B", 1), ("C", 2)]);
        assert_eq!(a.cancel_all(), 3, "the running one and the two that waited");
        assert!(a.waiting().is_empty() && !a.lane_waiting(Lane::Previews));
    }

    #[test]
    fn a_library_change_empties_the_line() {
        let a = Activity::default();
        let running = a.start("previews", "P", Cancel::Yes);
        a.enqueue("previews", "A", request("x")).unwrap();
        a.enqueue("smartPreviews", "B", request("x")).unwrap();
        assert_eq!(a.library_changed(), 2);
        assert_eq!(a.list().len(), 1, "what runs goes on");
        drop(running);
        assert!(a.take_ready().is_none());
    }
}
