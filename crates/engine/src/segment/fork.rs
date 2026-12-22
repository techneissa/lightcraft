//! The fork's additions to `segment.rs`.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{MaskShape, ObjectBox, SegMask};

use super::engine_choice::Engine;
use super::{Click, MAX_BOXES, MAX_CLICKS, RunOn, Segmenter, Settings, Tag};
use crate::Session;

#[cfg(feature = "sam")]
use super::{Polled, Prompt, worker};

#[path = "adaptive_jobs.rs"]
pub(crate) mod adaptive_jobs;
#[path = "birefnet.rs"]
pub mod birefnet;
#[path = "clicks_request.rs"]
pub(crate) mod clicks_request;
#[path = "describe_messages.rs"]
pub(crate) mod describe_messages;
#[path = "engine_choice.rs"]
pub(super) mod engine_choice;
#[path = "kept.rs"]
pub(super) mod kept;
#[path = "request.rs"]
pub(crate) mod request;
#[cfg(test)]
#[path = "tests_boxes.rs"]
mod tests_boxes;

impl Tag {
    /// Whether the request is for mask `mask` on `photo`.
    pub(super) fn is_for(&self, photo: PhotoId, mask: u32) -> bool {
        match self {
            Tag::Clicks { photo: p, mask: m, .. } | Tag::Detail { photo: p, mask: m, .. } => *p == photo && *m == mask,
            Tag::NewPrompt { photo: p, mask: Some(m), .. } => *p == photo && *m == mask,
            Tag::NewConcept { photo: p, mask: Some(m), .. } => *p == photo && *m == mask,
            _ => false,
        }
    }
}

/// A background job currently queued or running on the SAM 3 worker thread.
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
pub(super) struct InFlight {
    pub(super) id: u64,
    pub(super) tag: Tag,
    pub(super) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) detail: bool,
    /// The job's row in the activity stack; it goes when the job leaves `in_flight`.
    pub(super) _task: crate::activity::TaskGuard,
}

/// The activity row's label for a request on the worker.
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
pub(super) fn activity_label(tag: &Tag) -> &'static str {
    match tag {
        Tag::Prepare => "Analyzing the photo for AI masks…",
        Tag::Detail { .. } => "Refining the mask's detail…",
        Tag::NewConcept { model: birefnet::SelectionModel::BiRefNet, .. } => "Selecting with BiRefNet",
        Tag::NewConcept { model: birefnet::SelectionModel::Combined, .. } => "Selecting with SAM 3 + BiRefNet",
        _ => "Selecting with SAM 3",
    }
}

/// Where a selection computed in the background goes once it is found ([`Session::segment_text_later`],
/// [`Session::segment_concept_later`]).
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
pub(crate) struct NewPart {
    /// The mask it becomes a component of; `None`: a new mask.
    pub mask: Option<u32>,
    /// How the component combines (`add`, `subtract`, `intersect`).
    pub op: String,
    /// The new mask's name.
    pub name: Option<String>,
    /// The new component is inverted.
    pub invert: bool,
}

impl Segmenter {
    /// Keep the finer grids a worker result came with (fork, issue #240) for the mask its selection makes.
    #[cfg(feature = "sam")]
    pub(super) fn keep_refined(&mut self, o: &worker::Outcome) {
        self.refined = match (&o.result, o.detail.is_empty()) {
            (Ok(Some(seg)), false) => Some((seg.clone(), o.detail.clone())),
            _ => None,
        };
    }

    /// Give a new Subject or Background `shape` the finer grids over its edge, when its selection is the refined one
    /// the worker made last (as made, or turned around for a Background). Fork, issue #240: the grids travel beside
    /// the selection from the worker to the mask, so the commands' parameters stay as they were.
    pub(crate) fn attach_refined(&mut self, shape: &mut MaskShape) {
        let (MaskShape::Subject { seg: Some(seg), detail, .. } | MaskShape::Background { seg: Some(seg), detail, .. }) = shape else { return };
        if !detail.is_empty() {
            return;
        }
        if let Some(grids) = self.take_refined(seg) {
            *detail = grids;
        }
    }

