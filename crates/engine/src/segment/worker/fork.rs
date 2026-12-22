//! The fork's additions to `worker.rs`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use lightcraft_develop::SegMask;

use super::super::Tag;
use super::{Failure, Job, Kind, Placement, RecvTimeoutError, Shared, State, Worker, attempt};
use crate::media::RenderJob;

#[path = "birefnet.rs"]
pub(super) mod birefnet;
#[path = "keep.rs"]
pub(super) mod keep;
#[path = "warm.rs"]
pub(super) mod warm;

/// The notice of the job after which Core ML runs the model although the graphics card is preferred (issue #511).
pub const CARD_FAILED: &str =
    "The graphics card couldn't run the AI mask model, so Core ML runs it until LightCraft restarts. Details are in the log.";

impl Placement {
    pub(super) fn initial() -> Self {
        if !lightcraft_segment::GPU_BUILD {
            return Placement::Cpu;
        }
        if let Some(why) = lightcraft_gpu::env_off_reason() {
            log::info!("SAM 3 runs on the CPU ({why})");
            return Placement::Cpu;
        }
        Placement::Gpu
    }
}

/// Active worker channel for critical OS memory-pressure release (one slot, overwritten on restart so tests never accumulate).
pub(super) fn register_pressure_channel(tx: &mpsc::Sender<Job>, shared: &Arc<Shared>) {
    static ACTIVE: Mutex<Option<(mpsc::Sender<Job>, std::sync::Weak<Shared>)>> = Mutex::new(None);
    static REGISTERED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    *ACTIVE.lock().unwrap_or_else(PoisonError::into_inner) = Some((tx.clone(), Arc::downgrade(shared)));
    REGISTERED.get_or_init(|| {
        crate::idle::register_pressure("SAM 3 / BiRefNet", || {
            let guard = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
            let Some((tx, shared)) = guard.as_ref() else { return false };
            let Some(shared) = shared.upgrade() else { return false };
            if !shared.loaded.load(Ordering::SeqCst) {
                return false;
            }
            tx.send(keep::release_job(crate::segment::MaskModels { sam3: true, birefnet: true, matting: false })).is_ok()
        });
    });
}

impl Worker {
    /// Whether the job under way waits for a model to load or to be planned on the GPU (fork, issue #353).
    pub fn loading(&self) -> bool {
        !self.dead() && self.shared.loading.load(Ordering::SeqCst)
    }

    /// Which of SAM 3 and BiRefNet are in memory (issue #407).
    pub fn loaded_models(&self) -> crate::segment::MaskModels {
        let on = |f: &AtomicBool| !self.dead() && f.load(Ordering::SeqCst);
        crate::segment::MaskModels { sam3: on(&self.shared.sam3_in), birefnet: on(&self.shared.birefnet_in), matting: false }
    }

    /// Let `models`' SAM 3 and BiRefNet go now, held or not, once the requests ahead of this have ended (issue #407:
    /// an AI mask's stop button). Nothing when the worker never started.
    pub fn release(&mut self, models: crate::segment::MaskModels) {
        if self.tx.is_some() && !self.dead() {
            let _ = self.submit(keep::release_job(models));
        }
    }

