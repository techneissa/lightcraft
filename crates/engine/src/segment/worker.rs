//! The SAM 3 worker thread: it owns the model and the last encoded photo, and runs every
//! request (load, render the model input, encode, clicks, descriptions, detail passes) in
//! turn. The session only sends jobs and receives outcomes over channels, so no thread ever
//! waits on a lock the model holds, and the UI thread never runs the model.
//!
//! Every job runs under `catch_unwind`: a panic inside candle becomes an error outcome, drops
//! the (possibly inconsistent) model and leaves the worker ready for the next job. The busy
//! counters are decremented by drop guards, so they can't stay stuck. The model is unloaded
//! after [`IDLE_UNLOAD`] without requests (it holds several GB).
//!
//! Where the model runs ([`Sam3Placement`]): on macOS candle runs all of it on the GPU through Metal.
//! Elsewhere candle runs on the CPU, and the backbone (most of the work) on the GPU with
//! `lightcraft-gpu`'s wgpu kernels, unless the GPU is switched off (`LIGHTCRAFT_GPU=0`,
//! `LIGHTCRAFT_GPU_BACKEND=off`, or Settings ▸ Performance ▸ Use the GPU for rendering, as for AI
//! Denoise and faces); a GPU that can't be used or fails on a photo leaves the backbone to the CPU.
//! Settings ▸ Performance ▸ AI masks ▸ CPU ([`Job::cpu`]) puts all of it on the CPU, on every
//! platform, and so do `LIGHTCRAFT_GPU=0` and `LIGHTCRAFT_GPU_BACKEND=off` (macOS included, as
//! for AI Denoise and the face models).
//!
//! Where candle runs the model on the GPU (Metal on macOS), a job that fails there (a panic or an
//! error from candle, e.g. a kernel the GPU's compiler can't build, issue #1974) frees the model
//! and runs once more on the CPU. When that works, the model stays on the CPU for the rest of the
//! session and the job's outcome says so; when it fails too, the GPU wasn't the cause and the next
//! job uses it again. (The wgpu backbone elsewhere falls back to candle by itself, part by part.)
//! [`Backend`] tells the session where it ran and how long the last photo took.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lightcraft_develop::SegMask;
use lightcraft_segment::{
    BackboneAccel, Device, Encoded, Sam3, WeightReader,
    remote::{self, Operation, Request, TEXT_THRESHOLD, concept_logits, text_logits},
};

mod birefnet;
mod keep;
mod warm;

use super::{Input, Prompt, Tag};
use crate::media::RenderJob;

/// Unload the model after this long without a request.
pub const IDLE_UNLOAD: Duration = crate::idle::MODEL_IDLE;

/// What to compute.
#[derive(Clone)]
pub enum Kind {
    /// Load the model and encode the photo (so the first click is fast).
    Prepare,
    /// An Object selection: its clicks and boxes (issue #490).
    Clicks(Vec<lightcraft_segment::Click>, Vec<lightcraft_segment::BoxPrompt>),
    /// Clicks that remove an object (fork, `fork/object-remove.md`): one click takes the whole object.
    ObjectClicks(Vec<lightcraft_segment::Click>),
    Text(String),
    /// Subject, Sky or Background: like `Text`, with the looser score ([`remote::CONCEPT_THRESHOLD`]); `true`: only the main
    /// subject's instances (Subject and Background).
    Concept(String, bool),
    /// Subject or Background by BiRefNet (fork feature, issue #48): `model` says whether SAM 3 (asked for `text`;
    /// `main`: the main subject's instances only), BiRefNet (from `dir`) or both make it; `matting` redraws its edge with
    /// BiRefNet-matting (`fork/hair-edges.md`).
    BiRefNet {
        model: crate::segment::birefnet::SelectionModel,
        text: String,
        main: bool,
        dir: PathBuf,
        matting: Option<crate::hair_edges::HairEdges>,
        /// Where the edge refinement shows (fork, issue #240).
        activity: Option<crate::activity::Activity>,
        /// The engine BiRefNet runs on (issue #264): Core ML when its package is there, else candle.
        runtime: lightcraft_coreml::Runtime,
    },
    /// The photo's subject among its people and animals (`Sam3::segment_subject`); `focus`: where
    /// the camera focused (normalized), when the file records it. No result: the subject is
    /// something else.
    Subject {
        focus: Option<(f32, f32)>,
    },
    /// A zoomed-in pass over `region` (normalized) of the photo, rendered by the job's `render`.
    Detail {
        prompt: Prompt,
        region: [f64; 4],
    },
    /// Let these models go now (fork, issue #407): not a request, nothing replies.
    Release(crate::segment::MaskModels),
    /// Panics (tests of the worker's recovery).
    #[cfg(test)]
    Panic,
    /// Fails like the model on a GPU that can't run it (a panic or a candle error), and
    /// succeeds on the CPU (tests of the CPU fallback).
    #[cfg(test)]
    FailOnGpu {
        panic: bool,
    },
}

/// One request.
pub struct Job {
    /// Monotonic request ID for in-flight tracking.
    pub id: u64,
    /// Cooperative cancellation flag checked between neural network layers.
    pub cancel: Arc<AtomicBool>,
    /// The model folder.
    pub dir: PathBuf,
    /// The user chose the CPU for SAM 3 (Settings ▸ Performance ▸ AI masks).
    pub cpu: bool,
    /// Which photo and look the request is about (the encode cache's key).
    pub key: u64,
    /// Renders the model input when the cache doesn't hold `key` (always for a detail pass).
    pub render: Option<RenderJob>,
    /// The photo's file, when it is missing on disk (for a clearer error if rendering fails).
    pub missing: Option<String>,
    pub kind: Kind,
    pub tag: Tag,
    pub reply: mpsc::Sender<Outcome>,
    pub remote: Option<String>,
    /// Renders the photo at the size a Subject or Background selection's edge is refined at (fork, issue #240).
    pub refine: Option<RenderJob>,
    /// Renders the photo as people parsing sees it (upright, uncropped, default settings, `PARSE_EDGE` long): BiRefNet
    /// Matting mattes this picture for a Subject or Background, so its matte is the one a people parse of the photo
    /// makes, made once for both (fork, issue #240).
    pub plain: Option<RenderJob>,
    /// The finer grids over the selection's edge the job made (fork, issue #240), sent with its result.
    pub detail: Vec<SegMask>,
    /// The engine SAM 3 runs on (issue #268): Core ML when its conversion is installed, else candle. A change loads
    /// the model again.
    pub runtime: lightcraft_coreml::Runtime,
    /// The graphics card is tried first by choice and Core ML is installed: Core ML takes over when it fails
    /// (issue #511).
    pub coreml_fallback: bool,
    /// Where Core ML's warm-up after a load shows (issue #268).
    pub activity: Option<crate::activity::Activity>,
}

/// A finished request: the segmentation (`None`: nothing selected / nothing to report).
pub struct Outcome {
    pub id: u64,
    pub tag: Tag,
    pub result: Result<Option<SegMask>, String>,
    /// A newer request for the same selection came in, or the job was cancelled.
    pub superseded: bool,
    /// Something the user should know besides the result ([`GPU_FAILED`]).
    pub notice: Option<String>,
    /// Finer grids over the selection's edge (fork, issue #240: a refined Subject or Background), stored with it.
    pub detail: Vec<SegMask>,
}

/// The notice of the job after which Core ML runs the model although the graphics card is preferred (issue #511).
pub const CARD_FAILED: &str =
    "The graphics card couldn't run the AI mask model, so Core ML runs it until LightCraft restarts. Details are in the log.";

/// The notice of the job after which the model runs on the CPU.
pub const GPU_FAILED: &str =
    "The GPU couldn't run the AI mask model, so it runs on the CPU until LightCraft restarts (slower). Details are in the log.";

/// Where candle runs the models (BiRefNet's device; SAM 3's within [`Sam3Placement`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    /// On the GPU when there is one (Metal on macOS); a job that fails there is retried on the CPU.
    Gpu,
    /// On the CPU: this build has no GPU path, the environment switches the GPU off, or the model
    /// failed on it.
    Cpu,
}