    /// The finer grids of `seg` when it is the refined selection the worker made last, as made or turned around (the
    /// grids turned with it); taken, so they go to one mask.
    pub(crate) fn take_refined(&mut self, seg: &SegMask) -> Option<Vec<SegMask>> {
        let (made, grids) = self.refined.as_ref()?;
        let out = if seg.data == made.data && seg.rect == made.rect {
            grids.clone()
        } else if made.invert().is_some_and(|inv| inv.data == seg.data && inv.rect == seg.rect) {
            grids.iter().filter_map(SegMask::invert).collect()
        } else {
            return None;
        };
        self.refined = None;
        Some(out)
    }

    /// The engine the user prefers for SAM 3 ([`Session::sam3_engine`]: what runs first).
    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// Keep the preferred engine in [`Segmenter::settings_file`] ([`Session::set_sam3_engine`]).
    pub(super) fn set_engine(&mut self, engine: Engine) -> Result<(), String> {
        self.save_settings(self.run_on, engine)?;
        self.engine = engine;
        Ok(())
    }

    pub(super) fn save_settings(&self, run_on: RunOn, engine: Engine) -> Result<(), String> {
        let Some(f) = &self.settings_file else { return Ok(()) };
        if let Some(parent) = f.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        let st = Settings { run_on: Some(run_on.name().to_string()), engine: Some(engine.name().to_string()) };
        crate::denoise::write_atomic(f, &serde_json::to_vec_pretty(&st).map_err(|e| e.to_string())?)
    }

    /// Whether the SAM 3 model is available to segment, either locally installed or through a configured remote worker.
    pub fn has_model(&self) -> bool {
        self.installed() || self.remote_endpoint().is_some()
    }

    /// Immediately cancel all in-flight background AI requests (e.g. when the user deletes
    /// all masks, switches tools, or presses the Cancel button next to the spinner).
    pub fn cancel_all(&mut self) -> bool {
        let had = !self.in_flight.is_empty() || !self.pending.is_empty();
        for job in self.in_flight.drain(..) {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.pending.clear();
        #[cfg(feature = "sam")]
        self.subjects.clear();
        had
    }

    /// Where the component a request in flight is for is now (photo, mask, component): one before it may have gone since
    /// the request was made ([`Session::drop_waiting`]). `None` for a request that makes a new mask or component.
    pub(super) fn component_of(&self, tag: &Tag) -> Option<(PhotoId, u32, usize)> {
        match tag {
            Tag::Clicks { photo, mask, comp, .. } => {
                let now = self.pending.iter().find(|q| (q.photo, q.mask, q.sent_as) == (*photo, *mask, *comp));
                Some((*photo, *mask, now.map_or(*comp, |q| q.comp)))
            }
            #[cfg(feature = "sam")]
            Tag::Subject { photo, mask, comp, request, .. } => {
                let now = self.subjects.iter().find(|(_, f)| f.request == *request);
                Some(now.map_or((*photo, *mask, *comp), |(slot, _)| *slot))
            }
            #[cfg(not(feature = "sam"))]
            Tag::Subject { photo, mask, comp, .. } => Some((*photo, *mask, *comp)),
            Tag::Detail { photo, mask, comp, .. } => Some((*photo, *mask, *comp)),
            _ => None,
        }
    }

    /// Whether an AI request for `mask` on `photo` is in flight or waits to be sent (fork, issue #407).
    pub fn mask_busy(&self, photo: PhotoId, mask: u32) -> bool {
        self.in_flight.iter().any(|job| job.tag.is_for(photo, mask)) || self.pending.iter().any(|p| p.photo == photo && p.mask == mask)
    }

    /// Immediately cancel any in-flight AI requests targeting `mask` on `photo`.
    pub fn cancel_mask(&mut self, photo: PhotoId, mask: u32) -> bool {
        let mut cancelled = false;
        self.in_flight.retain(|job| {
            let matches_mask = job.tag.is_for(photo, mask);
            if matches_mask {
                job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                cancelled = true;
                false
            } else {
                true
            }
        });
        let waiting = self.pending.len();
        self.pending.retain(|p| (p.photo, p.mask) != (photo, mask));
        #[cfg(feature = "sam")]
        self.subjects.retain(|k, _| (k.0, k.1) != (photo, mask));
        cancelled || self.pending.len() < waiting
    }

    /// Whether BiRefNet's Core ML version is in its folder (`tools/convert-coreml-birefnet.py`, issue #264).
    pub fn birefnet_coreml_installed(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.birefnet_dir().is_some_and(|d| lightcraft_birefnet::coreml::installed(&d, lightcraft_birefnet::Variant::General));
        #[cfg(not(feature = "sam"))]
        false
    }

    /// Whether SAM 3's Core ML version is beside its folder (`tools/convert-coreml-sam3.py`, issue #268).
    pub fn sam3_coreml_installed(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.dir.as_deref().is_some_and(lightcraft_segment::coreml::installed);
        #[cfg(not(feature = "sam"))]
        false
    }

    /// The engine SAM 3 ran on last (`coreml` or `candle`, issue #268); `None` before its first run.
    pub fn sam3_backend(&self) -> Option<&'static str> {
        #[cfg(feature = "sam")]
        return self.worker.sam3_backend();
        #[cfg(not(feature = "sam"))]
        None
    }

