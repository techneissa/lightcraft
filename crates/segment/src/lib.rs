//! SAM 3 (Segment Anything with Concepts, Meta, 2025) inference in pure Rust on candle.
//!
//! - **Point prompts** ([`Sam3::segment_clicks`]): positive and negative clicks select one
//!   object, via SAM 3's interactive (SAM 2 style) prompt encoder and mask decoder.
//! - **Box prompts** ([`Sam3::segment_prompt`], issue #490): a box around an object selects it, clicks refine, and a
//!   box can take an object away ([`boxes`]). Core ML's converted decoder knows clicks only: candle's decoder runs a
//!   box, on Core ML's click features when the photo has them.
//! - **Text prompts** ([`Sam3::segment_text`]): a noun phrase ("the red car", "sky") selects
//!   every instance of that concept, via the CLIP text encoder and the DETR detector. The fixed
//!   phrases of Subject, Sky and Background ([`Sam3::segment_concept`]) keep their text features
//!   beside the model ([`stored`], issue #437), so the text encoder loads only for Describe.
//!
//! The expensive part, the 32-layer ViT over the 1008 × 1008 input, runs once per image
//! ([`Sam3::encode`]); each click or prompt then reuses the [`Encoded`] features.
//!
//! On a Mac with its Core ML conversion installed the model runs through Core ML ([`coreml`], issue #268), candle
//! staying the reference and the fallback ([`Sam3::load_with`]). Otherwise candle runs it on the GPU through Metal
//! ([`Sam3::load`]) or on the CPU, and the backbone, most of the work, can run outside candle on an accelerator, with
//! the two necks after it ([`BackboneAccel`]: `lightcraft-gpu`'s wgpu kernels on Vulkan / DX12, loaded with
//! [`Sam3::load_accelerated`]); when that can't be built or fails on a photo, the candle backbone takes over
//! ([`Sam3::backbone_fallback`] says why; not while the app is closing: [`BackboneAccel::closing`]). The accelerator
//! can also run the text detector's DETR encoder and mask decoder (else, or once it fails, candle does:
//! [`Sam3::detr_fallback`], [`Sam3::mask_fallback`]). The weights are not part of LightCraft: they are the `facebook/sam3` checkpoint (SAM License),
//! read from a directory the user downloads them to ([`Sam3::load`]).
//!
//! Ported from the Hugging Face `transformers` implementation (Apache-2.0); see `NOTICE`.
//! This crate is therefore licensed under the Apache License 2.0 only (not the MIT option of
//! the rest of LightCraft). No UI dependencies (L3).
//!
//! [`fetch`] downloads the model, only when the user asks for it (from configurable mirrors,
//! verified before use). Nothing in LightCraft requires the model: without it, AI masks report
//! that it isn't installed and everything else works.
//!
//! Modified work (Apache License 2.0, §4(b)): ported by the LightCraft contributors in 2026 from
//! the Python/PyTorch SAM 3 code of Hugging Face Transformers (`src/transformers/models/sam3` and `sam3_tracker`), Copyright The HuggingFace
//! Team and Meta Platforms, Inc.; translated to Rust on candle and restructured. See NOTICE.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(not(target_arch = "wasm32"))]
pub mod boxes;
#[cfg(not(target_arch = "wasm32"))]
mod clip;
#[cfg(not(target_arch = "wasm32"))]
pub mod coreml;
#[cfg(not(target_arch = "wasm32"))]
mod cpu;
#[cfg(not(target_arch = "wasm32"))]
mod detector;
#[cfg(not(target_arch = "wasm32"))]
pub mod fetch;
pub mod mask;
#[cfg(not(target_arch = "wasm32"))]
mod neck;
#[cfg(not(target_arch = "wasm32"))]
mod nn;
#[cfg(not(target_arch = "wasm32"))]
pub mod remote;
#[cfg(not(target_arch = "wasm32"))]
pub mod stored;
pub mod tokenizer;
#[cfg(not(target_arch = "wasm32"))]
mod tracker;
#[cfg(not(target_arch = "wasm32"))]
mod vit;
#[cfg(not(target_arch = "wasm32"))]
mod weights;
pub mod whole;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
pub use candle_core::Device;
#[cfg(not(target_arch = "wasm32"))]
use candle_core::{DType, Tensor};
#[cfg(not(target_arch = "wasm32"))]
use candle_nn::VarBuilder;

