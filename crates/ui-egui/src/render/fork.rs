//! The fork's modules of `render` (`fork/merging.md`).

use std::sync::Arc;

use lightcraft_catalog::PhotoId;
use lightcraft_engine::Session;
use lightcraft_engine::media::dirty::{clock, ms};
use lightcraft_engine::media::{QuickSource, RenderJob, RenderResult};
use lightcraft_engine::pipeline::StageCache;

use super::{Finished, PENDING_FALLBACK, Renderer, Requested, Slot, Tex, render_subject};

#[path = "background.rs"]
mod background;
#[path = "prefetch.rs"]
pub(crate) mod prefetch;
#[path = "readback.rs"]
mod readback;

/// The frame a picture was made for: the settings that can change it, and whether the crop was applied. Colour-only
/// edits, including temporarily hidden grading wheels, must not discard a decoded RAW's actual aspect ratio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Hash of the crop, turn, lens and perspective settings the frame depends on.
    geometry: u64,
    /// The crop is applied (everywhere but in the Crop tool, which shows the whole photo).
    pub with_crop: bool,
    /// The crop and flips (the crop left at its default when it isn't applied) and the turn, to place the picture in
    /// another frame of the photo (`panels/detail/placed.rs`).
    pub crop: lightcraft_develop::Crop,
    pub orientation: lightcraft_geom::Orientation,
}

impl Look {
    /// The frame of a render of `settings`. A crop that isn't applied changes no pixel, and is no part of it.
    pub(crate) fn of(settings: &lightcraft_develop::DevelopSettings, with_crop: bool) -> Look {
        let crop = Self::shown_crop(settings, with_crop);
        // (only these few fields are written and hashed: `DevelopSettings::hash64` writes every stroke of every mask, and
        // this runs for every texture on every frame)
        let disabled: Vec<&String> = settings.disabled_sections.iter().filter(|s| matches!(s.as_str(), "geometry" | "optics")).collect();
        let json = serde_json::to_string(&(&crop, &settings.orientation, &settings.geometry, &settings.optics, disabled)).unwrap_or_default();
        let geometry = json.as_bytes().iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
        Look { geometry, with_crop, crop, orientation: settings.orientation }
    }

    pub(super) fn of_job(job: &RenderJob) -> Look {
        Look::of(&job.settings, job.request.apply_crop)
    }

    /// What [`Self::same_frame`] compares, as a key.
    pub(crate) fn frame_key(settings: &lightcraft_develop::DevelopSettings, with_crop: bool) -> u64 {
        let c = Self::shown_crop(settings, with_crop);
        let r = c.geometry.rect;
        let flags = u64::from(with_crop) | u64::from(c.flip_h) << 1 | u64::from(c.flip_v) << 2 | u64::from(settings.orientation.to_exif()) << 3;
        [r.x0, r.y0, r.x1, r.y1, c.geometry.angle]
            .iter()
            .fold(0xcbf2_9ce4_8422_2325 ^ flags, |h, v| (h.rotate_left(5) ^ v.to_bits()).wrapping_mul(0x0100_0000_01b3))
    }

    fn shown_crop(settings: &lightcraft_develop::DevelopSettings, with_crop: bool) -> lightcraft_develop::Crop {
        if with_crop {
            settings.crop
        } else {
            lightcraft_develop::Crop { flip_h: settings.crop.flip_h, flip_v: settings.crop.flip_v, ..Default::default() }
        }
    }

    /// Whether a picture of this frame has the crop, turn and flips `settings` show (the ratio lock alone moves nothing).
    pub(crate) fn same_frame(&self, settings: &lightcraft_develop::DevelopSettings, with_crop: bool) -> bool {
        let now = lightcraft_develop::Crop { aspect: self.crop.aspect, ..Self::shown_crop(settings, with_crop) };
        self.with_crop == with_crop && self.orientation == settings.orientation && self.crop == now
    }
}