    /// The engine BiRefNet ran on last (`coreml` or `candle`, issue #264); `None` before its first run.
    pub fn birefnet_backend(&self) -> Option<&'static str> {
        #[cfg(feature = "sam")]
        return self.worker.birefnet_backend();
        #[cfg(not(feature = "sam"))]
        None
    }
}

/// `region` inside `limit` (both normalized), when that is at most half of `limit`: a zoomed-in pass over more of it would
/// see the selection no larger than the pass over `limit` did.
pub(super) fn within(region: [f64; 4], limit: [f64; 4]) -> Option<[f64; 4]> {
    let r = [region[0].max(limit[0]), region[1].max(limit[1]), region[2].min(limit[2]), region[3].min(limit[3])];
    let area = |r: [f64; 4]| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    (r[2] > r[0] && r[3] > r[1] && area(r) <= 0.5 * area(limit)).then_some(r)
}

/// The worker request for a Describe of `text` in `region` (cleaned: `None` for the whole photo), and the region the
/// photo is rendered for: a region is a zoomed-in pass over that part, as a detail pass is.
#[cfg(feature = "sam")]
pub(super) fn text_kind(text: &str, region: Option<[f64; 4]>) -> (worker::Kind, Option<[f64; 4]>) {
    match region.and_then(lightcraft_develop::prompt_region) {
        Some(region) => (worker::Kind::Detail { prompt: Prompt::Text(text.to_string()), region }, Some(region)),
        None => (worker::Kind::Text(text.to_string()), None),
    }
}

/// Whether `clicks` and `boxes` can make an Object selection: something to include, and not too many of either.
pub(crate) fn check_object_prompt(clicks: &[Click], boxes: &[ObjectBox]) -> Result<(), String> {
    if !clicks.iter().any(|c| c.include) && !boxes.iter().any(|b| !b.exclude) {
        return Err("click the object, or draw a box around it, to include it first".into());
    }
    if clicks.len() > MAX_CLICKS {
        return Err(format!("an Object selection takes at most {MAX_CLICKS} clicks"));
    }
    if boxes.len() > MAX_BOXES {
        return Err(format!("an Object selection takes at most {MAX_BOXES} boxes"));
    }
    Ok(())
}

impl Session {
    /// Object boxes (in normalized photo coordinates, like the clicks) for the model; a box with nothing inside the
    /// photo is left out.
    #[cfg(feature = "sam")]
    pub(super) fn model_boxes(boxes: &[ObjectBox]) -> Vec<lightcraft_segment::BoxPrompt> {
        boxes
            .iter()
            .filter_map(ObjectBox::clipped)
            .map(|b| lightcraft_segment::BoxPrompt { x0: b.x0 as f32, y0: b.y0 as f32, x1: b.x1 as f32, y1: b.y1 as f32, positive: !b.exclude })
            .collect()
    }