#[cfg(not(target_arch = "wasm32"))]
pub use boxes::BoxPrompt;
#[cfg(not(target_arch = "wasm32"))]
pub use lightcraft_coreml::Runtime;
#[cfg(not(target_arch = "wasm32"))]
pub use tracker::Click;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("SAM 3 model: {0}")]
    Model(String),
    #[error("SAM 3 model files not found in {0} (expected model.safetensors, vocab.json, merges.txt)")]
    Missing(PathBuf),
    #[error("SAM 3 cancelled")]
    Cancelled,
    /// Core ML failed and the runtime is Core ML only (on Automatic candle takes over instead).
    #[error("SAM 3 on Core ML: {0}")]
    CoreMl(String),
    #[cfg(not(target_arch = "wasm32"))]
    #[error(transparent)]
    Candle(#[from] candle_core::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Side of the square model input.
pub const INPUT: usize = 1008;
/// Side of the low-resolution masks the model predicts.
pub const MASK_SIDE: usize = 288;
/// Most clicks one Object selection may carry (the engine's `MAX_CLICKS`).
pub const MAX_CLICKS: usize = 64;
/// Most boxes one Object selection may carry (each is a decoder run of its own, issue #490).
pub const MAX_BOXES: usize = 16;
/// (fork: the Core ML decoder's click slots hold every click the engine allows, so a selection never falls back to
/// candle, or fails, for its number of clicks)
#[cfg(not(target_arch = "wasm32"))]
const _: () = assert!(coreml::MAX_CLICKS >= MAX_CLICKS);
#[cfg(not(target_arch = "wasm32"))]
const _: () = assert!(MASK_SIDE == tracker::LOW_RES && INPUT == vit::IMAGE);

/// What a photo's subject usually is, as concept prompts ([`Sam3::segment_subject`]); anything else
/// (an object, a landscape's feature) is selected at the focus point instead.
pub const SUBJECT_CONCEPTS: &[&str] = &["person", "animal"];

/// The files of a model directory.
pub const WEIGHTS_FILE: &str = "model.safetensors";

/// Whether `dir` holds a usable checkpoint.
pub fn is_model_dir(dir: &Path) -> bool {
    dir.join(WEIGHTS_FILE).is_file() && dir.join("vocab.json").is_file() && dir.join("merges.txt").is_file()
}

#[cfg(not(target_arch = "wasm32"))]
/// Whether [`best_device`] can be a GPU in this build (Metal on macOS). Where it can, a caller that
/// sees the model fail there can load it again with [`Sam3::load_cpu`].
pub const GPU_BUILD: bool = cfg!(target_os = "macos");

#[cfg(not(target_arch = "wasm32"))]
/// The best device here: Metal on macOS (when a GPU is available), else the CPU.
pub fn best_device() -> Device {
    #[cfg(target_os = "macos")]
    if let Ok(d) = Device::new_metal(0) {
        return d;
    }
    Device::Cpu
}

/// Where the backbone's weights are in the checkpoint.
pub const BACKBONE_PREFIX: &str = "detector_model.vision_encoder.backbone";

#[cfg(not(target_arch = "wasm32"))]
/// The vision backbone run outside candle (the wgpu compute kernels of `lightcraft-gpu` on
/// Vulkan / DX12 / Metal). It computes what the candle ViT computes, so everything after the
/// backbone (necks, heads) stays as it is.
pub trait BackboneAccel: Send + Sync {
    /// `pixels`: `[3, 1008, 1008]` (CHW, normalized to −1..1). Returns the backbone output
    /// `[1024, 72, 72]` (CHW), as the candle ViT's `[1, 1024, 72, 72]` without the batch.
    fn forward(&self, pixels: &[f32]) -> std::result::Result<Vec<f32>, String>;
    /// What it runs on, for logs and Settings (e.g. "NVIDIA GeForce RTX 5070 (Vulkan)").
    fn device(&self) -> String;

    /// Whether the app is closing, so that an `Err` from it is no failure of the accelerator: it stays in use, and the
    /// work ends with that error instead of running in candle (no CPU inference while the app quits).
    fn closing(&self) -> bool {
        false
    }

    /// Whether it runs the necks ([`BackboneAccel::neck`]); when not, they are never asked for and run in candle.
    fn runs_necks(&self) -> bool {
        false
    }

    /// Whether it runs the text detector's DETR encoder ([`BackboneAccel::detr_encoder`]); when not, candle does.
    fn runs_detr_encoder(&self) -> bool {
        false
    }

    /// Whether it runs the text detector's mask decoder ([`BackboneAccel::mask_decoder`]); when not, candle does.
    fn runs_mask_decoder(&self) -> bool {
        false
    }

    /// The feature pyramid of the `which` neck for a backbone output `[1024, 72, 72]` (CHW): the
    /// `n` finest levels, each `[256, s, s]` (CHW; s = 288, 144, 72, 36), as the candle `Neck::forward`.
    /// `Err` when this accelerator doesn't run it (the candle neck runs instead).
    fn neck(&self, which: NeckKind, backbone: &[f32], n: usize) -> std::result::Result<Vec<Vec<f32>>, String> {
        let _ = (which, backbone, n);
        Err("no neck on this accelerator".into())
    }

    /// The detector's DETR encoder (6 layers): the image tokens `[5184, 256]` with their sine
    /// position encoding `pos` `[5184, 256]` attend to themselves and to the prompt `text`
    /// `[32, 256]` (`valid` marks its real tokens). Returns the encoder memory `[5184, 256]`.
    /// `Err` when this accelerator doesn't run it (the candle encoder runs instead).
    fn detr_encoder(&self, image: &[f32], pos: &[f32], text: &[f32], valid: &[bool]) -> std::result::Result<Vec<f32>, String> {
        let _ = (image, pos, text, valid);
        Err("no DETR encoder on this accelerator".into())
    }

    /// The detector's mask decoder: the encoder memory `[5184, 256]` attends to the prompt `text` `[32, 256]` (`valid`
    /// marks its real tokens) and is added to it, the pixel decoder brings that up to 288² with the detector neck's
    /// `levels` `[256, 144, 144]` and `[256, 288, 288]` (CHW), and each of the `rows` `[r, 256]` (1 ≤ r ≤ 256, with
    /// `bias` `[r]`) is a 1 × 1 projection of its output. Returns `[r, 288, 288]` (the detector passes its mask
    /// embeddings with the instance projection folded in: the per-query mask logits). `Err` when this accelerator
    /// doesn't run it (the candle decoder runs instead).
    fn mask_decoder(
        &self,
        memory: &[f32],
        text: &[f32],
        valid: &[bool],
        levels: [&[f32]; 2],
        rows: &[f32],
        bias: &[f32],
    ) -> std::result::Result<Vec<f32>, String> {
        let _ = (memory, text, valid, levels, rows, bias);
        Err("no mask decoder on this accelerator".into())
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// The two feature pyramids of the checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeckKind {
    /// `tracker_neck`: the click decoder's (3 levels).
    Tracker,
    /// `detector_model.vision_encoder.neck`: the text detector's (3 levels).
    Detector,
}

#[cfg(not(target_arch = "wasm32"))]
/// Read access to a checkpoint's tensors (for accelerators that upload weights themselves;
/// cloning shares the open file, so an accelerator can keep one and load more layers later).
#[derive(Clone)]
pub struct WeightReader(Arc<weights::Weights>);

#[cfg(not(target_arch = "wasm32"))]
impl WeightReader {
    /// The checkpoint in a model directory (see [`is_model_dir`]).
    pub fn open(dir: &Path) -> Result<Self> {
        if !is_model_dir(dir) {
            return Err(Error::Missing(dir.to_path_buf()));
        }
        Ok(Self(weights::Weights::open(&dir.join(WEIGHTS_FILE))?))
    }

    /// The stored shape of `name`, without reading its data.
    pub fn shape(&self, name: &str) -> Option<Vec<usize>> {
        self.0.shape(name).map(<[usize]>::to_vec)
    }

    /// Tensor `name`: its shape and its values (f32, row-major).
    pub fn read(&self, name: &str) -> Result<(Vec<usize>, Vec<f32>)> {
        let t = self.0.read(name)?;
        Ok((t.dims().to_vec(), t.flatten_all()?.to_vec1::<f32>()?))
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Prompts whose candle text features are kept in memory: they don't depend on the image, and the same few come back
/// (Subject's "person" on every photo). 32 KB each.
const TEXT_CACHE: usize = 16;

#[cfg(not(target_arch = "wasm32"))]
/// A loaded model. On candle the vision backbone loads with it (unless an accelerator runs it) and the point and text heads on
/// first use; on Core ML candle's parts load only when Core ML fails and candle takes over.
pub struct Sam3 {
    dir: PathBuf,
    device: Device,
    weights: Arc<weights::Weights>,
    backbone: Option<vit::Vit>,
    tracker_neck: Option<neck::Neck>,
    tracker: Option<tracker::Tracker>,
    detector: Option<detector::Detector>,
    /// candle's text encoder: loaded for prompts without stored features, let go after a fixed phrase's run.
    text_encoder: Option<clip::TextEncoder>,
    tokenizer: Option<tokenizer::Tokenizer>,
    /// The stored text features of Core ML's encoder and of candle's ([`stored`]): each engine reads and writes only
    /// its own, whichever runs prompts.
    coreml_store: Option<stored::Store>,
    candle_store: Option<stored::Store>,
    /// The text encoder was loaded for fixed phrases only: it is let go after their run.
    encoder_for_fixed: bool,
    /// [`Sam3::hold_text_encoder`]: several fixed phrases in a row keep it until the hold ends.
    encoder_held: bool,
    /// The key of candle's encoder (the weights' size and time).
    weights_key: String,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Core ML's parts (issue #268); `None`: candle runs everything.
    coreml: Option<Arc<coreml::Parts>>,
    runtime: Runtime,
    /// The accelerator the backbone (and the necks, the DETR encoder, the mask decoder when it runs them) runs on
    /// instead of candle ([`Sam3::load_accelerated`]); `None` once it failed.
    accel: Mutex<Option<Box<dyn BackboneAccel>>>,
    /// Why the accelerator `load_accelerated` was given is not (or no longer) used.
    fallback: Mutex<Option<String>>,
    /// Why the DETR encoder runs in candle although there is an accelerator (it failed there once).
    detr_fallback: OnceLock<String>,
    /// The same for the text detector's mask decoder.
    mask_fallback: OnceLock<String>,
    /// The necks the accelerator failed on: candle runs them from then on.
    necks_off: Mutex<Vec<NeckKind>>,
    /// The latest prompts' token ids and valid marks with their candle text features `[1, 32, 256]`, most recent last.
    texts: VecDeque<(Vec<u32>, Vec<bool>, Tensor)>,
}

#[cfg(not(target_arch = "wasm32"))]
/// An image run through the backbone, with the head-specific features computed on demand.
pub struct Encoded {
    /// candle's backbone (made from Core ML's numbers when candle takes over).
    backbone: Option<Tensor>,
    tracker: Option<tracker::Features>,
    detector: Option<detector::Features>,
    /// Core ML's numbers: the backbone, then the click and prompt features.
    coreml: Option<CoreMlFeatures>,
}

#[cfg(not(target_arch = "wasm32"))]
struct CoreMlFeatures {
    backbone: Vec<f32>,
    click: Option<coreml::ClickFeatures>,
    text: Option<coreml::TextFeatures>,
}

#[cfg(not(target_arch = "wasm32"))]
/// Runs each Core ML part once so its first real run is fast ([`Sam3::warm_up`]); `Send` and `Sync`, for another
/// thread. Cheap to clone. Holds a `Weak` so unloading [`Sam3`] never keeps its Core ML parts pinned in memory
/// (issue #436).
#[derive(Clone)]
pub struct WarmUp(std::sync::Weak<coreml::Parts>);

#[cfg(not(target_arch = "wasm32"))]
impl WarmUp {
    /// Plan the next part not run yet on the GPU (one prediction at most; a part the user is running is skipped);
    /// `false` when none was left or the model was unloaded.
    pub fn step(&self) -> Result<bool> {
        let Some(parts) = self.0.upgrade() else {
            return Ok(false);
        };
        parts.warm_next().map_err(|e| Error::CoreMl(e.to_string()))
    }

    /// Whether every part has run once (or the model was unloaded).
    pub fn done(&self) -> bool {
        self.0.upgrade().is_none_or(|p| p.warmed())
    }

    /// [`WarmUp::step`] until every part has run, `stop` is raised, or the model is unloaded.
    pub fn run(&self, stop: &std::sync::atomic::AtomicBool) -> Result<()> {
        let Some(parts) = self.0.upgrade() else {
            return Ok(());
        };
        parts.warm_up(stop).map_err(|e| Error::CoreMl(e.to_string()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Sam3 {
    fn drop(&mut self) {
        if let Some(parts) = &self.coreml {
            parts.release_all();
        }
    }
}

/// A predicted mask: `MASK_SIDE²` logits over the model's square input (which the image was
/// stretched to), and a confidence 0..1.
#[derive(Clone, Debug)]
pub struct Prediction {
    pub logits: Vec<f32>,
    pub score: f32,
}

#[cfg(not(target_arch = "wasm32"))]
impl Sam3 {
    /// Load from a directory holding `model.safetensors` (the `facebook/sam3` checkpoint in
    /// Hugging Face format), `vocab.json` and `merges.txt`.
    pub fn load(dir: &Path) -> Result<Self> {
        Self::load_on(dir, best_device())
    }

    /// [`Sam3::load`] on the CPU, whatever GPU there is.
    pub fn load_cpu(dir: &Path) -> Result<Self> {
        Self::load_on(dir, Device::Cpu)
    }

    /// [`Sam3::load`] on candle on `device`.
    pub fn load_on(dir: &Path, device: Device) -> Result<Self> {
        Self::load_with(dir, device, Runtime::Candle)
    }

    /// Load on `runtime`: Automatic is Core ML when its packages are beside `dir` ([`coreml::FOLDER`]) and load, else
    /// candle on `device`; Core ML is an error when they can't load ([`Error::CoreMl`]); Candle is candle on `device`.
    /// candle's weights are always needed: candle takes over when Core ML fails on Automatic.
    pub fn load_with(dir: &Path, device: Device, runtime: Runtime) -> Result<Self> {
        Self::load_with_units(dir, device, runtime, coreml::DEFAULT_UNITS)
    }

    /// [`Sam3::load_with`] with Core ML on `units` (the GPU by default; issue #267 picks them per Mac).
    pub fn load_with_units(dir: &Path, device: Device, runtime: Runtime, units: coreml::ComputeUnits) -> Result<Self> {
        if !is_model_dir(dir) {
            return Err(Error::Missing(dir.to_path_buf()));
        }
        let weights = weights::Weights::open(&dir.join(WEIGHTS_FILE))?;
        hugging_face_format(&weights)?;
        let coreml = match runtime {
            Runtime::Candle => None,
            _ => match coreml::Parts::load(dir, units) {
                Ok(parts) => Some(Arc::new(parts)),
                Err(e) if runtime == Runtime::CoreMl => return Err(Error::CoreMl(e.to_string())),
                Err(lightcraft_coreml::Error::Missing(_) | lightcraft_coreml::Error::Unavailable) => None,
                Err(e) => {
                    log::warn!("SAM 3 on Core ML did not load ({e}); using candle");
                    None
                }
            },
        };
        let mut model = Self::unloaded(dir, device, weights, (coreml, runtime), None);
        if model.coreml.is_none() {
            model.vit()?;
        }
        Ok(model)
    }

    /// Load on candle with the backbone on an accelerator `make` builds from the checkpoint, and the rest on `device`.
    /// When `make` fails the candle backbone loads instead, and when the accelerator fails later, [`Sam3::encode`]
    /// falls back to it (logged, not an error), unless the app is closing.
    pub fn load_accelerated(
        dir: &Path,
        device: Device,
        make: impl FnOnce(&WeightReader) -> std::result::Result<Box<dyn BackboneAccel>, String>,
    ) -> Result<Self> {
        let reader = WeightReader::open(dir)?;
        hugging_face_format(&reader.0)?;
        match make(&reader) {
            Ok(accel) => {
                log::info!("SAM 3 backbone on {}", accel.device());
                Ok(Self::unloaded(dir, device, reader.0, (None, Runtime::Candle), Some(accel)))
            }
            Err(e) => {
                log::warn!("SAM 3 backbone accelerator unavailable ({e}); using the {}", device_name(&device));
                let mut model = Self::unloaded(dir, device, reader.0, (None, Runtime::Candle), None);
                *model.fallback.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                model.vit()?;
                Ok(model)
            }
        }
    }

    fn unloaded(
        dir: &Path,
        device: Device,
        weights: Arc<weights::Weights>,
        (coreml, runtime): (Option<Arc<coreml::Parts>>, Runtime),
        accel: Option<Box<dyn BackboneAccel>>,
    ) -> Self {
        Self {
            dir: dir.to_path_buf(),
            device,
            weights,
            backbone: None,
            tracker_neck: None,
            tracker: None,
            detector: None,
            text_encoder: None,
            tokenizer: None,
            coreml_store: None,
            candle_store: None,
            encoder_for_fixed: false,
            encoder_held: false,
            weights_key: stored::weights_key(&dir.join(WEIGHTS_FILE)),
            cancel: None,
            coreml,
            runtime,
            accel: Mutex::new(accel),
            fallback: Mutex::new(None),
            detr_fallback: OnceLock::new(),
            mask_fallback: OnceLock::new(),
            necks_off: Mutex::new(Vec::new()),
            texts: VecDeque::with_capacity(TEXT_CACHE),
        }
    }

    /// The engine the model runs on: `coreml` or `candle`.
    pub fn backend(&self) -> &'static str {
        if self.coreml.is_some() { "coreml" } else { "candle" }
    }

    /// What plans each Core ML part on the GPU before its first real run (once per load), to run on another thread;
    /// `None` on candle. Holds a `Weak` so unloading `Sam3` releases the parts immediately.
    pub fn warm_up(&self) -> Option<WarmUp> {
        self.coreml.as_ref().map(|p| WarmUp(Arc::downgrade(p)))
    }

    /// What the backbone runs on: the accelerator's device, else the candle device ("CPU", "Metal GPU").
    pub fn backbone_device(&self) -> String {
        match &*self.accel.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(a) => a.device(),
            None => device_name(&self.device),
        }
    }

    /// Whether the backbone runs on the accelerator (rather than in candle).
    pub fn accelerated(&self) -> bool {
        self.accel.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Why the backbone runs in candle although an accelerator was offered: it could not be built, or it failed on
    /// a photo (from then on the model stays in candle). `None` when there is no such reason.
    pub fn backbone_fallback(&self) -> Option<String> {
        self.fallback.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Why the text detector's DETR encoder runs in candle although the backbone runs on an accelerator: the
    /// accelerator doesn't run it or failed on it (then it isn't asked again). `None` when there is no such reason.
    pub fn detr_fallback(&self) -> Option<String> {
        self.detr_fallback.get().cloned()
    }

    /// Why the text detector's mask decoder runs in candle although the backbone runs on an accelerator: the
    /// accelerator doesn't run it or failed on it (then it isn't asked again). `None` when there is no such reason.
    pub fn mask_fallback(&self) -> Option<String> {
        self.mask_fallback.get().cloned()
    }

    /// What runs everything after the backbone: the model's device, and which of those parts the accelerator runs
    /// (e.g. "CPU; the necks, the DETR encoder and the mask decoder on the GPU").
    pub fn heads_device(&self) -> String {
        let base = device_name(&self.device);
        // what the accelerator runs (none: there is none any more), less what failed on it
        let (necks, detr, masks) = match self.accel.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            Some(a) => (a.runs_necks(), a.runs_detr_encoder(), a.runs_mask_decoder()),
            None => (false, false, false),
        };
        let mut gpu = Vec::new();
        if necks {
            let off = self.necks_off.lock().unwrap_or_else(PoisonError::into_inner);
            match (off.contains(&NeckKind::Tracker), off.contains(&NeckKind::Detector)) {
                (false, false) => gpu.push("the necks"),
                (false, true) => gpu.push("the click neck"),
                (true, false) => gpu.push("the text neck"),
                (true, true) => {}
            }
        }
        if detr && self.detr_fallback.get().is_none() {
            gpu.push("the DETR encoder");
        }
        if masks && self.mask_fallback.get().is_none() {
            gpu.push("the mask decoder");
        }
        match gpu.split_last() {
            None => base,
            Some((last, [])) => format!("{base}; {last} on the GPU"),
            Some((last, rest)) => format!("{base}; {} and {last} on the GPU", rest.join(", ")),
        }
    }

    /// A Core ML failure in `what`: on Core ML only, an error; on Automatic, candle takes this and every later run.
    fn coreml_failed(&mut self, what: &str, e: lightcraft_coreml::Error) -> Result<()> {
        if self.runtime == Runtime::CoreMl {
            return Err(Error::CoreMl(format!("{what}: {e}")));
        }
        log::warn!("SAM 3 on Core ML failed ({what}: {e}); using candle from now on");
        if let Some(parts) = self.coreml.take() {
            parts.release_all();
        }
        Ok(())
    }

    /// candle's ViT, loaded when first needed.
    fn vit(&mut self) -> Result<&vit::Vit> {
        if self.backbone.is_none() {
            self.backbone = Some(vit::Vit::new(Self::vb(&self.weights, &self.device).pp("detector_model.vision_encoder.backbone"))?);
        }
        self.backbone.as_ref().ok_or_else(|| Error::Model("the backbone did not load".into()))
    }

    /// candle's backbone of `enc`, made from Core ML's numbers when Core ML encoded it.
    fn candle_backbone(&self, enc: &mut Encoded) -> Result<Tensor> {
        if let Some(b) = &enc.backbone {
            return Ok(b.clone());
        }
        let cm = enc.coreml.as_ref().ok_or_else(|| Error::Model("the photo has no backbone".into()))?;
        let t = Tensor::from_vec(cm.backbone.clone(), (1, 1024, vit::GRID, vit::GRID), &self.device)?;
        enc.backbone = Some(t.clone());
        Ok(t)
    }

    /// Install an optional cancellation flag checked between ViT and DETR layers.
    pub fn set_cancel(&mut self, cancel: Option<Arc<std::sync::atomic::AtomicBool>>) {
        self.cancel = cancel;
    }

    fn check_cancel(&self) -> Result<()> {
        if self.cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn vb<'a>(w: &Arc<weights::Weights>, device: &Device) -> VarBuilder<'a> {
        VarBuilder::from_backend(Box::new(weights::Backend(w.clone())), DType::F32, device.clone())
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Run the backbone on an RGB image (8-bit, row-major, `w × h`), stretched to the square
    /// input like the reference preprocessing.
    pub fn encode(&mut self, rgb: &[u8], w: usize, h: usize) -> Result<Encoded> {
        self.encode_values(mask::preprocess(rgb, w, h, INPUT)?)
    }

    /// Run the backbone on preprocessed pixels `[1, 3, 1008, 1008]` (−1..1, row-major): on Core ML when it is loaded,
    /// else (or when Core ML fails on Automatic) on candle.
    pub fn encode_values(&mut self, pixels: Vec<f32>) -> Result<Encoded> {
        if pixels.len() != 3 * INPUT * INPUT {
            return Err(Error::Model(format!("{} pixel values, not 3 × {INPUT}²", pixels.len())));
        }
        if let Some(parts) = self.coreml.clone() {
            self.check_cancel()?;
            match parts.encode(&pixels) {
                Ok(backbone) => {
                    self.check_cancel()?;
                    let coreml = Some(CoreMlFeatures { backbone, click: None, text: None });
                    return Ok(Encoded { backbone: None, tracker: None, detector: None, coreml });
                }
                Err(e) => self.coreml_failed("encoder", e)?,
            }
        }
        let pixels = Tensor::from_vec(pixels, (1, 3, INPUT, INPUT), &self.device)?;
        self.encode_pixels(&pixels)
    }

    /// Run the backbone on preprocessed pixels `[1, 3, 1008, 1008]` (−1..1): on the accelerator when there is one
    /// ([`Sam3::load_accelerated`]), else (or once it failed) candle's.
    pub fn encode_pixels(&mut self, pixels: &Tensor) -> Result<Encoded> {
        self.check_cancel()?;
        let side = vit::GRID;
        {
            let mut accel = self.accel.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(a) = accel.as_ref() {
                let px = pixels.to_device(&Device::Cpu)?.flatten_all()?.to_vec1::<f32>()?;
                // what the necks can't use is a failure too: a wrong size, or NaN / ∞ from a broken kernel
                let want = vit::HIDDEN * side * side;
                let checked = a.forward(&px).and_then(|out| {
                    if out.len() != want {
                        Err(format!("it returned {} values instead of {want}", out.len()))
                    } else if out.iter().any(|v| !v.is_finite()) {
                        Err("it returned values that are not numbers".into())
                    } else {
                        Ok(out)
                    }
                });
                match checked {
                    Ok(out) => {
                        let backbone = Tensor::from_vec(out, (1, vit::HIDDEN, side, side), &self.device)?;
                        return Ok(Encoded { backbone: Some(backbone), tracker: None, detector: None, coreml: None });
                    }
                    Err(e) if a.closing() => return Err(Error::Model(e)),
                    Err(e) => {
                        log::warn!("SAM 3 backbone failed on {} ({e}); using the {} from now on", a.device(), device_name(&self.device));
                        *self.fallback.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("{} failed: {e}", a.device()));
                        *accel = None;
                    }
                }
            }
        }
        let pixels = pixels.to_device(&self.device)?;
        let cancel = self.cancel.clone();
        let backbone = self.vit()?.forward_cancellable(&pixels, cancel.as_deref())?;
        Ok(Encoded { backbone: Some(backbone), tracker: None, detector: None, coreml: None })
    }

    /// The `n` finest levels of the `which` neck for `backbone`, computed by the accelerator and put on the model's
    /// device; `None` when there is no accelerator, it doesn't run this neck or failed on it (logged once; candle
    /// runs that neck from then on). `Err` when the app is closing.
    fn accel_neck(&self, which: NeckKind, backbone: &Tensor, n: usize) -> Result<Option<Vec<Tensor>>> {
        let accel = self.accel.lock().unwrap_or_else(PoisonError::into_inner);
        // an accelerator for the backbone only: the necks run in candle, and that is no failure
        let Some(a) = accel.as_ref().filter(|a| a.runs_necks()) else { return Ok(None) };
        let mut off = self.necks_off.lock().unwrap_or_else(PoisonError::into_inner);
        if off.contains(&which) {
            return Ok(None);
        }
        let run = || -> std::result::Result<Vec<Tensor>, String> {
            let x = backbone.to_device(&Device::Cpu).and_then(|t| t.flatten_all()).and_then(|t| t.to_vec1::<f32>()).map_err(|e| e.to_string())?;
            let levels = a.neck(which, &x, n)?;
            if levels.len() != n {
                return Err(format!("it returned {} levels instead of {n}", levels.len()));
            }
            levels
                .into_iter()
                .enumerate()
                .map(|(i, l)| {
                    // what the heads can't use is a failure too: a wrong size, or NaN / ∞ from a broken kernel
                    let side = tracker::LOW_RES >> i;
                    if l.len() != neck::FPN * side * side {
                        return Err(format!("it returned {} values for level {i} instead of {}", l.len(), neck::FPN * side * side));
                    }
                    // without short-cutting, so that it vectorizes (28 M values)
                    if !l.iter().fold(true, |ok, v| ok & v.is_finite()) {
                        return Err("it returned values that are not numbers".into());
                    }
                    Tensor::from_vec(l, (1, neck::FPN, side, side), &self.device).map_err(|e| e.to_string())
                })
                .collect()
        };
        match run() {
            Ok(levels) => Ok(Some(levels)),
            Err(e) if a.closing() => Err(Error::Model(e)),
            Err(e) => {
                let name = match which {
                    NeckKind::Tracker => "tracker",
                    NeckKind::Detector => "detector",
                };
                log::warn!("SAM 3 {name} neck failed on {} ({e}); using the {} for it from now on", a.device(), device_name(&self.device));
                off.push(which);
                Ok(None)
            }
        }
    }

    /// The `which` neck's three finest levels for `enc`, each `[1, 256, s, s]` (tests and tools): on the
    /// accelerator when it runs it, else in candle.
    pub fn neck_levels(&self, which: NeckKind, enc: &Encoded) -> Result<Vec<Tensor>> {
        let backbone = enc.backbone.as_ref().ok_or_else(|| Error::Model("the photo has no candle backbone".into()))?;
        if let Some(levels) = self.accel_neck(which, backbone, 3)? {
            return Ok(levels);
        }
        let prefix = match which {
            NeckKind::Tracker => "tracker_neck",
            NeckKind::Detector => "detector_model.vision_encoder.neck",
        };
        neck::Neck::new(Self::vb(&self.weights, &self.device).pp(prefix))?.forward(backbone, 3)
    }

    fn tracker_parts(&mut self) -> Result<(&neck::Neck, &tracker::Tracker)> {
        if self.tracker_neck.is_none() {
            self.tracker_neck = Some(neck::Neck::new(Self::vb(&self.weights, &self.device).pp("tracker_neck"))?);
        }
        if self.tracker.is_none() {
            self.tracker = Some(tracker::Tracker::new(Self::vb(&self.weights, &self.device).pp("tracker_model"))?);
        }
        match (&self.tracker_neck, &self.tracker) {
            (Some(n), Some(t)) => Ok((n, t)),
            _ => Err(Error::Model("tracker failed to load".into())),
        }
    }

    /// candle's click decoder and its features of `enc`.
    fn candle_tracker<'a>(&'a mut self, enc: &'a mut Encoded) -> Result<(&'a tracker::Tracker, &'a tracker::Features)> {
        let backbone = if enc.tracker.is_none() { Some(self.candle_backbone(enc)?) } else { None };
        // the tracker neck on the accelerator when it runs it
        let accelerated = match &backbone {
            Some(b) => self.accel_neck(NeckKind::Tracker, b, 3)?,
            None => None,
        };
        let (neck, tracker) = self.tracker_parts()?;
        if let Some(backbone) = backbone {
            let levels = match accelerated {
                Some(levels) => levels,
                None => neck.forward(&backbone, 3)?,
            };
            enc.tracker = Some(tracker.features(&levels)?);
        }
        let f = enc.tracker.as_ref().ok_or_else(|| Error::Model("tracker features".into()))?;
        Ok((tracker, f))
    }

    /// Core ML's click features of `enc`, computed when missing; `None` when candle runs the clicks.
    fn coreml_clicks(&mut self, enc: &mut Encoded) -> Result<Option<Arc<coreml::Parts>>> {
        let (Some(parts), Some(cm)) = (self.coreml.clone(), enc.coreml.as_mut()) else { return Ok(None) };
        if cm.click.is_none() {
            self.check_cancel()?;
            match parts.click_features(&cm.backbone) {
                Ok(f) => cm.click = Some(f),
                Err(e) => {
                    self.coreml_failed("click features", e)?;
                    return Ok(None);
                }
            }
        }
        Ok(Some(parts))
    }

    /// The decoder's outputs for `clicks` on Core ML; `None` when candle runs them.
    fn coreml_heads(&mut self, enc: &mut Encoded, clicks: &[Click]) -> Result<Option<tracker::Heads>> {
        if clicks.len() > coreml::MAX_CLICKS && self.coreml.is_some() {
            if self.runtime == Runtime::CoreMl {
                return Err(Error::CoreMl(format!("at most {} clicks at once", coreml::MAX_CLICKS)));
            }
            return Ok(None);
        }
        let Some(parts) = self.coreml_clicks(enc)? else { return Ok(None) };
        let f = enc.coreml.as_ref().and_then(|c| c.click.as_ref()).ok_or_else(|| Error::Model("click features".into()))?;
        self.check_cancel()?;
        match parts.click_heads(f, clicks) {
            Ok(h) => Ok(Some(h)),
            Err(e) => self.coreml_failed("clicks", e).map(|()| None),
        }
    }

    /// Compute the click decoder's features for `enc` now (so the first click is fast).
    pub fn prepare_clicks(&mut self, enc: &mut Encoded) -> Result<()> {
        if self.coreml_clicks(enc)?.is_none() {
            self.candle_tracker(enc)?;
        }
        Ok(())
    }

    /// Segment one object from clicks (positions normalized to the image, 0..1).
    pub fn segment_clicks(&mut self, enc: &mut Encoded, clicks: &[Click]) -> Result<Prediction> {
        if clicks.is_empty() {
            return Err(Error::Model("no clicks".into()));
        }
        // the prompt grows with every click: the editor takes at most this many (the engine's `MAX_CLICKS`), on
        // candle and on Core ML alike (its slots hold at least as many)
        if clicks.len() > MAX_CLICKS {
            return Err(Error::Model(format!("at most {MAX_CLICKS} clicks, not {}", clicks.len())));
        }
        // one click: SAM's three alternatives, best by predicted IoU; more: the single mask
        let multimask = clicks.len() == 1;
        let p = match self.coreml_heads(enc, clicks)? {
            Some(heads) => heads.pick(multimask)?,
            None => {
                let (tracker, f) = self.candle_tracker(enc)?;
                tracker.predict(f, clicks, multimask)?
            }
        };
        Ok(Prediction { logits: p.logits, score: p.iou * sigmoid(p.object_score) })
    }

    /// Segment one object from a box around it, refined by `clicks` (issue #490). Core ML's converted decoder takes
    /// clicks only (its prompt encoder adds the include and exclude labels, not a box's corners), so candle's decoder
    /// runs it, on Core ML's click features when the photo has them (the backbone is not run again).
    pub fn segment_box(&mut self, enc: &mut Encoded, bbox: BoxPrompt, clicks: &[Click]) -> Result<Prediction> {
        if !bbox.valid() {
            return Err(Error::Model("the box is empty".into()));
        }
        if clicks.len() > MAX_CLICKS {
            return Err(Error::Model(format!("at most {MAX_CLICKS} clicks, not {}", clicks.len())));
        }
        if enc.tracker.is_none()
            && self.coreml_clicks(enc)?.is_some()
            && let Some(c) = enc.coreml.as_ref().and_then(|c| c.click.as_ref())
        {
            enc.tracker = Some(tracker::Features::from_cpu(c.image.clone(), c.s0.clone(), c.s1.clone(), &self.device)?);
        }
        self.check_cancel()?;
        let (tracker, f) = self.candle_tracker(enc)?;
        let p = tracker.predict_box(f, clicks, bbox)?;
        Ok(Prediction { logits: p.logits, score: p.iou * sigmoid(p.object_score) })
    }

    /// An Object selection's logits from its clicks and boxes ([`boxes::runs`], [`boxes::combine`]); without boxes, as
    /// [`Sam3::segment_clicks`]. `None`: nothing is added (only boxes that take away).
    pub fn segment_prompt(&mut self, enc: &mut Encoded, clicks: &[Click], boxes: &[BoxPrompt]) -> Result<Option<Vec<f32>>> {
        if boxes.is_empty() {
            return Ok(Some(self.segment_clicks(enc, clicks)?.logits));
        }
        let mut out = Vec::new();
        for run in boxes::runs(clicks, boxes) {
            let p = match run.bbox {
                Some(b) => self.segment_box(enc, b, &run.clicks)?,
                None => self.segment_clicks(enc, &run.clicks)?,
            };
            out.push((run.subtract, p.logits));
        }
        Ok(boxes::combine(out))
    }

    /// Segment one object to remove it (fork, `fork/object-remove.md`): one include click takes the alternative that
    /// covers the whole object ([`whole::whole_object`]), not the best scoring part; anything else as
    /// [`Sam3::segment_clicks`] (an exclude click narrows as it always did).
    pub fn segment_object(&mut self, enc: &mut Encoded, clicks: &[Click]) -> Result<Prediction> {
        if !(clicks.len() == 1 && clicks.iter().all(|c| c.positive)) {
            return self.segment_clicks(enc, clicks);
        }
        let p = match self.coreml_heads(enc, clicks)? {
            Some(heads) => heads.whole()?,
            None => {
                let (tracker, f) = self.candle_tracker(enc)?;
                tracker.predict_whole(f, clicks)?
            }
        };
        Ok(Prediction { logits: p.logits, score: p.iou * sigmoid(p.object_score) })
    }

    /// The prompt's token ids and which are real tokens.
    fn tokens(&mut self, text: &str) -> Result<(Vec<u32>, Vec<bool>)> {
        if self.tokenizer.is_none() {
            self.tokenizer = Some(tokenizer::Tokenizer::load(&self.dir)?);
        }
        self.tokenizer.as_ref().map(|t| t.encode(text)).ok_or_else(|| Error::Model("the tokenizer did not load".into()))
    }

    /// Whether a text encoder (Core ML's or candle's) is in memory (tests and measurements).
    pub fn text_encoder_loaded(&self) -> bool {
        self.text_encoder.is_some() || self.coreml.as_ref().is_some_and(|p| p.text_encoder_loaded())
    }

    /// The stored text features of Core ML's encoder in `parts`; `None` when the encoder has no key to check them
    /// against (nothing is stored then).
    fn coreml_store(&mut self, parts: &coreml::Parts) -> Option<&mut stored::Store> {
        let key = parts.text_key()?;
        let path = stored::path(&self.dir, &format!("coreml-{:?}", parts.units()).to_lowercase());
        if !self.coreml_store.as_ref().is_some_and(|s| s.is(path.as_deref(), &key)) {
            self.coreml_store = Some(stored::Store::open(path, &key));
        }
        self.coreml_store.as_mut()
    }

    /// The stored text features of candle's encoder on its device.
    fn candle_store(&mut self) -> &mut stored::Store {
        let path = stored::path(&self.dir, if self.device.is_metal() { "candle-metal" } else { "candle-cpu" });
        if !self.candle_store.as_ref().is_some_and(|s| s.is(path.as_deref(), &self.weights_key)) {
            self.candle_store = None;
        }
        let key = self.weights_key.clone();
        self.candle_store.get_or_insert_with(|| stored::Store::open(path, &key))
    }

    /// While `hold` is on, a text encoder loaded for fixed phrases stays loaded (Subject asks for several in a row,
    /// each loading it the first time); turning it off lets such an encoder go. Describe's encoder stays either way.
    pub fn hold_text_encoder(&mut self, hold: bool) {
        self.encoder_held = hold;
        if !hold {
            self.release_fixed_encoder();
        }
    }

    /// Let the text encoder go when it was loaded for fixed phrases only and no hold keeps it.
    fn release_fixed_encoder(&mut self) {
        if !self.encoder_for_fixed || self.encoder_held {
            return;
        }
        self.encoder_for_fixed = false;
        self.text_encoder = None;
        if let Some(p) = &self.coreml {
            p.release_text_encoder();
        }
    }

    /// Whether the encoder that just ran was loaded now (`!had`) for a fixed phrase (`keep`), or is Describe's.
    fn note_encoder_use(&mut self, had: bool, keep: bool) {
        if !keep {
            self.encoder_for_fixed = false;
        } else if !had {
            self.encoder_for_fixed = true;
        }
    }

    /// `phrase`'s text features on Core ML's split prompt model: with `keep` (a fixed phrase), the stored ones, or the
    /// encoder's, then stored, and the encoder let go when it was loaded for them.
    fn coreml_text_features(
        &mut self,
        parts: &coreml::Parts,
        phrase: &str,
        ids: &[u32],
        valid: &[bool],
        keep: bool,
    ) -> lightcraft_coreml::Result<Vec<f32>> {
        if keep && let Some(v) = self.coreml_store(parts).and_then(|s| s.get(phrase)) {
            return Ok(v);
        }
        let had = parts.text_encoder_loaded();
        let v = parts.text_encode(ids, valid)?;
        self.note_encoder_use(had, keep);
        if keep {
            if let Some(s) = self.coreml_store(parts) {
                s.put(phrase, &v);
            }
            self.release_fixed_encoder();
        }
        Ok(v)
    }

    /// `phrase`'s text features `[1, 32, 256]` on candle, as [`Sam3::coreml_text_features`].
    fn candle_text_features(&mut self, phrase: &str, ids: &[u32], valid: &[bool], keep: bool) -> Result<Tensor> {
        if keep && let Some(v) = self.candle_store().get(phrase) {
            return Ok(Tensor::from_vec(v, (1, tokenizer::CONTEXT, neck::FPN), &self.device)?);
        }
        // the same tensor again when the prompt was among the last [`TEXT_CACHE`] (a typed prompt's: a fixed phrase's
        // features are stored beside the model instead, and its encoder let go)
        if !keep && let Some(seen) = self.texts.iter().position(|(i, v, _)| i == ids && v == valid).and_then(|at| self.texts.remove(at)) {
            let t = seen.2.clone();
            self.texts.push_back(seen);
            return Ok(t);
        }
        let had = self.text_encoder.is_some();
        if !had {
            let vb = Self::vb(&self.weights, &self.device).pp("detector_model");
            self.text_encoder = Some(clip::TextEncoder::new(vb.pp("text_encoder.text_model"), vb.pp("text_projection"))?);
        }
        let t = self.text_encoder.as_ref().ok_or_else(|| Error::Model("the text encoder did not load".into()))?.forward(ids, valid)?;
        if !keep {
            if self.texts.len() >= TEXT_CACHE {
                self.texts.pop_front();
            }
            self.texts.push_back((ids.to_vec(), valid.to_vec(), t.clone()));
        }
        self.note_encoder_use(had, keep);
        if keep {
            let v = nn::to_vec(&t)?;
            self.candle_store().put(phrase, &v);
            self.release_fixed_encoder();
        }
        Ok(t)
    }

    /// The prompt `text` on Core ML: `Some(None)` when nothing scores above `threshold` (no masks are made); `None`
    /// when candle runs it. `keep`: a fixed phrase, whose text features are stored.
    fn coreml_text(&mut self, enc: &mut Encoded, text: &str, threshold: f32, main_only: bool, keep: bool) -> Result<Option<Option<Prediction>>> {
        if self.coreml.is_none() || enc.coreml.is_none() {
            return Ok(None);
        }
        let (ids, valid) = self.tokens(text)?;
        let (Some(parts), Some(cm)) = (self.coreml.clone(), enc.coreml.as_mut()) else { return Ok(None) };
        if cm.text.is_none() {
            self.check_cancel()?;
            match parts.text_features(&cm.backbone) {
                Ok(f) => cm.text = Some(f),
                Err(e) => return self.coreml_failed("prompt features", e).map(|()| None),
            }
        }
        let f = cm.text.as_ref().ok_or_else(|| Error::Model("prompt features".into()))?;
        self.check_cancel()?;
        let scores = if parts.split() {
            let features = match self.coreml_text_features(&parts, text, &ids, &valid, keep) {
                Ok(t) => t,
                Err(e) => return self.coreml_failed("text encoder", e).map(|()| None),
            };
            self.check_cancel()?;
            parts.text_detect(f, features, &valid)
        } else {
            parts.text_score(f, &ids, &valid)
        };
        let scores = match scores {
            Ok(s) => s,
            Err(e) => return self.coreml_failed("prompt", e).map(|()| None),
        };
        log::debug!(
            "SAM 3 prompt “{text}” on Core ML: best score {:.3}, presence {:.3}, threshold {threshold}",
            detector::best_score(&scores.logits, scores.presence),
            sigmoid(scores.presence)
        );
        if !detector::any_above(&scores.logits, scores.presence, threshold) {
            return Ok(Some(None));
        }
        self.check_cancel()?;
        let masks = match parts.text_masks(f, &scores, &valid) {
            Ok(m) => m,
            Err(e) => return self.coreml_failed("prompt masks", e).map(|()| None),
        };
        let n = MASK_SIDE * MASK_SIDE;
        let one = |i: usize| masks.masks.get(i * n..(i + 1) * n).map(<[f32]>::to_vec);
        Ok(Some(detector::merge_with(&scores.logits, scores.presence, &masks.semantic, threshold, main_only, one)))
    }

    fn detector(&mut self) -> Result<&detector::Detector> {
        if self.detector.is_none() {
            self.detector = Some(detector::Detector::new(Self::vb(&self.weights, &self.device).pp("detector_model"))?);
        }
        self.detector.as_ref().ok_or_else(|| Error::Model("detector failed to load".into()))
    }

    /// candle's detector, the tokenizer, and where its DETR encoder and mask decoder may run outside candle.
    fn detector_parts(&mut self) -> Result<(&detector::Detector, &tokenizer::Tokenizer, detector::EncoderAccel<'_>)> {
        self.detector()?;
        if self.tokenizer.is_none() {
            self.tokenizer = Some(tokenizer::Tokenizer::load(&self.dir)?);
        }
        match (&self.detector, &self.tokenizer) {
            (Some(d), Some(t)) => {
                Ok((d, t, detector::EncoderAccel { accel: &self.accel, failed: &self.detr_fallback, masks_failed: &self.mask_fallback }))
            }
            _ => Err(Error::Model("detector failed to load".into())),
        }
    }

    /// candle's detector features of `enc`, computed when missing (its neck on the accelerator when it runs it).
    fn candle_detector_features(&mut self, enc: &mut Encoded) -> Result<()> {
        if enc.detector.is_none() {
            let backbone = self.candle_backbone(enc)?;
            let levels = self.accel_neck(NeckKind::Detector, &backbone, 3)?;
            enc.detector = Some(self.detector()?.features(&backbone, levels)?);
        }
        Ok(())
    }

    /// Segment every instance of the concept `text` names. Instances scoring above
    /// `threshold` (0..1, 0.5 is the reference default) are merged into one mask; `None` when
    /// nothing matches.
    pub fn segment_text(&mut self, enc: &mut Encoded, text: &str, threshold: f32) -> Result<Option<Prediction>> {
        self.segment_text_with(enc, text, threshold, false)
    }

    /// [`Sam3::segment_text`]; with `main_only`, only the main subject's instances (the largest and any of at
    /// least a third of its area, [`detector::main_instances`]) are merged.
    pub fn segment_text_with(&mut self, enc: &mut Encoded, text: &str, threshold: f32, main_only: bool) -> Result<Option<Prediction>> {
        self.segment_phrase(enc, text, threshold, main_only, false)
    }

    /// [`Sam3::segment_text_with`] for a fixed phrase (Subject, Sky and Background): its text features are stored
    /// beside the model after its first run and read from there after, so the text encoder is not loaded for it
    /// ([`stored`], issue #437). The mask is the one [`Sam3::segment_text_with`] gives.
    pub fn segment_concept(&mut self, enc: &mut Encoded, text: &str, threshold: f32, main_only: bool) -> Result<Option<Prediction>> {
        self.segment_phrase(enc, text, threshold, main_only, true)
    }

    fn segment_phrase(&mut self, enc: &mut Encoded, text: &str, threshold: f32, main_only: bool, keep: bool) -> Result<Option<Prediction>> {
        self.check_cancel()?;
        if let Some(done) = self.coreml_text(enc, text, threshold, main_only, keep)? {
            return Ok(done);
        }
        let cancel = self.cancel.clone();
        self.candle_detector_features(enc)?;
        let (ids, valid) = self.tokens(text)?;
        let features = self.candle_text_features(text, &ids, &valid, keep)?;
        let (det, _, accel) = self.detector_parts()?;
        let f = enc.detector.as_ref().ok_or_else(|| Error::Model("detector features".into()))?;
        let Some(out) = det.predict_cancellable(f, &features, &valid, (Some(threshold), cancel.as_deref()), &accel)? else {
            return Ok(None);
        };
        Ok(detector::merge(&out, threshold, main_only))
    }

    /// The photo's subject among its people and animals ([`detector::subject`]): the ones the
    /// camera's focus (`focus`, normalized; `None` when the file doesn't record it) falls on, or
    /// without it the most prominent, with whoever is about as large. `None` when the subject is
    /// neither (a focus on something else, or nobody in the photo): select what is at the point.
    pub fn segment_subject(&mut self, enc: &mut Encoded, focus: Option<(f32, f32)>, threshold: f32) -> Result<Option<Prediction>> {
        let held = self.encoder_held;
        self.hold_text_encoder(true);
        let outs = SUBJECT_CONCEPTS.iter().map(|c| self.detect_with(enc, c, true)).collect::<Result<Vec<_>>>();
        self.hold_text_encoder(held);
        Ok(detector::subject(&outs?, threshold, focus))
    }

    /// Raw detector outputs for `text` (tests and tools).
    pub fn detect(&mut self, enc: &mut Encoded, text: &str) -> Result<detector::Output> {
        self.detect_with(enc, text, false)
    }

    /// [`Sam3::detect`] on candle; `keep`: a fixed phrase, whose text features are stored.
    fn detect_with(&mut self, enc: &mut Encoded, text: &str, keep: bool) -> Result<detector::Output> {
        self.candle_detector_features(enc)?;
        let (ids, valid) = self.tokens(text)?;
        let features = self.candle_text_features(text, &ids, &valid, keep)?;
        let (det, _, accel) = self.detector_parts()?;
        let f = enc.detector.as_ref().ok_or_else(|| Error::Model("detector features".into()))?;
        det.predict(f, &features, &valid, &accel)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Encoded {
    /// candle's backbone output `[1, 1024, 72, 72]` (tests); `None` when Core ML encoded the photo.
    pub fn backbone(&self) -> Option<&Tensor> {
        self.backbone.as_ref()
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// A candle device as people call it ("CPU", "Metal GPU").
pub fn device_name(device: &Device) -> String {
    match device {
        Device::Cpu => "CPU".into(),
        Device::Metal(_) => "Metal GPU".into(),
        Device::Cuda(_) => "CUDA GPU".into(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Meta's original checkpoint (`sam3.pt`, or a `sam3.safetensors` conversion of it as on community
/// mirrors) names its tensors differently: say so, rather than name the first tensor it lacks (#3378).
fn hugging_face_format(weights: &weights::Weights) -> Result<()> {
    let first = "detector_model.vision_encoder.backbone.embeddings.patch_embeddings.projection.weight";
    if !weights.contains(first) && (weights.has_prefix("detector.backbone.") || weights.has_prefix("tracker.")) {
        return Err(Error::Model(format!(
            "{WEIGHTS_FILE} is Meta's original checkpoint (sam3.pt, or a sam3.safetensors conversion of it as on community mirrors); \
             LightCraft needs the Hugging Face format: {WEIGHTS_FILE} from facebook/sam3"
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

#[cfg(not(target_arch = "wasm32"))]
pub use detector::Output as DetectorOutput;

#[cfg(not(target_arch = "wasm32"))]
/// Wait for queued GPU work to finish (benchmarks).
pub fn sync(model: &Sam3) -> Result<()> {
    Ok(model.device.synchronize()?)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// A model folder whose checkpoint holds no tensors: enough to load with an accelerator, never to run candle.
    #[allow(clippy::unwrap_used)]
    fn empty_model(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-sam3-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut st = 2u64.to_le_bytes().to_vec();
        st.extend_from_slice(b"{}");
        std::fs::write(dir.join(WEIGHTS_FILE), st).unwrap();
        std::fs::write(dir.join("vocab.json"), "{}").unwrap();
        std::fs::write(dir.join("merges.txt"), "").unwrap();
        dir
    }

    /// Answers with `values` backbone values, all `fill`, or fails.
    struct Fake {
        values: usize,
        fill: f32,
        fail: bool,
    }

    impl BackboneAccel for Fake {
        fn forward(&self, pixels: &[f32]) -> std::result::Result<Vec<f32>, String> {
            assert_eq!(pixels.len(), 3 * INPUT * INPUT);
            if self.fail { Err("device lost".into()) } else { Ok(vec![self.fill; self.values]) }
        }
        fn device(&self) -> String {
            "Fake GPU (Vulkan)".into()
        }
    }

    const FULL: usize = vit::HIDDEN * vit::GRID * vit::GRID;

    fn with(fake: Fake) -> impl FnOnce(&WeightReader) -> std::result::Result<Box<dyn BackboneAccel>, String> {
        move |_| Ok(Box::new(fake))
    }

    #[test]
    fn the_backbone_runs_on_the_accelerator_without_loading_candle() {
        let dir = empty_model("accel");
        let mut m = Sam3::load_accelerated(&dir, Device::Cpu, with(Fake { values: FULL, fill: 0.25, fail: false })).unwrap();
        assert!(m.accelerated());
        assert_eq!(m.backbone_device(), "Fake GPU (Vulkan)");
        assert_eq!(m.backbone_fallback(), None);
        // an accelerator for the backbone only: the rest is candle's
        assert_eq!(m.heads_device(), "CPU");
        let enc = m.encode(&[128; 4 * 3 * 3], 4, 3).unwrap();
        assert_eq!(enc.backbone().unwrap().dims(), [1, vit::HIDDEN, vit::GRID, vit::GRID]);
        assert!(m.backbone.is_none(), "the candle backbone was never loaded");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_accelerator_that_cannot_be_built_leaves_the_backbone_to_candle() {
        let dir = empty_model("nomake");
        // the empty checkpoint has no candle backbone: the load fails, but only after trying it
        let r = Sam3::load_accelerated(&dir, Device::Cpu, |_| Err("no adapter".into()));
        assert!(r.is_err_and(|e| !e.to_string().contains("no adapter")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A backbone of `fill`, and neck levels of the right sizes (filled with their index) for the tracker; for the
    /// detector the third level is cut short (`short`) or holds a NaN.
    struct NeckFake {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        short: bool,
    }

    impl BackboneAccel for NeckFake {
        fn forward(&self, _: &[f32]) -> std::result::Result<Vec<f32>, String> {
            Ok(vec![0.5; FULL])
        }
        fn device(&self) -> String {
            "Fake GPU (Vulkan)".into()
        }
        fn runs_necks(&self) -> bool {
            true
        }
        fn neck(&self, which: NeckKind, backbone: &[f32], n: usize) -> std::result::Result<Vec<Vec<f32>>, String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert_eq!((backbone.len(), backbone[0]), (FULL, 0.5));
            let mut levels: Vec<Vec<f32>> = (0..n).map(|i| vec![i as f32; neck::FPN * (tracker::LOW_RES >> i).pow(2)]).collect();
            if which == NeckKind::Detector {
                if self.short {
                    levels[2].pop();
                } else {
                    levels[2][7] = f32::NAN;
                }
            }
            Ok(levels)
        }
    }

    #[test]
    fn neck_levels_come_from_the_accelerator_and_a_failing_neck_is_left_to_candle() {
        for short in [true, false] {
            let dir = empty_model(&format!("neck-{short}"));
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let fake = NeckFake { calls: calls.clone(), short };
            let mut m = Sam3::load_accelerated(&dir, Device::Cpu, move |_| Ok(Box::new(fake))).unwrap();
            let enc = m.encode(&[128; 4 * 3 * 3], 4, 3).unwrap();
            assert_eq!(m.heads_device(), "CPU; the necks on the GPU");
            let levels = m.accel_neck(NeckKind::Tracker, enc.backbone().unwrap(), 3).unwrap().unwrap();
            for (i, (l, side)) in levels.iter().zip([288, 144, 72]).enumerate() {
                assert_eq!(l.dims(), [1, neck::FPN, side, side]);
                assert_eq!(l.flatten_all().unwrap().max(0).unwrap().to_scalar::<f32>().unwrap(), i as f32);
            }
            // a wrong level: candle's neck from then on, without asking again
            assert!(m.accel_neck(NeckKind::Detector, enc.backbone().unwrap(), 3).unwrap().is_none());
            assert!(m.accel_neck(NeckKind::Detector, enc.backbone().unwrap(), 3).unwrap().is_none());
            assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
            assert_eq!(m.heads_device(), "CPU; the click neck on the GPU");
            // the other neck and the backbone stay on the accelerator
            assert!(m.accel_neck(NeckKind::Tracker, enc.backbone().unwrap(), 3).unwrap().is_some());
            assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 3);
            assert!(m.accelerated());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Fails as the GPU does once the app is closing (the backbone or, with a backbone of zeros, a neck).
    struct Closing {
        backbone: bool,
    }

    impl BackboneAccel for Closing {
        fn forward(&self, _: &[f32]) -> std::result::Result<Vec<f32>, String> {
            if self.backbone { Err("LightCraft is closing".into()) } else { Ok(vec![0.0; FULL]) }
        }
        fn device(&self) -> String {
            "Fake GPU (Vulkan)".into()
        }
        fn closing(&self) -> bool {
            true
        }
        fn runs_necks(&self) -> bool {
            true
        }
        fn neck(&self, _: NeckKind, _: &[f32], _: usize) -> std::result::Result<Vec<Vec<f32>>, String> {
            Err("LightCraft is closing".into())
        }
    }

    #[test]
    fn closing_is_no_accelerator_failure_and_nothing_runs_in_candle() {
        let dir = empty_model("closing");
        let mut m = Sam3::load_accelerated(&dir, Device::Cpu, with_closing(true)).unwrap();
        let e = m.encode(&[128; 4 * 3 * 3], 4, 3).err().unwrap();
        assert!(e.to_string().contains("LightCraft is closing"), "{e}");
        assert!(m.backbone.is_none(), "the candle backbone was never loaded");
        assert!(m.accelerated());
        assert_eq!((m.backbone_device().as_str(), m.backbone_fallback()), ("Fake GPU (Vulkan)", None));
        // a neck: the error, not candle's neck, and the accelerator keeps it
        let mut m = Sam3::load_accelerated(&dir, Device::Cpu, with_closing(false)).unwrap();
        let enc = m.encode(&[128; 4 * 3 * 3], 4, 3).unwrap();
        for which in [NeckKind::Tracker, NeckKind::Detector] {
            assert!(m.accel_neck(which, enc.backbone().unwrap(), 3).is_err_and(|e| e.to_string().contains("closing")), "{which:?}");
            assert!(m.neck_levels(which, &enc).is_err_and(|e| e.to_string().contains("closing")), "{which:?}");
        }
        assert_eq!(m.heads_device(), "CPU; the necks on the GPU");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn with_closing(backbone: bool) -> impl FnOnce(&WeightReader) -> std::result::Result<Box<dyn BackboneAccel>, String> {
        move |_| Ok(Box::new(Closing { backbone }))
    }

    #[test]
    fn a_failing_or_wrong_accelerator_is_dropped_for_candle() {
        for (name, fake, why) in [
            ("fail", Fake { values: FULL, fill: 0.0, fail: true }, "device lost"),
            ("short", Fake { values: 10, fill: 0.0, fail: false }, "returned 10 values"),
            ("nan", Fake { values: FULL, fill: f32::NAN, fail: false }, "not numbers"),
        ] {
            let dir = empty_model(name);
            let mut m = Sam3::load_accelerated(&dir, Device::Cpu, with(fake)).unwrap();
            // the candle backbone takes over (and fails here: the checkpoint is empty)
            assert!(m.encode(&[128; 4 * 3 * 3], 4, 3).is_err(), "{name}");
            assert!(!m.accelerated(), "{name}");
            assert_eq!(m.backbone_device(), "CPU", "{name}");
            let fallback = m.backbone_fallback().unwrap();
            assert!(fallback.starts_with("Fake GPU (Vulkan) failed: ") && fallback.contains(why), "{name}: {fallback}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Upstream's prompt cache, on the fork's `Sam3` (whose text encoder lives there, not in the detector): a prompt
    /// among the last [`TEXT_CACHE`] gives the same tensor again, the least recently used one is computed again.
    #[test]
    fn prompt_features_are_kept_for_the_latest_prompts() {
        let Some(dir) = std::env::var_os("LIGHTCRAFT_SAM3_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|d| is_model_dir(d)) else {
            lightcraft_testkit::skip!(Model, "SAM 3 not installed (set LIGHTCRAFT_SAM3_DIR)");
            return;
        };
        let mut m = Sam3::load_on(&dir, Device::Cpu).unwrap();
        let prompts: Vec<(String, (Vec<u32>, Vec<bool>))> =
            (0..=TEXT_CACHE).map(|i| format!("{i} people")).map(|p| (p.clone(), m.tokens(&p).unwrap())).collect();
        let mut features = |i: usize| m.candle_text_features(&prompts[i].0, &prompts[i].1.0, &prompts[i].1.1, false).unwrap();
        let first = features(0);
        assert_eq!(features(0).id(), first.id());
        let second = features(1);
        for i in 2..TEXT_CACHE {
            features(i);
        }
        assert_eq!(features(0).id(), first.id(), "prompt 0 is the latest one now");
        // one more prompt drops the least recently used, prompt 1, which is computed again
        features(TEXT_CACHE);
        assert_eq!(features(0).id(), first.id());
        let again = features(1);
        assert_ne!(again.id(), second.id());
        assert_eq!(again.flatten_all().unwrap().to_vec1::<f32>().unwrap(), second.flatten_all().unwrap().to_vec1::<f32>().unwrap());
    }

    #[test]
    fn meta_original_checkpoint_is_named_as_such() {
        // #3378: a community mirror's `sam3.safetensors` (Meta's key names, C64 RoPE tables) saved as model.safetensors
        let dir = std::env::temp_dir().join(format!("lc-sam3-original-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let header = r#"{"detector.backbone.vision_backbone.trunk.blocks.0.attn.freqs_cis":{"dtype":"C64","shape":[2],"data_offsets":[0,16]},"tracker.sam_mask_decoder.iou_token.weight":{"dtype":"F32","shape":[2],"data_offsets":[16,24]}}"#;
        std::fs::rename(weights::tests::write("original", header, 24), dir.join(WEIGHTS_FILE)).unwrap();
        std::fs::write(dir.join("vocab.json"), "{}").unwrap();
        std::fs::write(dir.join("merges.txt"), "").unwrap();
        let err = Sam3::load_cpu(&dir).err().unwrap().to_string();
        assert!(err.contains("Meta's original checkpoint") && err.contains("facebook/sam3"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Core ML that is missing or does not load: Automatic goes on to candle (here candle's own error about the short
    /// checkpoint, not Core ML's), Core ML only is a Core ML error. No panic; runs everywhere (off the Mac Core ML is
    /// unavailable).
    #[test]
    fn missing_or_damaged_core_ml_falls_back_to_candle() {
        let root = std::env::temp_dir().join(format!("lc-sam3-coreml-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("sam3");
        std::fs::create_dir_all(&dir).unwrap();
        let header = r#"{"detector_model.vision_encoder.backbone.embeddings.patch_embeddings.projection.weight":{"dtype":"F32","shape":[2],"data_offsets":[0,8]}}"#;
        std::fs::rename(weights::tests::write("coreml-fallback", header, 8), dir.join(WEIGHTS_FILE)).unwrap();
        std::fs::write(dir.join("vocab.json"), "{}").unwrap();
        std::fs::write(dir.join("merges.txt"), "").unwrap();
        let check = |what: &str| {
            let e = Sam3::load_with(&dir, Device::Cpu, Runtime::Automatic).err().unwrap();
            assert!(!matches!(e, Error::CoreMl(_)), "{what}, Automatic: candle's error, not {e}");
            let e = Sam3::load_with(&dir, Device::Cpu, Runtime::CoreMl).err().unwrap();
            assert!(matches!(e, Error::CoreMl(_)), "{what}, Core ML only: {e}");
        };
        check("no packages");
        // folders that are not models
        for part in coreml::Part::ALL {
            let (package, _) = coreml::paths(&root.join(coreml::FOLDER), part);
            std::fs::create_dir_all(package.join("Data/com.apple.CoreML")).unwrap();
            std::fs::write(package.join("Manifest.json"), b"not a manifest").unwrap();
        }
        assert!(coreml::installed(&dir));
        check("damaged packages");
        let _ = std::fs::remove_dir_all(root);
    }
}