    /// The engine BiRefNet ran on last (`coreml` or `candle`); `None` before its first run.
    pub fn birefnet_backend(&self) -> Option<&'static str> {
        *self.shared.birefnet_backend.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The engine SAM 3 ran on last (`coreml` or `candle`); `None` before its first run.
    pub fn sam3_backend(&self) -> Option<&'static str> {
        *self.shared.sam3_backend.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl State {
    /// Whether a model is in memory.
    pub(super) fn loaded(&self) -> bool {
        self.model.is_some() || self.birefnet.is_some() || self.remote.is_some()
    }

    /// Tell the session what is in memory.
    pub(super) fn publish(&self, shared: &Shared) {
        shared.sam3_in.store(self.model.is_some() || self.remote.is_some(), Ordering::SeqCst);
        shared.birefnet_in.store(self.birefnet.is_some(), Ordering::SeqCst);
        shared.loaded.store(self.loaded(), Ordering::SeqCst);
    }
}

/// Whether `job` is a zoomed-in pass that refines a selection (counted apart: the app shows no "working" for it). A
/// Describe limited to a part of the photo (issue #281) runs as one too, but is what the user waits for.
pub(crate) fn is_detail(job: &Job) -> bool {
    matches!(job.kind, Kind::Detail { .. }) && !matches!(job.tag, Tag::NewPrompt { .. })
}

/// How often an idle worker looks whether Core ML's warm-up can go on (one ran meanwhile, or a user's run held a part).
pub(super) const WARM_RETRY: Duration = Duration::from_millis(250);

/// Resume Core ML's warm-up of the loaded model when no request waits ([`warm::Flags::resume`]).
pub(super) fn warm_if_idle(state: &mut State, shared: &Shared) {
    if shared.warm.take_given_up() {
        state.warm = None;
    }
    if let Some((steps, activity)) = &state.warm {
        let busy = || shared.pending.load(Ordering::SeqCst) + shared.detail.load(Ordering::SeqCst) > 0;
        shared.warm.resume(steps, activity.as_ref(), busy);
    }
}

/// How long the models stay after the last request: `idle`, or `BACKGROUND_IDLE` while the window is in the
/// background (fork issue #436).
pub(super) fn idle_for(idle: Duration) -> Duration {
    if crate::idle::is_background() { idle.min(crate::idle::BACKGROUND_IDLE) } else { idle }
}

/// Wait for the next request while none is queued. The models go [`idle_for`] after the last request (`last`),
/// whatever panel is open (fork issues #452, #436); meanwhile Core ML's warm-up goes on. A request that comes goes
/// into `queue`; `false` when the session dropped its end of the channel.
pub(super) fn wait(
    rx: &mpsc::Receiver<Job>,
    state: &mut State,
    shared: &Shared,
    idle: Duration,
    last: &mut web_time::Instant,
    queue: &mut VecDeque<Job>,
) -> bool {
    let wait_idle = idle_for(idle);
    let due = keep::unload_at(*last, wait_idle, keep::loaded(state));
    let left = due.map_or(wait_idle, |d| d.saturating_duration_since(web_time::Instant::now()));
    let warming = state.warm.as_ref().is_some_and(|(s, _)| !s.done());
    // (with nothing loaded and nothing warming there is no deadline: it sleeps until a request comes;
    // while loaded, wake at most every 5 s so a transition to background applies `BACKGROUND_IDLE` promptly)
    let got = if state.loaded() || warming {
        let cap = if warming { WARM_RETRY } else { Duration::from_secs(5) };
        rx.recv_timeout(left.min(cap))
    } else {
        rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
    };
    match got {
        Ok(j) => {
            queue.push_back(j);
            true
        }
        Err(RecvTimeoutError::Timeout) => {
            if keep::unload_at(*last, idle_for(idle), keep::loaded(state)).is_none_or(|d| web_time::Instant::now() < d) {
                warm_if_idle(state, shared);
                return true;
            }
            *last = web_time::Instant::now();
            keep::let_go(state, shared, crate::segment::MaskModels { sam3: true, birefnet: true, matting: false });
            true
        }
        Err(RecvTimeoutError::Disconnected) => false,
    }
}

/// The graphics card is first by choice and couldn't run `job` (`retry`: what running it took): Core ML before the CPU
/// (issue #511). Its result, and the notice when Core ML is what ran it.
pub(super) fn attempt_core_ml(
    state: &mut State,
    shared: &Shared,
    job: &mut Job,
    placement: Placement,
    (kind, render): &(Kind, Option<RenderJob>),
) -> (Result<Option<SegMask>, Failure>, Option<String>) {
    *state = State::default();
    (job.kind, job.render) = (kind.clone(), render.clone());
    job.runtime = lightcraft_coreml::Runtime::Automatic;
    let result = attempt(state, shared, job, placement);
    let mut notice = None;
    match &result {
        Ok(_) if state.model.as_ref().is_some_and(|(_, _, m)| m.backend() == "coreml") => {
            shared.card_failed.store(true, Ordering::SeqCst);
            notice = Some(CARD_FAILED.to_string());
        }
        // Core ML fails too: on to the CPU, as chosen
        Err(Failure::Model(_)) => {
            *state = State::default();
            job.runtime = lightcraft_coreml::Runtime::Candle;
        }
        _ => {}
    }
    (result, notice)
}

pub(super) fn remote_clicks(clicks: &[lightcraft_segment::Click]) -> Vec<[f32; 3]> {
    clicks.iter().map(|c| [c.x, c.y, if c.positive { 1.0 } else { 0.0 }]).collect()
}

pub(super) fn remote_boxes(boxes: &[lightcraft_segment::BoxPrompt]) -> Vec<[f32; 5]> {
    boxes.iter().map(|b| [b.x0, b.y0, b.x1, b.y1, if b.positive { 1.0 } else { 0.0 }]).collect()
}

/// An Object selection's clicks and boxes in `region` (normalized, `[x0, y0, x1, y1]`) of the photo, in the region's
/// own coordinates for a zoomed-in pass: clicks outside it are left out, boxes cut to it. `None`: nothing in it adds.
pub(super) fn in_region(
    clicks: &[super::super::Click],
    boxes: &[lightcraft_develop::ObjectBox],
    region: [f64; 4],
) -> Option<(Vec<lightcraft_segment::Click>, Vec<lightcraft_segment::BoxPrompt>)> {
    let (rw, rh) = (region[2] - region[0], region[3] - region[1]);
    let local = |p: lightcraft_geom::Point| lightcraft_geom::Point::new((p.x - region[0]) / rw, (p.y - region[1]) / rh);
    let clicks: Vec<lightcraft_segment::Click> = clicks
        .iter()
        .map(|c| (local(c.at), c.include))
        .filter(|(p, _)| (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y))
        .map(|(p, positive)| lightcraft_segment::Click { x: p.x as f32, y: p.y as f32, positive })
        .collect();
    let boxes: Vec<lightcraft_develop::ObjectBox> =
        boxes.iter().filter_map(|b| lightcraft_develop::ObjectBox::around(b.corners().map(local), b.exclude)).collect();
    let boxes = crate::Session::model_boxes(&boxes);
    (clicks.iter().any(|c| c.positive) || boxes.iter().any(|b| b.positive)).then_some((clicks, boxes))
}
