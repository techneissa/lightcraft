//! The fork's additions to `lib.rs`: Core ML, box prompts, stored text features.

use std::path::Path;
use std::sync::Arc;

use candle_core::{Device, Tensor};
pub use lightcraft_coreml::Runtime;

pub use super::super::boxes::BoxPrompt;
use super::super::tracker::Click;
use super::super::{
    Encoded, Error, INPUT, MASK_SIDE, MAX_CLICKS, NeckKind, Prediction, Result, Sam3, boxes, clip, coreml, detector, neck, nn, sigmoid, stored,
    tokenizer, tracker, vit,
};

/// Prompts whose candle text features are kept in memory: they don't depend on the image, and the same few come back
/// (Subject's "person" on every photo). 32 KB each.
pub(crate) const TEXT_CACHE: usize = 16;

pub(crate) struct CoreMlFeatures {
    pub(crate) backbone: Vec<f32>,
    pub(crate) click: Option<coreml::ClickFeatures>,
    pub(crate) text: Option<coreml::TextFeatures>,
}

/// Runs each Core ML part once so its first real run is fast ([`Sam3::warm_up`]); `Send` and `Sync`, for another
/// thread. Cheap to clone. Holds a `Weak` so unloading [`Sam3`] never keeps its Core ML parts pinned in memory
/// (issue #436).
#[derive(Clone)]
pub struct WarmUp(pub(crate) std::sync::Weak<coreml::Parts>);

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

impl Drop for Sam3 {
    fn drop(&mut self) {
        if let Some(parts) = &self.coreml {
            parts.release_all();
        }
    }
}

impl Sam3 {
    /// Load on `runtime`: Automatic is Core ML when its packages are beside `dir` ([`coreml::FOLDER`]) and load, else
    /// candle on `device`; Core ML is an error when they can't load ([`Error::CoreMl`]); Candle is candle on `device`.
    /// candle's weights are always needed: candle takes over when Core ML fails on Automatic.
    pub fn load_with(dir: &Path, device: Device, runtime: Runtime) -> Result<Self> {
        Self::load_with_units(dir, device, runtime, coreml::DEFAULT_UNITS)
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

    /// A Core ML failure in `what`: on Core ML only, an error; on Automatic, candle takes this and every later run.
    pub(crate) fn coreml_failed(&mut self, what: &str, e: lightcraft_coreml::Error) -> Result<()> {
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
    pub(crate) fn vit(&mut self) -> Result<&vit::Vit> {
        if self.backbone.is_none() {
            self.backbone = Some(vit::Vit::new(Self::vb(&self.weights, &self.device).pp("detector_model.vision_encoder.backbone"))?);
        }
        self.backbone.as_ref().ok_or_else(|| Error::Model("the backbone did not load".into()))
    }

    /// Install an optional cancellation flag checked between ViT and DETR layers.
    pub fn set_cancel(&mut self, cancel: Option<Arc<std::sync::atomic::AtomicBool>>) {
        self.cancel = cancel;
    }

    pub(crate) fn check_cancel(&self) -> Result<()> {
        if self.cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(Error::Cancelled);
        }
        Ok(())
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

    pub(crate) fn tracker_parts(&mut self) -> Result<(&neck::Neck, &tracker::Tracker)> {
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
    pub(crate) fn candle_tracker<'a>(&'a mut self, enc: &'a mut Encoded) -> Result<(&'a tracker::Tracker, &'a tracker::Features)> {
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
    pub(crate) fn coreml_clicks(&mut self, enc: &mut Encoded) -> Result<Option<Arc<coreml::Parts>>> {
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
    pub(crate) fn coreml_heads(&mut self, enc: &mut Encoded, clicks: &[Click]) -> Result<Option<tracker::Heads>> {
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
    pub(crate) fn tokens(&mut self, text: &str) -> Result<(Vec<u32>, Vec<bool>)> {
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
    pub(crate) fn coreml_store(&mut self, parts: &coreml::Parts) -> Option<&mut stored::Store> {
        let key = parts.text_key()?;
        let path = stored::path(&self.dir, &format!("coreml-{:?}", parts.units()).to_lowercase());
        if !self.coreml_store.as_ref().is_some_and(|s| s.is(path.as_deref(), &key)) {
            self.coreml_store = Some(stored::Store::open(path, &key));
        }
        self.coreml_store.as_mut()
    }

    /// The stored text features of candle's encoder on its device.
    pub(crate) fn candle_store(&mut self) -> &mut stored::Store {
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
    pub(crate) fn release_fixed_encoder(&mut self) {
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
    pub(crate) fn note_encoder_use(&mut self, had: bool, keep: bool) {
        if !keep {
            self.encoder_for_fixed = false;
        } else if !had {
            self.encoder_for_fixed = true;
        }
    }

    /// `phrase`'s text features on Core ML's split prompt model: with `keep` (a fixed phrase), the stored ones, or the
    /// encoder's, then stored, and the encoder let go when it was loaded for them.
    pub(crate) fn coreml_text_features(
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
    pub(crate) fn candle_text_features(&mut self, phrase: &str, ids: &[u32], valid: &[bool], keep: bool) -> Result<Tensor> {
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
    pub(crate) fn coreml_text(
        &mut self,
        enc: &mut Encoded,
        text: &str,
        threshold: f32,
        main_only: bool,
        keep: bool,
    ) -> Result<Option<Option<Prediction>>> {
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

    pub(crate) fn segment_phrase(
        &mut self,
        enc: &mut Encoded,
        text: &str,
        threshold: f32,
        main_only: bool,
        keep: bool,
    ) -> Result<Option<Prediction>> {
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

    /// [`Sam3::detect`] on candle; `keep`: a fixed phrase, whose text features are stored.
    pub(crate) fn detect_with(&mut self, enc: &mut Encoded, text: &str, keep: bool) -> Result<detector::Output> {
        self.candle_detector_features(enc)?;
        let (ids, valid) = self.tokens(text)?;
        let features = self.candle_text_features(text, &ids, &valid, keep)?;
        let (det, _, accel) = self.detector_parts()?;
        let f = enc.detector.as_ref().ok_or_else(|| Error::Model("detector features".into()))?;
        det.predict(f, &features, &valid, &accel)
    }
}