impl Placement {
    fn initial() -> Self {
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

/// Why a job failed.
#[derive(Debug)]
enum Failure {
    /// The job was cancelled by the user (e.g. mask deleted, undone, or photo switched).
    Cancelled,
    /// The model failed (a candle error, or a panic): on the GPU, the CPU may run it.
    Model(String),
    /// Anything else (no model files, the photo, a remote worker): another device won't help.
    Other(String),
}

impl Failure {
    fn message(self) -> String {
        match self {
            Failure::Cancelled => "cancelled".into(),
            Failure::Model(m) | Failure::Other(m) => m,
        }
    }
}

impl From<String> for Failure {
    fn from(m: String) -> Self {
        Failure::Other(m)
    }
}

impl From<&str> for Failure {
    fn from(m: &str) -> Self {
        Failure::Other(m.into())
    }
}

impl From<lightcraft_segment::Error> for Failure {
    fn from(e: lightcraft_segment::Error) -> Self {
        match e {
            lightcraft_segment::Error::Cancelled => Failure::Cancelled,
            lightcraft_segment::Error::Candle(_) => Failure::Model(e.to_string()),
            other => Failure::Other(other.to_string()),
        }
    }
}

/// Counters the session reads without locking.
#[derive(Default)]
pub struct Shared {
    /// Requests other than detail passes, queued or running.
    pub pending: AtomicUsize,
    /// Detail passes queued or running.
    pub detail: AtomicUsize,
    /// The model is in memory.
    pub loaded: AtomicBool,
    /// Loading the model or encoding a photo right now (the slow parts).
    pub encoding: AtomicBool,
    /// The engine the loaded BiRefNet runs on (`coreml` or `candle`; issue #264).
    pub birefnet_backend: std::sync::Mutex<Option<&'static str>>,
    /// The engine SAM 3 ran its last job on (`coreml` or `candle`; issue #268).
    pub sam3_backend: std::sync::Mutex<Option<&'static str>>,
    /// Core ML's warm-up while the worker is idle (issue #268): [`Worker::submit`] pauses it.
    pub warm: warm::Flags,
    /// Which of SAM 3 (or a remote worker) and BiRefNet are in memory (issue #407; `loaded`: either).
    pub sam3_in: AtomicBool,
    pub birefnet_in: AtomicBool,
    /// The job under way loads a model, or runs one for the first time since its load (Core ML plans it then): the
    /// panel says so instead of "Selecting…" (fork, issue #353).
    pub loading: AtomicBool,
    /// Why SAM 3 runs on the CPU for the rest of the session: it failed on candle's GPU and works on the CPU (`None`:
    /// it didn't). Set by the worker's loop, read where the model loads ([`wanted`]).
    pub gpu_failed: Mutex<Option<String>>,
    /// Candle's graphics card failed on SAM 3 while preferred and Core ML worked: Core ML for the rest of the session.
    pub card_failed: AtomicBool,
    /// Where the model runs and how long the last photo took.
    pub backend: Mutex<Backend>,
    /// Tests: a stub segmenter. When set, each request is kept here as the model would get it and answered with
    /// everything selected; no model loads.
    #[cfg(test)]
    pub stub: Mutex<Option<Vec<Kind>>>,
}

/// Where the model runs, and how long the last photo took (`segment.model.status` → `backend`,
/// Settings ▸ Performance ▸ AI masks).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Backend {
    /// What the backbone (the 32-layer ViT, most of the work) runs on: a GPU's name ("NVIDIA
    /// GeForce RTX 5070 (Vulkan)"), "Metal GPU" or "CPU". `None` until the model first loads.
    pub device: Option<String>,
    /// What runs the backbone: "wgpu" (LightCraft's GPU kernels) or "candle".
    pub runtime: Option<String>,
    /// What runs the rest (the necks and the click and text heads): "CPU" or "Metal GPU", with the parts the GPU
    /// accelerator runs ("CPU; the necks on the GPU").
    pub heads: Option<String>,
    /// Why the backbone runs on the CPU where it could use the GPU: the GPU is switched off, there
    /// is no usable one, or it failed on a photo.
    pub fallback: Option<String>,
    /// The last photo's backbone run, in milliseconds.
    pub encode_ms: Option<u64>,
    /// The last photo's whole analysis before the first click (backbone and click features), in
    /// milliseconds.
    pub analyze_ms: Option<u64>,
}

/// Where the model runs on this machine.
#[derive(Clone, Debug, PartialEq)]
enum Sam3Placement {
    /// All of it in candle on its best device (Metal on macOS).
    Best,
    /// The backbone on the GPU (wgpu), the rest in candle on the CPU.
    GpuBackbone,
    /// All of it in candle on the CPU: the CPU is chosen, or the GPU is switched off (why).
    Cpu(String),
}

/// Where the model runs, for candle's best device being the CPU (`best_is_cpu`), the GPU switched
/// off (`switched_off`: why) or not, and the CPU chosen in Settings (`cpu`) or not. The choice wins
/// on every platform; the GPU switches only govern the wgpu backbone (macOS keeps Metal).
fn placement(best_is_cpu: bool, switched_off: Option<String>, cpu: bool) -> Sam3Placement {
    match (cpu, best_is_cpu, switched_off) {
        (true, _, _) => Sam3Placement::Cpu(super::CPU_CHOSEN.into()),
        (false, false, _) => Sam3Placement::Best,
        (false, true, None) => Sam3Placement::GpuBackbone,
        (false, true, Some(why)) => Sam3Placement::Cpu(why),
    }
}

/// Where the model is to run now: [`placement`], unless candle's GPU failed on it this session (`failed`: why;
/// the CPU until LightCraft restarts) or the environment switches the GPU off (`LIGHTCRAFT_GPU=0`,
/// `LIGHTCRAFT_GPU_BACKEND=off`), which keeps it off Metal too.
fn wanted(best_is_cpu: bool, cpu: bool, failed: Option<&str>) -> Sam3Placement {
    if cpu {
        return placement(best_is_cpu, None, true);
    }
    if let Some(why) = failed {
        return Sam3Placement::Cpu(why.into());
    }
    if let Some(why) = lightcraft_gpu::env_off_reason() {
        return Sam3Placement::Cpu(why.into());
    }
    placement(best_is_cpu, lightcraft_gpu::switched_off(), false)
}

/// Whether a model loaded for `loaded` runs somewhere else than `wanted` (it must load again), candle's best device
/// being the CPU or not (`best_is_cpu`). Two reasons for the CPU are the same place, and so is candle's best device
/// when that is the CPU.
fn moves(loaded: &Sam3Placement, wanted: &Sam3Placement, best_is_cpu: bool) -> bool {
    #[derive(PartialEq)]
    enum Runs {
        Cpu,
        Metal,
        Wgpu,
    }
    let runs = |p: &Sam3Placement| match p {
        Sam3Placement::Best if best_is_cpu => Runs::Cpu,
        Sam3Placement::Best => Runs::Metal,
        Sam3Placement::GpuBackbone => Runs::Wgpu,
        Sam3Placement::Cpu(_) => Runs::Cpu,
    };
    runs(loaded) != runs(wanted)
}

/// Builds the GPU backbone from the checkpoint (`lightcraft_gpu::sam3::backbone`; tests use fakes).
type MakeAccel = fn(&WeightReader) -> Result<Box<dyn BackboneAccel>, String>;

/// Load the model in `dir` as `placement` says, on `best` (candle's best device), through `runtime` (Core ML when its
/// conversion is installed, fork issue #268; the GPU backbone is LightCraft's wgpu kernels whatever it says).
fn load(
    dir: &Path,
    best: Device,
    placement: &Sam3Placement,
    runtime: lightcraft_coreml::Runtime,
    make: MakeAccel,
) -> lightcraft_segment::Result<Sam3> {
    match placement {
        Sam3Placement::Best => Sam3::load_with(dir, best, runtime),
        Sam3Placement::Cpu(_) => Sam3::load_with(dir, Device::Cpu, runtime),
        Sam3Placement::GpuBackbone => Sam3::load_accelerated(dir, Device::Cpu, make),
    }
}

/// Note where the model `m`, just loaded for `placement`, runs.
fn note_loaded(shared: &Shared, m: &Sam3, placement: &Sam3Placement) {
    let mut b = shared.backend.lock().unwrap_or_else(PoisonError::into_inner);
    *b = Backend {
        device: Some(m.backbone_device()),
        runtime: Some(if m.accelerated() { "wgpu" } else { "candle" }.into()),
        heads: Some(m.heads_device()),
        fallback: match placement {
            Sam3Placement::Cpu(why) => Some(why.clone()),
            _ => m.backbone_fallback(),
        },
        encode_ms: None,
        analyze_ms: None,
    };
}

/// Note where the backbone ran a photo (it may have moved to the CPU on the way) and, when it
/// succeeded, how long it took (`encode`).
fn note_run(shared: &Shared, m: &Sam3, encode: Option<Duration>) {
    let mut b = shared.backend.lock().unwrap_or_else(PoisonError::into_inner);
    b.device = Some(m.backbone_device());
    b.runtime = Some(if m.accelerated() { "wgpu" } else { "candle" }.into());
    b.heads = Some(m.heads_device());
    if let Some(why) = m.backbone_fallback() {
        b.fallback = Some(why);
    }
    if let Some(d) = encode {
        b.encode_ms = Some(millis(d));
    }
}

/// Note where the backbone ran a detail pass (a zoomed-in region): not how long it took, since the last photo's
/// times are its whole analysis and the backbone run in it.
fn note_detail(shared: &Shared, m: &Sam3) {
    note_run(shared, m, None);
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Decrements a counter when dropped (also when unwinding).
struct Done<'a>(&'a AtomicUsize);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        let _ = self.0.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(1)));
    }
}