/// Put `color` (a `size` picture for `slot`) into `t`'s texture: only the rectangles `changed` says differ when the
/// texture shows the picture it was changed from (`shown`: that picture and the texture), else all of it.
pub(super) fn upload(
    t: &mut Tex,
    slot: Slot,
    (shown, changed): (Option<(u64, egui::TextureId)>, Option<&lightcraft_engine::media::dirty::Changed>),
    color: &Arc<egui::ColorImage>,
    size: [usize; 2],
    options: egui::TextureOptions,
) {
    let t0 = clock();
    let rects = match (changed.and_then(|c| c.from.map(|f| (f, &c.rects))), shown) {
        (Some((from, rects)), Some((frame, id))) if from == frame && id == t.tex.id() && t.native.is_none() && t.size == size => Some(rects),
        _ => None,
    };
    match rects {
        Some(rects) => {
            for r in rects {
                t.tex.set_partial([r[0], r[1]], sub_image(color, r), options);
            }
        }
        None => t.tex.set(color.clone(), options),
    }
    if lightcraft_pipeline::profiling() {
        let how = rects.map_or_else(|| "whole".to_string(), |r| format!("{} rectangles", r.len()));
        eprintln!("  ui: {slot:?} texture set {:.1} ms, {how} (at {:.1})", ms(t0, clock()), stamp());
    }
}

/// The rectangle `[x0, y0, x1, y1)` of `img`, as an image (a partial texture upload).
fn sub_image(img: &egui::ColorImage, r: &[usize; 4]) -> egui::ColorImage {
    let [w, h] = img.size;
    let (x0, x1, y0, y1) = (r[0].min(w), r[2].min(w), r[1].min(h), r[3].min(h));
    let (x1, y1) = (x1.max(x0), y1.max(y0));
    let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
    for y in y0..y1 {
        pixels.extend_from_slice(img.pixels.get(y * w + x0..y * w + x1).unwrap_or_default());
    }
    egui::ColorImage { size: [x1 - x0, y1 - y0], source_size: egui::vec2((x1 - x0) as f32, (y1 - y0) as f32), pixels }
}

/// Milliseconds since the first call (`LIGHTCRAFT_PROFILE` lines that follow one edit through the threads; only those
/// call it).
pub(crate) fn stamp() -> f64 {
    static START: std::sync::OnceLock<web_time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(web_time::Instant::now).elapsed().as_secs_f64() * 1e3
}

/// How long the loupe stays closed before its stage cache is freed (it is 250 MB or so on a big
/// raw): a quick trip to the grid and back finds it warm, and a long one gives the memory back.
pub const LOUPE_RELEASE: std::time::Duration = std::time::Duration::from_secs(5);

/// The idle trim's wait while a zoom window is kept but not drawn (at Fit, for the next zoom: #174): the trim lets go
/// of the GPU copy of the original, which that zoom then uploads again, and of the window's stage caches (a window of
/// a large photo holds its images, planes and every mask's alpha: about 1 GB for 12 masks on a 33 MP photo, issue
/// #402). The window's texture stays.
pub(super) const KEPT_WINDOW_IDLE_TRIM: std::time::Duration = std::time::Duration::from_secs(30);

impl Renderer {
    /// A result without a picture, for a job that has no `RenderJob::failed` of its own.
    pub(super) fn failed_result(request_id: u64, photo: PhotoId, key: u64, level: lightcraft_engine::SourceLevel) -> RenderResult {
        RenderResult {
            slide_photo: None,
            request_id,
            source_key: None,
            photo,
            level,
            key,
            rendered: Err(String::new()),
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            frame: None,
            mask_planes: None,
            changed: None,
        }
    }

    /// What the pool sends for a job that panicked (issue #227): `failed` with the panic's message, so the
    /// slot's `pending` entry clears like any failed render's.
    pub(super) fn panicked(failed: RenderResult) -> lightcraft_preview::Failure<Finished> {
        Box::new(move |e| Finished {
            look: None,
            result: RenderResult { rendered: Err(e), ..failed },
            color: None,
            full: None,
            then: None,
            full_res: false,
        })
    }

    /// Free a view slot's texture but keep its stage cache: the view is hidden, and when it is shown again its
    /// render reuses the stages (a zoom window kept at Fit after an edit, #174).
    pub fn drop_texture(&mut self, slot: Slot) {
        self.textures.remove(&slot);
        self.tints.release(slot);
        self.free_native(slot);
    }