    /// Cancel any in-flight AI requests whose target photo, mask, component, or spot no longer
    /// exists (for example after `mask.delete`, `spot.delete`, or `edit.undo`).
    pub fn reconcile_segmenter(&mut self) {
        let active = self.active();
        let active_dev = active.and_then(|id| self.develop_of(id));
        self.segmenter.pending.retain(|p| {
            active == Some(p.photo)
                && active_dev.as_ref().is_some_and(|d| d.masks.iter().find(|m| m.id == p.mask).is_some_and(|m| p.comp < m.components.len()))
        });
        let mut i = 0;
        while i < self.segmenter.in_flight.len() {
            let valid = match &self.segmenter.in_flight[i].tag {
                Tag::Wait | Tag::Prepare => true,
                tag @ (Tag::Clicks { .. } | Tag::Detail { .. } | Tag::Subject { .. }) => {
                    self.segmenter.component_of(tag).is_some_and(|(photo, mask, comp)| {
                        active == Some(photo)
                            && self
                                .develop_of(photo)
                                .is_some_and(|d| d.masks.iter().find(|m| m.id == mask).is_some_and(|m| comp < m.components.len()))
                    })
                }
                Tag::NewPrompt { photo, mask: Some(mask), .. } => {
                    active == Some(*photo) && self.develop_of(*photo).is_some_and(|d| d.masks.iter().any(|m| m.id == *mask))
                }
                Tag::NewPrompt { photo, mask: None, .. } => active == Some(*photo),
                Tag::NewConcept { photo, mask: Some(mask), .. } => {
                    active == Some(*photo) && self.develop_of(*photo).is_some_and(|d| d.masks.iter().any(|m| m.id == *mask))
                }
                Tag::NewConcept { photo, mask: None, .. } => active == Some(*photo),
            };
            if valid {
                i += 1;
            } else {
                let job = self.segmenter.in_flight.remove(i);
                job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Segment a Subject, Sky or Background selection on photo `id` (the looser score, the main subject only where
    /// the concept says so), waiting for the model; `Ok(None)` when nothing matches.
    pub(crate) fn segment_concept(&mut self, id: PhotoId, concept: &crate::cmd::concepts::Concept) -> Result<Option<SegMask>, String> {
        #[cfg(feature = "sam")]
        {
            let (kind, _) = self.concept_kind(concept)?;
            self.segment_wait(id, kind, None)
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (id, concept);
            Err("AI masks are not available in this build".into())
        }
    }

    /// Background mode: queue a Subject, Sky or Background selection; the mask (or component, as `part` says)
    /// is created by [`Session::segment_poll`] when SAM 3 has found it. `text` is what the model is asked
    /// for (`concept`; Background turns the result around).
    pub(crate) fn segment_concept_later(&mut self, id: PhotoId, part: NewPart, concept: &crate::cmd::concepts::Concept) -> Result<(), String> {
        #[cfg(feature = "sam")]
        {
            let (kind, model) = self.concept_kind(concept)?;
            let NewPart { mask, op, name, invert: component_invert } = part;
            let tag = Tag::NewConcept { photo: id, mask, op, name, kind: concept.kind.to_string(), invert: concept.invert, component_invert, model };
            self.segment_queue(id, kind, tag, None)
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (id, part, concept);
            Err("AI masks are not available in this build".into())
        }
    }
}

#[cfg(feature = "sam")]
impl Session {
    /// Applies a found Subject, Sky or Background: a new mask, or a part of the mask it was asked for.
    pub(super) fn apply_concept(&mut self, mut o: worker::Outcome, polled: &mut Polled) {
        let Tag::NewConcept { photo, mask, op, name, kind, invert, component_invert, .. } = o.tag else { return };
        self.segmenter.refined = match (&o.result, o.detail.is_empty()) {
            (Ok(Some(seg)), false) => Some((seg.clone(), std::mem::take(&mut o.detail))),
            _ => None,
        };
        let seg = match o.result {
            Ok(Some(mut seg)) => {
                if invert {
                    let Some(inv) = seg.invert() else {
                        return polled.messages.push(format!("The {kind} selection could not be turned around; try again."));
                    };
                    seg = inv;
                }
                seg
            }
            Ok(None) => return polled.messages.push(crate::cmd::concepts::not_found(&kind)),
            Err(e) => return polled.messages.push(e),
        };
        if self.active() != Some(photo) {
            return polled.messages.push(format!("The photo changed before {kind} was found; try again."));
        }
        let Ok(seg_val) = serde_json::to_value(seg) else {
            return polled.messages.push(format!("The {kind} selection could not be stored; try again."));
        };
        let mut p = serde_json::json!({"kind": kind, "seg": seg_val, "invert": component_invert});
        if let Some(n) = name {
            p["name"] = serde_json::json!(n);
        }
        let r = match mask {
            None => self.execute("mask.add", &p),
            Some(m) => {
                if !self.develop_of(photo).is_some_and(|d| d.masks.iter().any(|x| x.id == m)) {
                    return polled.messages.push("The mask was removed before the selection was found.".into());
                }
                self.active_mask = Some(m);
                p["op"] = serde_json::json!(op);
                self.execute("mask.addComponent", &p)
            }
        };
        match r {
            Ok(_) => {
                polled.changed = true;
                polled.refine = self.active_mask;
            }
            Err(e) => polled.messages.push(e.to_string()),
        }
    }
}