/// Sets a flag while alive.
struct Flag<'a>(&'a AtomicBool);

impl<'a> Flag<'a> {
    fn raise(f: &'a AtomicBool) -> Self {
        f.store(true, Ordering::SeqCst);
        Flag(f)
    }
}

impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Active worker channel for critical OS memory-pressure release (one slot, overwritten on restart so tests never accumulate).
fn register_pressure_channel(tx: &mpsc::Sender<Job>, shared: &Arc<Shared>) {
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

/// The session's handle on the worker thread (started on the first request, restarted if it
/// ever ends).
#[derive(Default)]
pub struct Worker {
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub shared: Arc<Shared>,
}

impl Worker {
    fn counter(&self, job: &Job) -> &AtomicUsize {
        if is_detail(job) { &self.shared.detail } else { &self.shared.pending }
    }

    /// Whether the thread has ended (it never should); its counters are then meaningless.
    fn dead(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| t.is_finished())
    }

    pub fn pending(&self) -> usize {
        if self.dead() { 0 } else { self.shared.pending.load(Ordering::SeqCst) }
    }

    pub fn detail(&self) -> usize {
        if self.dead() { 0 } else { self.shared.detail.load(Ordering::SeqCst) }
    }

    pub fn encoding(&self) -> bool {
        !self.dead() && self.shared.encoding.load(Ordering::SeqCst)
    }

    pub fn loaded(&self) -> bool {
        !self.dead() && self.shared.loaded.load(Ordering::SeqCst)
    }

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

    /// Where the model runs (ran, once unloaded) and how long the last photo took.
    pub fn backend(&self) -> Backend {
        self.shared.backend.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Queue `job`; returns at once.
    pub fn submit(&mut self, job: Job) -> Result<(), String> {
        if self.dead() {
            // a thread that ended took its counters' meaning with it
            self.tx = None;
            self.thread = None;
            self.shared = Arc::new(Shared::default());
        }
        // (a release is no request: nothing shows as working for it)
        if !matches!(job.kind, Kind::Release(_)) {
            self.counter(&job).fetch_add(1, Ordering::SeqCst);
        }
        let job = match &self.tx {
            Some(tx) => match tx.send(job) {
                Ok(()) => {
                    // (after counting the request: the worker reads the count after lowering the flag)
                    self.shared.warm.pause();
                    return Ok(());
                }
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        // (re)start the thread
        let (tx, rx) = mpsc::channel();
        let shared = self.shared.clone();
        match std::thread::Builder::new().name("sam3".into()).spawn(move || run(&rx, &shared, IDLE_UNLOAD, Placement::initial())) {
            Ok(t) => {
                register_pressure_channel(&tx, &self.shared);
                self.thread = Some(t);
                self.tx = Some(tx.clone());
                let sent = tx.send(job).map_err(|_| "the AI mask worker stopped".to_string());
                self.shared.warm.pause();
                sent
            }
            Err(e) => {
                if !matches!(job.kind, Kind::Release(_)) {
                    let _ = self.counter(&job).try_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(1)));
                }
                Err(format!("could not start the AI mask worker: {e}"))
            }
        }
    }
}

/// The model and the last encoded photo.
#[derive(Default)]
struct State {
    model: Option<(PathBuf, lightcraft_coreml::Runtime, Sam3)>,
    /// Where the model was loaded to run, and whether candle's best device was the CPU then.
    placement: Option<(Sam3Placement, bool)>,
    /// Core ML's warm-up of the loaded model, and where its row shows (issue #268).
    warm: Option<(Arc<dyn warm::Steps>, Option<crate::activity::Activity>)>,
    birefnet: Option<(PathBuf, lightcraft_coreml::Runtime, lightcraft_birefnet::BiRefNet)>,
    cache: Option<(u64, Encoded)>,
    remote: Option<(String, remote::Client)>,
}

impl State {
    /// Whether a model is in memory.
    fn loaded(&self) -> bool {
        self.model.is_some() || self.birefnet.is_some() || self.remote.is_some()
    }

    /// Tell the session what is in memory.
    fn publish(&self, shared: &Shared) {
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

/// Whether `later` makes `job` pointless (it asks for the same selection again).
fn supersedes(later: &Job, job: &Job) -> bool {
    match (&later.tag, &job.tag) {
        (Tag::Prepare, Tag::Prepare) => later.key == job.key,
        (Tag::Clicks { photo: a, mask: am, comp: ac, .. }, Tag::Clicks { photo: b, mask: bm, comp: bc, .. }) => (a, am, ac) == (b, bm, bc),
        (Tag::Detail { photo: a, mask: am, comp: ac, .. }, Tag::Detail { photo: b, mask: bm, comp: bc, .. }) => (a, am, ac) == (b, bm, bc),
        _ => false,
    }
}

/// How often an idle worker looks whether Core ML's warm-up can go on (one ran meanwhile, or a user's run held a part).
const WARM_RETRY: Duration = Duration::from_millis(250);

/// Resume Core ML's warm-up of the loaded model when no request waits ([`warm::Flags::resume`]).
fn warm_if_idle(state: &mut State, shared: &Shared) {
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
fn idle_for(idle: Duration) -> Duration {
    if crate::idle::is_background() { idle.min(crate::idle::BACKGROUND_IDLE) } else { idle }
}

/// Wait for the next request while none is queued. The models go [`idle_for`] after the last request (`last`),
/// whatever panel is open (fork issues #452, #436); meanwhile Core ML's warm-up goes on. A request that comes goes
/// into `queue`; `false` when the session dropped its end of the channel.
fn wait(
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

/// The worker's loop. `placement`: where candle may run the models; a job that fails on its GPU (Metal on macOS) is
/// retried on the CPU, which then keeps them for the rest of the session ([`Shared::gpu_failed`]).
fn run(rx: &mpsc::Receiver<Job>, shared: &Shared, idle: Duration, mut placement: Placement) {
    let mut state = State::default();
    let mut queue: VecDeque<Job> = VecDeque::new();
    let mut last = web_time::Instant::now();
    loop {
        if queue.is_empty() {
            // (still empty after the wait: the loop waits again)
            if !wait(rx, &mut state, shared, idle, &mut last, &mut queue) {
                return;
            }
        }
        while let Ok(j) = rx.try_recv() {
            queue.push_back(j);
        }
        let Some(mut job) = queue.pop_front() else { continue };
        if let Kind::Release(models) = job.kind {
            keep::let_go(&mut state, shared, models);
            continue;
        }
        let is_detail = is_detail(&job);
        // counts the job as pending until just before its reply goes out: a caller woken by the
        // reply must not still see the worker busy with it
        let done = Done(if is_detail { &shared.detail } else { &shared.pending });
        if job.cancel.load(Ordering::Relaxed) || queue.iter().any(|later| supersedes(later, &job)) {
            drop(done);
            let _ = job.reply.send(Outcome { id: job.id, tag: job.tag, result: Ok(None), superseded: true, notice: None, detail: Vec::new() });
            continue;
        }
        // on candle's GPU: what a retry on the CPU needs (running the job takes them); SAM 3 on the CPU chosen in
        // Settings has nothing to retry
        let is_remote = (job.remote.is_some() || remote::configured().is_some()) && !matches!(job.kind, Kind::BiRefNet { .. });
        let cpu_chosen = job.cpu && !matches!(job.kind, Kind::BiRefNet { .. });
        let retry = (placement == Placement::Gpu && !is_remote && !cpu_chosen).then(|| (job.kind.clone(), job.render.clone()));
        let sam3 = !matches!(job.kind, Kind::BiRefNet { .. });
        if job.coreml_fallback && shared.card_failed.load(Ordering::SeqCst) {
            (job.runtime, job.coreml_fallback) = (lightcraft_coreml::Runtime::Automatic, false);
        }
        // (a load during the job raises it; it ends with the job)
        let _loading = Flag(&shared.loading);
        let mut result = attempt(&mut state, shared, &mut job, placement);
        let mut notice = None;
        if let (Err(Failure::Model(why)), true, Some(retry)) = (&result, sam3 && job.coreml_fallback, &retry) {
            log::warn!("SAM 3 failed on the graphics card ({why}); trying Core ML");
            (result, notice) = attempt_core_ml(&mut state, shared, &mut job, placement, retry);
        }
        if matches!(result, Err(Failure::Cancelled)) {
            state.publish(shared);
            drop(done);
            let _ = job.reply.send(Outcome { id: job.id, tag: job.tag, result: Ok(None), superseded: true, notice: None, detail: Vec::new() });
            continue;
        }
        let failed_why = match &result {
            Err(Failure::Model(why)) => Some(why.clone()),
            _ => None,
        };
        if let (Some(why), Some((kind, render))) = (failed_why, retry) {
            // the GPU may be the cause (e.g. a kernel its compiler can't build, issue #1974): free
            // the model there and try once on the CPU
            log::warn!("SAM 3 failed on the GPU ({why}); trying the CPU");
            state = State::default();
            (job.kind, job.render) = (kind, render);
            let reason = format!("the GPU couldn't run it ({why}); the CPU until LightCraft restarts");
            *shared.gpu_failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason);
            match attempt(&mut state, shared, &mut job, Placement::Cpu) {
                Ok(r) => {
                    log::warn!("SAM 3 runs on the CPU from now on: it failed on the GPU and works on the CPU");
                    placement = Placement::Cpu;
                    notice = Some(GPU_FAILED.to_string());
                    result = Ok(r);
                }
                Err(Failure::Cancelled) => {
                    // (not known whether the CPU works: the next job uses the GPU again)
                    *shared.gpu_failed.lock().unwrap_or_else(PoisonError::into_inner) = None;
                    state.publish(shared);
                    drop(done);
                    let _ =
                        job.reply.send(Outcome { id: job.id, tag: job.tag, result: Ok(None), superseded: true, notice: None, detail: Vec::new() });
                    continue;
                }
                Err(e) => {
                    // the CPU fails too, so the GPU isn't the cause: the next job uses it again
                    log::warn!("SAM 3 failed on the CPU too: {}", e.message());
                    *shared.gpu_failed.lock().unwrap_or_else(PoisonError::into_inner) = None;
                    state = State::default();
                }
            }
        }
        let result = result.map_err(Failure::message);
        if result.is_err() && !is_detail {
            state.cache = None;
        }
        if let Some((_, _, m)) = &state.model {
            // (Core ML hands the model to candle when it fails on Automatic)
            *shared.sam3_backend.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(m.backend());
        }
        state.publish(shared);
        drop(done);
        let detail = if result.as_ref().is_ok_and(Option::is_some) { std::mem::take(&mut job.detail) } else { Vec::new() };
        let _ = job.reply.send(Outcome { id: job.id, tag: job.tag, result, superseded: false, notice, detail });
        last = web_time::Instant::now();
        while let Ok(j) = rx.try_recv() {
            queue.push_back(j);
        }
        if queue.is_empty() {
            warm_if_idle(&mut state, shared);
        }
    }
}

/// The graphics card is first by choice and couldn't run `job` (`retry`: what running it took): Core ML before the CPU
/// (issue #511). Its result, and the notice when Core ML is what ran it.
fn attempt_core_ml(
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

/// Run `job` with candle's models on `placement` (SAM 3: on the CPU too when [`Shared::gpu_failed`] says the GPU
/// failed this session). A panic is a [`Failure::Model`] and drops what the model kept.
fn attempt(state: &mut State, shared: &Shared, job: &mut Job, placement: Placement) -> Result<Option<SegMask>, Failure> {
    // Pause background model-units measurements while an AI mask job runs so Core ML never loads a second model
    // on top of SAM 3 or stalls SAM 3 behind a 90 s Neural Engine probe (#402).
    let _user_job = crate::model_units::shared().user_job();
    match std::panic::catch_unwind(AssertUnwindSafe(|| run_job(state, shared, job, placement))) {
        Ok(r) => r,
        Err(p) => {
            let why = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
            log::error!("SAM 3 panicked: {why}");
            // don't trust what the model kept: load it again next time
            *state = State::default();
            Err(Failure::Model("the AI model failed unexpectedly (it will be reloaded on the next try)".into()))
        }
    }
}

/// The model for the job's folder and runtime, loading it when needed (and again when the GPU was switched on or off,
/// or the CPU chosen or not: [`Job::cpu`]; or the GPU failed this session: [`Shared::gpu_failed`], see [`wanted`]).
fn model<'a>(state: &'a mut State, shared: &Shared, job: &Job) -> Result<&'a mut Sam3, Failure> {
    let (dir, runtime, cpu) = (job.dir.as_path(), job.runtime, job.cpu);
    let failed = shared.gpu_failed.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let failed = failed.as_deref();
    let now = state.placement.as_ref().map(|(_, best_is_cpu)| wanted(*best_is_cpu, cpu, failed));
    let stale = state.placement.as_ref().zip(now.as_ref()).is_some_and(|((p, best_is_cpu), now)| moves(p, now, *best_is_cpu));
    if let (false, Some((p, _)), Some(now)) = (stale, state.placement.as_mut(), now) {
        // the same device for another reason (the choice, a GPU switch): the model stays, the reason it shows changes
        if *p != now {
            shared.backend.lock().unwrap_or_else(PoisonError::into_inner).fallback = match &now {
                Sam3Placement::Cpu(why) => Some(why.clone()),
                _ => None,
            };
            *p = now;
        }
    }
    if stale || state.model.as_ref().is_none_or(|(d, r, _)| d != dir || *r != runtime) {
        state.model = None;
        state.placement = None;
        state.cache = None;
        // (a running warm-up of the model before was paused by this job's `submit`)
        state.warm = None;
        let _busy = Flag::raise(&shared.encoding);
        // (until the job ends: Core ML plans each part at its first run, fork issue #353)
        shared.loading.store(true, Ordering::SeqCst);
        let t = web_time::Instant::now();
        // with the CPU chosen (or forced) candle's best device isn't asked for (on macOS that sets up Metal):
        // it counts as Metal on macOS and the CPU elsewhere when the choice changes back
        let skip = cpu || failed.is_some() || lightcraft_gpu::env_off_reason().is_some();
        let best = if skip { Device::Cpu } else { lightcraft_segment::best_device() };
        let best_is_cpu = if skip { !cfg!(target_os = "macos") } else { best.is_cpu() };
        let placement = wanted(best_is_cpu, cpu, failed);
        let m = load(dir, best, &placement, runtime, lightcraft_gpu::sam3::backbone)?;
        log::info!(
            "SAM 3 loaded in {:?} ({}): the backbone on the {}, the rest on the {}",
            t.elapsed(),
            m.backend(),
            m.backbone_device(),
            m.heads_device()
        );
        note_loaded(shared, &m, &placement);
        state.warm = m.warm_up().map(|w| (Arc::new(w) as Arc<dyn warm::Steps>, job.activity.clone()));
        state.model = Some((dir.to_path_buf(), runtime, m));
        state.placement = Some((placement, best_is_cpu));
        state.publish(shared);
    }
    state.model.as_mut().map(|(_, _, m)| m).ok_or_else(|| "the model did not load".into())
}

/// Render the model input.
fn render(job: &mut Job) -> Result<Input, String> {
    let r = job.render.take().ok_or("the photo is not available")?.run();
    let img = match r.rendered {
        Ok(r) => r.image,
        Err(e) => {
            return Err(match &job.missing {
                Some(path) => format!(
                    "This photo's file is missing (moved or deleted), so it can't be analyzed for AI masks: {path}. File → Find Missing Photos… can relink it."
                ),
                None => format!("couldn't render the photo for AI masks: {e}"),
            });
        }
    };
    let rgb = img.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    Ok(Input { rgb, w: img.width, h: img.height })
}

/// The model and the encoded photo `job.key` (rendering and encoding it when needed).
/// (`_placement` is BiRefNet's, which shares this: SAM 3 follows [`Job::cpu`] and [`Shared::gpu_failed`].)
fn encoded<'a>(state: &'a mut State, shared: &Shared, job: &mut Job, _placement: Placement) -> Result<(&'a mut Sam3, &'a mut Encoded), Failure> {
    if job.cancel.load(Ordering::Relaxed) {
        return Err(Failure::Cancelled);
    }
    model(state, shared, job)?;
    if job.cancel.load(Ordering::Relaxed) {
        return Err(Failure::Cancelled);
    }
    if state.cache.as_ref().is_none_or(|(k, _)| *k != job.key) {
        state.cache = None;
        let input = render(job)?;
        if job.cancel.load(Ordering::Relaxed) {
            return Err(Failure::Cancelled);
        }
        let _busy = Flag::raise(&shared.encoding);
        let m = state.model.as_mut().map(|(_, _, m)| m).ok_or("the model did not load")?;
        m.set_cancel(Some(job.cancel.clone()));
        let t = web_time::Instant::now();
        let enc = m.encode(&input.rgb, input.w, input.h);
        let encode = t.elapsed();
        note_run(shared, m, None);
        let mut enc = enc?;
        m.prepare_clicks(&mut enc)?;
        let analyze = t.elapsed();
        // both times together, once the whole analysis worked: never one photo's encoder with another's total
        {
            let mut b = shared.backend.lock().unwrap_or_else(PoisonError::into_inner);
            (b.encode_ms, b.analyze_ms) = (Some(millis(encode)), Some(millis(analyze)));
        }
        log::info!(
            "SAM 3 analyzed {}×{} in {analyze:?}: backbone {encode:?} on the {}, click features {:?} on the {}",
            input.w,
            input.h,
            m.backbone_device(),
            analyze.saturating_sub(encode),
            m.heads_device()
        );
        state.cache = Some((job.key, enc));
    }
    let State { model, cache, .. } = state;
    match (model.as_mut(), cache.as_mut()) {
        (Some((_, _, m)), Some((_, e))) => {
            m.set_cancel(Some(job.cancel.clone()));
            Ok((m, e))
        }
        _ => Err("the model is not ready".into()),
    }
}

fn remote_job(state: &mut State, shared: &Shared, job: &mut Job, endpoint: &str) -> Result<Option<SegMask>, String> {
    let _busy = Flag::raise(&shared.encoding);
    if state.remote.as_ref().is_none_or(|(ep, _)| ep != endpoint) {
        state.remote = Some((endpoint.to_string(), remote::Client::connect(endpoint)?));
    }
    let (_, client) = state.remote.as_mut().ok_or("remote SAM unavailable")?;
    let mut region = None;
    let operation = match std::mem::replace(&mut job.kind, Kind::Prepare) {
        Kind::Prepare => Operation::Prepare,
        Kind::Text(text) => Operation::Text(text),
        Kind::Concept(text, main) => Operation::Concept(text, main),
        Kind::BiRefNet { .. } => return Err("BiRefNet runs on this Mac, not on a remote worker".into()),
        Kind::Release(_) => return Ok(None),
        Kind::Clicks(clicks, boxes) if !boxes.is_empty() => Operation::Boxes(remote_clicks(&clicks), remote_boxes(&boxes)),
        Kind::Clicks(clicks, _) | Kind::ObjectClicks(clicks) => Operation::Clicks(remote_clicks(&clicks)),
        Kind::Subject { focus } => Operation::Subject(focus.map(|(x, y)| [x, y])),
        Kind::Detail { prompt, region: r } => {
            region = Some(r);
            let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
            if !(rw > 0.0 && rh > 0.0) {
                return Ok(None);
            }
            match prompt {
                Prompt::Text(text) => Operation::Text(text),
                Prompt::Concept(text, main) => Operation::Concept(text, main),
                Prompt::Clicks(clicks, boxes) => {
                    let Some((clicks, boxes)) = in_region(&clicks, &boxes, r) else { return Ok(None) };
                    if boxes.is_empty() {
                        Operation::Clicks(remote_clicks(&clicks))
                    } else {
                        Operation::Boxes(remote_clicks(&clicks), remote_boxes(&boxes))
                    }
                }
            }
        }
        #[cfg(test)]
        Kind::Panic | Kind::FailOnGpu { .. } => return Err("test panic request".into()),
    };
    let input = if region.is_some() || client.key != Some(job.key) { render(job)? } else { Input { rgb: Vec::new(), w: 0, h: 0 } };
    let request = Request { width: input.w, height: input.h, temporary: region.is_some(), operation };
    let logits = client.request(&request, &input.rgb)?;
    if region.is_none() {
        client.key = Some(job.key);
    }
    Ok(logits.map(|l| match region {
        Some(r) => SegMask::from_logits_in(lightcraft_segment::MASK_SIDE, &l, r),
        None => SegMask::from_logits(lightcraft_segment::MASK_SIDE, &l),
    }))
}

fn remote_clicks(clicks: &[lightcraft_segment::Click]) -> Vec<[f32; 3]> {
    clicks.iter().map(|c| [c.x, c.y, if c.positive { 1.0 } else { 0.0 }]).collect()
}

fn remote_boxes(boxes: &[lightcraft_segment::BoxPrompt]) -> Vec<[f32; 5]> {
    boxes.iter().map(|b| [b.x0, b.y0, b.x1, b.y1, if b.positive { 1.0 } else { 0.0 }]).collect()
}

/// An Object selection's clicks and boxes in `region` (normalized, `[x0, y0, x1, y1]`) of the photo, in the region's
/// own coordinates for a zoomed-in pass: clicks outside it are left out, boxes cut to it. `None`: nothing in it adds.
fn in_region(
    clicks: &[super::Click],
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

fn run_job(state: &mut State, shared: &Shared, job: &mut Job, placement: Placement) -> Result<Option<SegMask>, Failure> {
    if job.cancel.load(Ordering::Relaxed) {
        return Err(Failure::Cancelled);
    }
    #[cfg(test)]
    if let Some(seen) = shared.stub.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        seen.push(job.kind.clone());
        let side = lightcraft_segment::MASK_SIDE;
        return Ok(Some(SegMask::from_logits(side, &vec![1.0; side * side])));
    }
    // BiRefNet runs here, whatever worker SAM 3 would use
    if let Kind::BiRefNet { model, text, main, dir, matting, activity, runtime } = job.kind.clone() {
        let req = birefnet::Request { model, text: &text, main, dir: &dir, matting: matting.as_ref(), activity: activity.as_ref(), runtime };
        return birefnet::run(state, shared, job, placement, &req);
    }
    let remote_target = job.remote.clone().or_else(remote::configured);
    if let Some(endpoint) = remote_target {
        let result = remote_job(state, shared, job, &endpoint);
        if result.is_err() {
            state.remote = None;
        }
        return result.map_err(|e| Failure::Other(format!("Remote SAM 3 failed: {e}. Check the worker and SSH tunnel, then retry.")));
    }
    let side = lightcraft_segment::MASK_SIDE;
    match std::mem::replace(&mut job.kind, Kind::Prepare) {
        Kind::Prepare => {
            encoded(state, shared, job, placement)?;
            Ok(None)
        }
        Kind::Clicks(clicks, boxes) => {
            let (m, enc) = encoded(state, shared, job, placement)?;
            Ok(m.segment_prompt(enc, &clicks, &boxes)?.map(|l| SegMask::from_logits(side, &l)))
        }
        Kind::ObjectClicks(clicks) => {
            let (m, enc) = encoded(state, shared, job, placement)?;
            let p = m.segment_object(enc, &clicks)?;
            Ok(Some(SegMask::from_logits(side, &p.logits)))
        }
        Kind::Text(text) => {
            let (m, enc) = encoded(state, shared, job, placement)?;
            let logits = text_logits(m, enc, &text, TEXT_THRESHOLD, false)?;
            // the text heads may have moved to the CPU on the way (a failure on the GPU)
            shared.backend.lock().unwrap_or_else(PoisonError::into_inner).heads = Some(m.heads_device());
            Ok(logits.map(|l| SegMask::from_logits(side, &l)))
        }
        Kind::Concept(text, main) => {
            let (m, enc) = encoded(state, shared, job, placement)?;
            Ok(concept_logits(m, enc, &text, main)?.map(|l| SegMask::from_logits(side, &l)))
        }
        Kind::BiRefNet { .. } => Err("BiRefNet is run before this point".into()),
        Kind::Release(_) => Ok(None),
        Kind::Subject { focus } => {
            let (m, enc) = encoded(state, shared, job, placement)?;
            // (the reference score threshold, as Describe uses)
            let subject = m.segment_subject(enc, focus, 0.5)?;
            // the text heads may have moved to the CPU on the way (a failure on the GPU), as for Describe
            shared.backend.lock().unwrap_or_else(PoisonError::into_inner).heads = Some(m.heads_device());
            Ok(subject.map(|p| SegMask::from_logits(side, &p.logits)))
        }
        #[cfg(test)]
        #[allow(clippy::panic)]
        Kind::Panic => panic!("a test panic"),
        #[cfg(test)]
        #[allow(clippy::panic)]
        Kind::FailOnGpu { panic } => match shared.gpu_failed.lock().unwrap_or_else(PoisonError::into_inner).is_some() || job.cpu {
            false if panic => panic!("a test panic on the GPU"),
            false => Err(Failure::Model("a test error on the GPU".into())),
            true => Ok(None),
        },
        Kind::Detail { prompt, region } => {
            let input = render(job)?;
            if job.cancel.load(Ordering::Relaxed) {
                return Err(Failure::Cancelled);
            }
            let m = model(state, shared, job)?;
            m.set_cancel(Some(job.cancel.clone()));
            let t = web_time::Instant::now();
            let enc = m.encode(&input.rgb, input.w, input.h);
            note_detail(shared, m);
            let mut enc = enc?;
            let (rw, rh) = (region[2] - region[0], region[3] - region[1]);
            if !(rw > 0.0 && rh > 0.0) {
                return Ok(None);
            }
            let logits = match prompt {
                Prompt::Clicks(clicks, boxes) => {
                    let Some((clicks, boxes)) = in_region(&clicks, &boxes, region) else { return Ok(None) };
                    m.segment_prompt(&mut enc, &clicks, &boxes)?
                }
                Prompt::Text(text) => text_logits(m, &mut enc, &text, TEXT_THRESHOLD, false)?,
                Prompt::Concept(text, main) => concept_logits(m, &mut enc, &text, main)?,
            };
            log::info!("SAM 3 detail pass ({}×{}) in {:?}", input.w, input.h, t.elapsed());
            Ok(logits.map(|l| SegMask::from_logits_in(side, &l, region)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wait (with a generous guard against a hang only) until `done`.
    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let started = std::time::Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(600), "{what} never happened");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Core ML's warm-up after a load shows in the top bar's ring (a row marked background, as the app starts it)
    /// until it ends, and plans every part (issue #268). Needs SAM 3 and its compiled Core ML copy in the shared
    /// models folder (the app makes it at its first load, so nothing is compiled or written here); skipped without.
    #[test]
    fn core_mls_warm_up_shows_in_the_ring_until_it_ends() {
        use lightcraft_segment::coreml;
        let dir = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/ArtCraft/models/sam3"));
        let compiled = |d: &PathBuf| coreml::folder(d).is_some_and(|f| coreml::used_parts(d).iter().all(|p| coreml::paths(&f, *p).1.is_dir()));
        let Some(dir) = dir.filter(|d| lightcraft_coreml::available() && lightcraft_segment::is_model_dir(d) && compiled(d)) else {
            lightcraft_testkit::skip!(Model, "SAM 3 and its compiled Core ML copy are not in the shared models folder");
            return;
        };
        let m = Sam3::load_with(&dir, lightcraft_segment::Device::Cpu, lightcraft_coreml::Runtime::CoreMl).unwrap();
        let steps: Arc<dyn warm::Steps> = Arc::new(m.warm_up().expect("Core ML warms up"));
        let (flags, activity) = (warm::Flags::default(), crate::activity::Activity::default());
        assert!(flags.resume(&steps, Some(&activity), || false));
        let rows = activity.list();
        let row = rows.iter().find(|t| t.kind == "sam3-warm-up").expect("the warm-up has a row");
        assert!(row.background, "the app started it: the ring, not a stack row");
        assert!(!flags.resume(&steps, Some(&activity), || false), "one warm-up at a time");
        wait_until("the end of the warm-up", || !flags.running());
        assert!(steps.done(), "every part planned");
        assert!(activity.list().iter().all(|t| t.kind != "sam3-warm-up"));
    }

    /// Parts that each take as long as the test says.
    struct Gated {
        entered: mpsc::Sender<usize>,
        release: std::sync::Mutex<mpsc::Receiver<()>>,
        ran: AtomicUsize,
    }

    impl warm::Steps for Gated {
        fn step(&self) -> Result<bool, String> {
            let n = self.ran.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.entered.send(n);
            // (a part after the first returns at once: the test has hung up)
            let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(600));
            Ok(n < 5)
        }

        fn done(&self) -> bool {
            self.ran.load(Ordering::SeqCst) >= 5
        }
    }

    /// A request submitted while the warm-up plans a part is answered without waiting for it, and the warm-up stops
    /// after that part instead of going on with the four left (issue #268); it won't start while a request waits.
    #[test]
    fn a_request_during_the_warm_up_is_not_held_behind_its_parts() {
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let gated = Arc::new(Gated { entered: entered_tx, release: std::sync::Mutex::new(release_rx), ran: AtomicUsize::new(0) });
        let steps: Arc<dyn warm::Steps> = gated.clone();
        let mut worker = Worker::default();
        let activity = crate::activity::Activity::default();
        assert!(!worker.shared.warm.resume(&steps, Some(&activity), || true), "a request waits: no warm-up");
        assert!(worker.shared.warm.resume(&steps, Some(&activity), || false));
        assert_eq!(entered.recv_timeout(Duration::from_secs(600)).unwrap(), 1, "the first part is being planned");
        // a request comes (it fails at once: no model files) and is answered while that part still runs
        let (tx, rx) = mpsc::channel();
        worker.submit(job(Tag::Wait, &tx)).unwrap();
        let outcome = rx.recv_timeout(Duration::from_secs(600)).unwrap();
        assert!(outcome.result.is_err());
        assert!(worker.shared.warm.running(), "the part was still being planned");
        release.send(()).unwrap();
        drop(release);
        wait_until("the warm-up stopping", || !worker.shared.warm.running());
        assert_eq!(gated.ran.load(Ordering::SeqCst), 1, "no part after the request");
        assert!(activity.list().iter().all(|t| t.kind != "sam3-warm-up"), "its row went");
    }

    fn job(tag: Tag, reply: &mpsc::Sender<Outcome>) -> Job {
        // an empty folder: loading fails with an error (no model files)
        let dir = std::env::temp_dir().join(format!("lc-sam3-worker-none-{}", std::process::id()));
        Job {
            id: 1,
            cancel: Arc::new(AtomicBool::new(false)),
            dir,
            cpu: false,
            key: 1,
            render: None,
            missing: None,
            kind: Kind::Prepare,
            tag,
            reply: reply.clone(),
            remote: None,
            refine: None,
            plain: None,
            detail: Vec::new(),
            runtime: lightcraft_coreml::Runtime::Automatic,
            coreml_fallback: false,
            activity: None,
        }
    }

    #[test]
    fn errors_come_back_and_the_counters_return_to_zero() {
        let mut w = Worker::default();
        let (tx, rx) = mpsc::channel();
        for _ in 0..3 {
            w.submit(job(Tag::Wait, &tx)).unwrap();
        }
        for _ in 0..3 {
            let o = rx.recv_timeout(Duration::from_secs(30)).unwrap();
            assert!(o.result.unwrap_err().contains("not found"));
        }
        let t = web_time::Instant::now();
        while w.pending() > 0 && t.elapsed() < Duration::from_secs(5) {
            std::thread::yield_now();
        }
        assert_eq!(w.pending(), 0);
        assert!(!w.encoding() && !w.loaded());
    }

    #[test]
    fn a_panic_in_a_job_is_an_error_and_the_worker_carries_on() {
        let shared = Shared::default();
        let (tx, rx) = mpsc::channel();
        let (jtx, jrx) = mpsc::channel();
        let mut j = job(Tag::Wait, &tx);
        j.kind = Kind::Panic;
        jtx.send(j).unwrap();
        jtx.send(job(Tag::Wait, &tx)).unwrap();
        shared.pending.store(2, Ordering::SeqCst);
        drop(jtx);
        run(&jrx, &shared, Duration::from_secs(60), Placement::Cpu);
        let first = rx.recv().unwrap();
        assert!(first.result.unwrap_err().contains("failed unexpectedly"));
        let second = rx.recv().unwrap();
        assert!(second.result.is_err(), "the next job still runs");
        assert_eq!(shared.pending.load(Ordering::SeqCst), 0, "counters reset");
        assert!(!shared.encoding.load(Ordering::SeqCst));
    }

    #[test]
    fn a_newer_request_for_the_same_selection_supersedes_a_queued_one() {
        let (tx, rx) = mpsc::channel();
        let (jtx, jrx) = mpsc::channel();
        let clicks = |n: usize| Tag::Clicks {
            photo: lightcraft_catalog::PhotoId(1),
            mask: 1,
            comp: 0,
            hint: vec![lightcraft_geom::Point::new(0.5, 0.5); n],
            exclude: vec![],
            boxes: vec![],
        };
        for n in 1..=3 {
            jtx.send(job(clicks(n), &tx)).unwrap();
        }
        drop(jtx);
        let shared = Shared::default();
        shared.pending.store(3, Ordering::SeqCst);
        run(&jrx, &shared, Duration::from_secs(60), Placement::Cpu);
        let out: Vec<Outcome> = rx.try_iter().collect();
        assert_eq!(out.len(), 3);
        assert!(out[0].superseded && out[1].superseded && !out[2].superseded);
        assert_eq!(shared.pending.load(Ordering::SeqCst), 0);
    }

    /// A model folder whose checkpoint holds no tensors: it loads with an accelerator, never in candle.
    #[allow(clippy::unwrap_used)]
    fn empty_model(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-sam3-worker-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut st = 2u64.to_le_bytes().to_vec();
        st.extend_from_slice(b"{}");
        std::fs::write(dir.join(lightcraft_segment::WEIGHTS_FILE), st).unwrap();
        std::fs::write(dir.join("vocab.json"), "{}").unwrap();
        std::fs::write(dir.join("merges.txt"), "").unwrap();
        dir
    }

    /// A GPU backbone that answers with zeros, or fails on every photo.
    struct FakeGpu(bool);

    impl BackboneAccel for FakeGpu {
        fn forward(&self, _: &[f32]) -> Result<Vec<f32>, String> {
            if self.0 { Err("device lost".into()) } else { Ok(vec![0.0; 1024 * 72 * 72]) }
        }
        fn device(&self) -> String {
            "Fake GPU (Vulkan)".into()
        }
    }

    fn fake_gpu(_: &WeightReader) -> Result<Box<dyn BackboneAccel>, String> {
        Ok(Box::new(FakeGpu(false)))
    }

    fn failing_gpu(_: &WeightReader) -> Result<Box<dyn BackboneAccel>, String> {
        Ok(Box::new(FakeGpu(true)))
    }

    fn no_gpu(_: &WeightReader) -> Result<Box<dyn BackboneAccel>, String> {
        Err("no GPU adapter".into())
    }

    #[allow(clippy::panic)]
    fn never(_: &WeightReader) -> Result<Box<dyn BackboneAccel>, String> {
        panic!("the GPU backbone was built")
    }

    #[allow(clippy::unwrap_used)]
    fn backend(shared: &Shared) -> Backend {
        shared.backend.lock().unwrap().clone()
    }

    #[test]
    fn the_backbone_goes_to_the_gpu_only_where_candle_has_none_and_the_gpu_is_on() {
        // macOS: candle runs everything on Metal, as before (the GPU switches are wgpu's)
        assert_eq!(placement(false, None, false), Sam3Placement::Best);
        assert_eq!(placement(false, Some("disabled by LIGHTCRAFT_GPU=0".into()), false), Sam3Placement::Best);
        // elsewhere: the backbone on the GPU unless it is switched off
        assert_eq!(placement(true, None, false), Sam3Placement::GpuBackbone);
        let off = "disabled by the GPU rendering preference (app.gpu)";
        assert_eq!(placement(true, Some(off.into()), false), Sam3Placement::Cpu(off.into()));
    }

    #[test]
    fn the_cpu_chosen_in_settings_wins_on_every_platform() {
        let chosen = Sam3Placement::Cpu(super::super::CPU_CHOSEN.into());
        // macOS (Metal) and elsewhere, the GPU on or off
        for best_is_cpu in [false, true] {
            for off in [None, Some("disabled by LIGHTCRAFT_GPU=0".to_string())] {
                assert_eq!(placement(best_is_cpu, off.clone(), true), chosen, "{best_is_cpu} {off:?}");
            }
        }
        assert_eq!(super::super::CPU_CHOSEN, "the CPU is chosen in Settings (AI masks)");
    }

    #[test]
    fn switching_the_gpu_or_the_choice_reloads_only_a_model_it_moves() {
        let cpu = |why: &str| Sam3Placement::Cpu(why.into());
        let chosen = || placement(true, None, true);
        // the GPU switch: Metal stays; the wgpu backbone goes to the CPU and back
        assert!(!moves(&Sam3Placement::Best, &placement(false, Some("off".into()), false), false));
        assert!(moves(&Sam3Placement::GpuBackbone, &placement(true, Some("off".into()), false), true));
        assert!(moves(&cpu("off"), &placement(true, None, false), true));
        // without a GPU backbone candle's best device is the CPU: the GPU switch moves nothing
        assert!(!moves(&Sam3Placement::Best, &cpu("off"), true));
        assert!(!moves(&cpu("off"), &Sam3Placement::Best, true));
        // the choice: Metal (macOS) or the GPU backbone to the CPU and back
        assert!(moves(&Sam3Placement::Best, &placement(false, None, true), false));
        assert!(moves(&placement(false, None, true), &placement(false, None, false), false));
        assert!(moves(&Sam3Placement::GpuBackbone, &chosen(), true));
        // the CPU for one reason or the other: it stays loaded
        assert!(!moves(&cpu("disabled by LIGHTCRAFT_GPU=0"), &chosen(), true));
        assert!(!moves(&chosen(), &cpu("disabled by LIGHTCRAFT_GPU=0"), false));
        assert!(!moves(&Sam3Placement::GpuBackbone, &placement(true, None, false), true));
    }

    #[test]
    fn with_the_cpu_chosen_the_gpu_backbone_is_never_built() {
        let dir = empty_model("chosen");
        // candle loads on the CPU (and fails: the checkpoint is empty), without touching the GPU
        assert!(load(&dir, Device::Cpu, &placement(true, None, true), Default::default(), never).is_err());
        assert!(load(&dir, Device::Cpu, &placement(false, None, true), Default::default(), never).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_gpu_backbone_loads_and_reports_where_it_runs() {
        let dir = empty_model("gpu");
        let mut m = load(&dir, Device::Cpu, &Sam3Placement::GpuBackbone, Default::default(), fake_gpu).unwrap();
        let shared = Shared::default();
        note_loaded(&shared, &m, &Sam3Placement::GpuBackbone);
        let b = backend(&shared);
        assert_eq!(
            (b.device.as_deref(), b.runtime.as_deref(), b.heads.as_deref(), b.fallback.as_deref()),
            (Some("Fake GPU (Vulkan)"), Some("wgpu"), Some("CPU"), None)
        );
        let enc = m.encode(&[0; 8 * 8 * 3], 8, 8);
        note_run(&shared, &m, enc.is_ok().then_some(Duration::from_millis(812)));
        assert_eq!(backend(&shared).encode_ms, Some(812));
        let json = serde_json::to_value(backend(&shared)).unwrap();
        assert_eq!(json["device"], "Fake GPU (Vulkan)");
        assert_eq!(json["encodeMs"], 812);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn with_the_gpu_switched_off_the_gpu_backbone_is_never_built() {
        let dir = empty_model("off");
        let off = Sam3Placement::Cpu("disabled by LIGHTCRAFT_GPU_BACKEND=off".into());
        // candle loads (and fails: the checkpoint is empty), without touching the GPU
        assert!(load(&dir, Device::Cpu, &off, Default::default(), never).is_err());
        assert!(load(&dir, Device::Cpu, &Sam3Placement::Best, Default::default(), never).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_gpu_that_cannot_be_used_leaves_the_backbone_to_the_cpu() {
        let dir = empty_model("nogpu");
        // without an adapter candle loads the backbone (failing here only for the empty checkpoint)
        let e = load(&dir, Device::Cpu, &Sam3Placement::GpuBackbone, Default::default(), no_gpu).err().unwrap();
        assert!(!e.to_string().contains("no GPU adapter"), "{e}");
        // a GPU that fails on a photo: the CPU takes over, and the status says why
        let mut m = load(&dir, Device::Cpu, &Sam3Placement::GpuBackbone, Default::default(), failing_gpu).unwrap();
        let shared = Shared::default();
        note_loaded(&shared, &m, &Sam3Placement::GpuBackbone);
        assert_eq!(backend(&shared).runtime.as_deref(), Some("wgpu"));
        let enc = m.encode(&[0; 8 * 8 * 3], 8, 8);
        note_run(&shared, &m, enc.is_ok().then_some(Duration::from_millis(1)));
        let b = backend(&shared);
        assert_eq!((b.device.as_deref(), b.runtime.as_deref()), (Some("CPU"), Some("candle")));
        assert!(b.fallback.as_deref().is_some_and(|f| f.contains("device lost")), "{b:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_environment_switches_and_a_failed_gpu_keep_the_model_on_the_cpu_also_on_macos() {
        // candle's GPU failed this session: the CPU, with the reason, wherever candle has a GPU or not
        for best_is_cpu in [false, true] {
            assert_eq!(wanted(best_is_cpu, false, Some("the GPU couldn't run it")), Sam3Placement::Cpu("the GPU couldn't run it".into()));
        }
        // the CPU chosen in Settings still says so
        assert_eq!(wanted(false, true, Some("x")), Sam3Placement::Cpu(super::super::CPU_CHOSEN.into()));
        // otherwise as `placement`, with the environment switches deciding for Metal too
        let want = match lightcraft_gpu::env_off_reason() {
            Some(why) => Sam3Placement::Cpu(why.into()),
            None => Sam3Placement::Best,
        };
        assert_eq!(wanted(false, false, None), want);
    }

    /// Run `kinds` in turn on a worker where candle has a GPU (`metal`) or not, the CPU chosen or not; their outcomes.
    fn run_kinds(metal: bool, cpu: bool, kinds: Vec<Kind>) -> Vec<Outcome> {
        let (tx, rx) = mpsc::channel();
        let (jtx, jrx) = mpsc::channel();
        let shared = Shared::default();
        shared.pending.store(kinds.len(), Ordering::SeqCst);
        for kind in kinds {
            let mut j = job(Tag::Wait, &tx);
            j.kind = kind;
            j.cpu = cpu;
            jtx.send(j).unwrap();
        }
        drop(jtx);
        run(&jrx, &shared, Duration::from_secs(60), if metal { Placement::Gpu } else { Placement::Cpu });
        assert_eq!(shared.pending.load(Ordering::SeqCst), 0, "counters reset");
        assert!(!shared.encoding.load(Ordering::SeqCst));
        rx.try_iter().collect()
    }

    /// The tests of the CPU fallback assume the GPU isn't switched off in the environment (it never is tried then).
    fn gpu_allowed() -> bool {
        let ok = lightcraft_gpu::env_off_reason().is_none();
        if !ok {
            lightcraft_testkit::skip!(Gpu, "the GPU is switched off in the environment");
        }
        ok
    }

    #[test]
    fn a_job_that_panics_on_the_gpu_runs_on_the_cpu_and_so_do_the_next_ones() {
        if !gpu_allowed() {
            return;
        }
        // issue #1974: candle panics compiling a Metal kernel the GPU's compiler can't build
        let out = run_kinds(true, false, vec![Kind::FailOnGpu { panic: true }, Kind::FailOnGpu { panic: true }]);
        assert_eq!(out.len(), 2);
        assert!(matches!(out[0].result, Ok(None)), "retried on the CPU: {:?}", out[0].result.as_ref().err());
        assert_eq!(out[0].notice.as_deref(), Some(GPU_FAILED));
        assert!(matches!(out[1].result, Ok(None)), "the next job starts on the CPU");
        assert_eq!(out[1].notice, None, "said once");
    }

    #[test]
    fn a_model_error_on_the_gpu_is_retried_on_the_cpu_too() {
        if !gpu_allowed() {
            return;
        }
        let out = run_kinds(true, false, vec![Kind::FailOnGpu { panic: false }]);
        assert!(matches!(out[0].result, Ok(None)));
        assert_eq!(out[0].notice.as_deref(), Some(GPU_FAILED));
    }

    #[test]
    fn a_job_that_fails_on_the_cpu_too_keeps_the_gpu() {
        if !gpu_allowed() {
            return;
        }
        let out = run_kinds(true, false, vec![Kind::Panic, Kind::FailOnGpu { panic: true }]);
        assert!(out[0].result.as_ref().unwrap_err().contains("failed unexpectedly"), "reported as before");
        assert_eq!(out[0].notice, None);
        // the next job still starts on the GPU, fails there and works on the CPU
        assert!(matches!(out[1].result, Ok(None)));
        assert_eq!(out[1].notice.as_deref(), Some(GPU_FAILED));
    }

    #[test]
    fn missing_model_files_are_not_retried_on_the_cpu() {
        let out = run_kinds(true, false, vec![Kind::Prepare]);
        assert!(out[0].result.as_ref().unwrap_err().contains("not found"));
        assert_eq!(out[0].notice, None);
    }

    #[test]
    fn a_worker_on_the_cpu_never_tries_the_gpu() {
        // the CPU chosen in Settings, and a build where candle has no GPU
        for (metal, cpu) in [(true, true), (false, true)] {
            let out = run_kinds(metal, cpu, vec![Kind::FailOnGpu { panic: true }]);
            assert!(matches!(out[0].result, Ok(None)));
            assert_eq!(out[0].notice, None);
        }
        // no GPU path (not macOS): a failure is reported, not retried
        let out = run_kinds(false, false, vec![Kind::FailOnGpu { panic: false }]);
        assert!(out[0].result.is_err());
        assert_eq!(out[0].notice, None);
    }

    #[test]
    fn a_cpu_model_kept_for_another_reason_shows_that_reason() {
        let dir = empty_model("reason");
        let shared = Shared::default();
        let mut state = State::default();
        let chosen = Sam3Placement::Cpu(super::super::CPU_CHOSEN.into());
        // loaded with the CPU chosen (put there by hand: the empty checkpoint doesn't load)
        state.placement = Some((chosen.clone(), true));
        shared.backend.lock().unwrap().fallback = Some(super::super::CPU_CHOSEN.into());
        // the choice goes back to Automatic while the CPU stays for another reason: the new reason shows (the reload
        // that follows here is only because no model was in memory)
        let why = "the GPU couldn't run it";
        *shared.gpu_failed.lock().unwrap() = Some(why.into());
        let (tx, _rx) = mpsc::channel();
        let mut j = job(Tag::Wait, &tx);
        j.dir = dir.clone();
        let _ = model(&mut state, &shared, &j);
        assert_eq!(backend(&shared).fallback.as_deref(), Some(why));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_detail_pass_leaves_the_last_photos_times_alone() {
        let dir = empty_model("detail");
        let mut m = load(&dir, Device::Cpu, &Sam3Placement::GpuBackbone, Default::default(), failing_gpu).unwrap();
        let shared = Shared::default();
        note_loaded(&shared, &m, &Sam3Placement::GpuBackbone);
        {
            let mut b = shared.backend.lock().unwrap();
            (b.encode_ms, b.analyze_ms) = (Some(812), Some(900));
        }
        // the zoomed-in region: the GPU fails on it, and the status says where the backbone runs now
        let _ = m.encode(&[0; 8 * 8 * 3], 8, 8);
        note_detail(&shared, &m);
        let b = backend(&shared);
        assert_eq!((b.device.as_deref(), b.runtime.as_deref()), (Some("CPU"), Some("candle")));
        assert!(b.fallback.as_deref().is_some_and(|f| f.contains("device lost")), "{b:?}");
        assert_eq!((b.encode_ms, b.analyze_ms), (Some(812), Some(900)), "the last photo's times");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