    /// The loupe drew a frame (called from its paint, so a frame without the loupe is a closed one).
    pub fn loupe_drawn(&mut self) {
        self.loupe_frame = self.frame;
    }

    /// Free the loupe's stage cache once the loupe has been closed for [`LOUPE_RELEASE`] (the
    /// stages were never released otherwise: the open photo's views are never trimmed). `now` is
    /// the clock; a frame after a long idle spell with the loupe open counts the loupe as open.
    /// Returns when to look again, if it is waiting.
    pub(super) fn release_closed_loupe(&mut self, now: web_time::Instant) -> Option<std::time::Duration> {
        // (called at the start of a frame, before the loupe draws: it drew in the last one)
        if self.loupe_frame + 1 >= self.frame || !(self.stages.contains_key(&Slot::Main) || self.full.holds_anything()) {
            self.loupe_gone = None;
            return None;
        }
        let since = *self.loupe_gone.get_or_insert(now);
        let waited = now.saturating_duration_since(since);
        if waited < LOUPE_RELEASE {
            return Some(LOUPE_RELEASE - waited);
        }
        // the full-size picture goes, and the build that would make one stops (its disk copy stays)
        if self.full.holds_anything() {
            self.cancel_full();
        }
        if self.is_pending(Slot::Main) {
            return Some(LOUPE_RELEASE);
        }
        self.stages.remove(&Slot::Main);
        self.edited_thumb = None;
        // (let the idle trim give the GPU's recycled buffers back too)
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.idle = None;
        }
        None
    }

    /// `job` with the stage caches it shares with another slot's renders; a view of its own has them already.
    pub(super) fn with_shared_stages(&mut self, slot: Slot, job: RenderJob) -> RenderJob {
        match slot {
            Slot::Main => {
                self.main_photo = Some(job.photo);
                job
            }
            // (a job for the masks' planes works from the alphas of the render it goes beside)
            Slot::Alpha => job.with_stages(self.stages.entry(Slot::Main).or_default().clone()),
            Slot::RegionAlpha => job.with_stages(self.stages.entry(Slot::Region).or_default().clone()),
            // Borrow `Main`'s stages read-only so the live brush target reuses geometry, linear,
            // planes and unchanged masks without keeping a second stage cache of its own (#416).
            Slot::BrushFull => match self.stages.get(&Slot::Main) {
                Some(main) => job.with_readonly_stages(main.clone()),
                None => job,
            },
            // (one photo's at a time: the one being edited)
            Slot::Thumb(id) if self.main_photo == Some(id) => {
                let stages = match &self.edited_thumb {
                    Some((p, c)) if *p == id => c.clone(),
                    _ => Arc::new(StageCache::default()),
                };
                self.edited_thumb = Some((id, stages.clone()));
                job.with_stages(stages)
            }
            _ => job,
        }
    }

    /// Ask for the loupe's finished full-size picture (#178): `job` renders it, `plan` says where it is kept and
    /// whether to render it or only look on disk. Its key is the picture's; one already asked for is not asked again.
    pub fn request_full(&mut self, mut job: RenderJob, plan: crate::full_picture::Plan) {
        if self.offload.is_some() || self.pending.get(&Slot::Full).is_some_and(|p| p.0 == job.key) {
            return;
        }
        let priority = crate::full_picture::PRIORITY;
        let render = plan.render;
        let what = if render { "requested" } else { "looked for on disk" };
        self.note_request(Slot::Full, job.key, priority, what, || render_subject(Slot::Full, job.photo, Some(&job.origin)));
        if render {
            self.started += 1;
        }
        self.pending.insert(Slot::Full, (job.key, priority));
        job.request_id = lightcraft_preview::next_tick();
        self.requests.insert(Slot::Full, Requested { look: None, id: job.request_id, source: Some(job.origin.clone()) });
        let panicked = Self::panicked(job.failed(String::new()));
        self.pool.submit_or(
            Slot::Full,
            job.key,
            priority,
            Box::new(move || {
                let (result, full) = crate::full_picture::work(job, plan);
                Finished { look: None, result, color: None, full, then: None, full_res: false }
            }),
            panicked,
        );
    }

    /// Stop the loupe's full-size picture: let go of the one held, drop its job when it hasn't started, and make one
    /// that is running stop before its render (its result is dropped when it comes back).
    pub fn cancel_full(&mut self) {
        self.full.clear();
        if self.drop_queued(Slot::Full) {
            self.full.job_dropped();
        }
        self.pending.remove(&Slot::Full);
        self.requests.remove(&Slot::Full);
    }

    /// Whether jobs run through an offload ([`Self::set_offload`]).
    pub fn has_offload(&self) -> bool {
        self.offload.is_some()
    }

    /// The grid thumbnail of `photo` made from its settings as they are now, never an older look
    /// still on screen while its replacement renders, and never the camera's embedded JPEG (another
    /// look than the render's). Known only for the request the grid last made for the photo.
    pub fn thumb_of_current_look(&self, photo: &Arc<lightcraft_catalog::Photo>) -> Option<&Tex> {
        let &(ref old, _, key, _, _) = self.thumb_inputs.get(&photo.id)?;
        if old.as_ptr() != Arc::as_ptr(photo) {
            return None;
        }
        [Slot::Thumb(photo.id), Slot::ThumbQuick(photo.id)]
            .iter()
            .filter_map(|s| self.textures.get(s))
            .find(|t| t.key == key && t.quick != Some(QuickSource::Embedded))
    }

    /// How soon to look at pending renders again. The pool's workers wake the window when one
    /// finishes, so a slow poll is only the safety net (a render waiting in a queue costs no frames);
    /// inline jobs run one per frame, and an offload (the browser's workers, tests) isn't required to
    /// wake the window: both are polled per frame.
    pub(super) fn pending_poll(&self) -> std::time::Duration {
        if cfg!(target_arch = "wasm32") || self.offload.is_some() { std::time::Duration::from_millis(16) } else { PENDING_FALLBACK }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait_for_draft_slot(&mut self, ctx: &egui::Context, session: &mut Session, slot: Slot, budget: std::time::Duration) {
        let last_ms = if slot == Slot::Region { self.last_region_ms } else { self.last_main_ms };
        if self.offload.is_some() || last_ms * 1.5 >= budget.as_secs_f64() * 1e3 {
            return;
        }
        let Some(deadline) = std::time::Instant::now().checked_add(budget) else { return };
        while self.is_pending(slot) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || !self.pool.wait(left) {
                break;
            }
            self.collect(ctx, session, 0.0);
        }
    }

    /// Which picture `slot`'s texture now shows (`changed`: the job's): a later one that changed only some rectangles
    /// uploads just those. A texture made anew, or a picture that says nothing, forgets it.
    pub(super) fn note_shown(&mut self, slot: Slot, changed: Option<&lightcraft_engine::media::dirty::Changed>) {
        match (changed, self.textures.get(&slot)) {
            (Some(c), Some(t)) => self.shown_frames.insert(slot, (c.frame, t.tex.id())),
            _ => self.shown_frames.remove(&slot),
        };
    }

    /// Record how long a completed render took for `Slot::Main` or `Slot::Region`.
    pub(super) fn record_render_ms(&mut self, slot: Slot, key: u64, ms: f64) {
        if slot == Slot::Main {
            self.last_main_ms = ms;
            if self.draft_keys.contains(&key) {
                self.last_draft_ms = Some(ms);
            } else {
                self.last_full_ms = Some(ms);
            }
        } else if slot == Slot::Region {
            self.last_region_ms = ms;
        }
    }

    /// Note a render that came out: its slot's failure is over, and the trace says so.
    pub(super) fn note_produced(&mut self, session: &Session, slot: Slot, photo: PhotoId, source: Option<&lightcraft_catalog::Source>, ms: f64) {
        self.failed.remove(&slot);
        if let Slot::Thumb(id) | Slot::ThumbQuick(id) = slot
            && !self.thumb_failure_stands(id)
        {
            self.thumb_failed_at.remove(&id);
        }
        // (a stand-in that comes back after the thumbnail itself is thrown away by the caller)
        let unused = matches!(slot, Slot::ThumbQuick(id) if self.textures.contains_key(&Slot::Thumb(id)));
        self.decided(|| {
            let source = source.or_else(|| session.catalog.photo(photo).map(|p| &p.source));
            let subject = render_subject(slot, photo, source);
            if unused { format!("{subject}: abandoned, the thumbnail itself came first") } else { format!("{subject}: produced in {ms:.0} ms") }
        });
    }

    /// Keep the planes a tint is drawn from ([`Slot::Alpha`], [`Slot::RegionAlpha`]: no texture); whether `slot` is one of
    /// those.
    pub(super) fn take_planes(&mut self, slot: Slot, key: u64, planes: &Option<Arc<lightcraft_engine::media::MaskPlanes>>) -> bool {
        let shown = match slot {
            Slot::Alpha => Slot::Main,
            Slot::RegionAlpha => Slot::Region,
            _ => return false,
        };
        self.tints.note(shown, key, planes.clone());
        true
    }

    /// A [`Slot::Full`] job came back: its picture, if it made one, is the loupe's when it is the request now and the
    /// loupe was drawn in the last frame (a picture that comes back to a closed loupe is not kept; its disk copy is).
    pub(super) fn accept_full(&mut self, session: &mut Session, r: &RenderResult, full: Option<crate::full_picture::Built>, ms: f64) {
        let current = self.requests.get(&Slot::Full).is_some_and(|q| q.id == r.request_id);
        let source = if current { self.requests.remove(&Slot::Full).and_then(|q| q.source) } else { None };
        // (the original it decoded serves the loupe's next renders either way)
        session.accept(r);
        if current && self.pending.get(&Slot::Full).is_some_and(|p| p.0 == r.key) {
            self.pending.remove(&Slot::Full);
        }
        let open = self.loupe_frame + 1 >= self.frame;
        let source = source.as_ref();
        self.decided(|| {
            let how = match &full {
                Some(b) if b.from_disk => "read from disk".to_string(),
                Some(_) => format!("produced in {ms:.0} ms"),
                None => r.rendered.as_ref().err().cloned().unwrap_or_default(),
            };
            format!("{}: {how}", render_subject(Slot::Full, r.photo, source))
        });
        self.full.finished(r.photo, r.key, full, current && open);
    }

    /// Drop queued grid thumbnails (priority >= 10) left over from the grid view and cancel
    /// follow-up `ViewAfter` renders for other photos while the loupe is waiting on `active`, so
    /// grid thumbnails yield worker threads and decoder slots to the photo on screen and its
    /// neighbour prefetches. Visible filmstrip cells re-request at priority 8 if still needed.
    pub fn yield_grid_thumbs(&mut self, active: PhotoId) {
        self.view_wanted.retain(|&id, wanted| {
            if id != active {
                wanted.store(false, std::sync::atomic::Ordering::Relaxed);
                false
            } else {
                true
            }
        });
        let drop_slot = |slot: &Slot| {
            matches!(slot, Slot::Thumb(id) | Slot::ThumbQuick(id) if *id != active) && self.pending.get(slot).is_some_and(|&(_, p)| p >= 10)
        };
        let gone: Vec<Slot> = self.pending.keys().copied().filter(|s| drop_slot(s)).collect();
        if gone.is_empty() {
            return;
        }
        let dropped = self.pool.reprioritize(|s, p| if gone.contains(s) { None } else { Some(p) });
        for slot in dropped {
            self.pending.remove(&slot);
            self.requests.remove(&slot);
            self.quick_tried.remove(&slot);
        }
        let mut offload_dropped = Vec::new();
        self.queue.retain(|q| {
            if gone.contains(&q.slot) {
                offload_dropped.push(q.slot);
                false
            } else {
                true
            }
        });
        for slot in offload_dropped {
            self.pending.remove(&slot);
            self.requests.remove(&slot);
            self.quick_tried.remove(&slot);
        }
    }
}

#[cfg(test)]
mod tests;
