use super::quick::{QuickJob, content_key, embedded_thumb_key, source_info};
use super::render::{OriginalKeys, RenderJob, RenderResult};
use super::settings_hash::with_process;
use super::source::{
    DecodedSource, PreviewLoader, RENDER_CACHE_VERSION, SourceLevel, SourceRef, THUMB_SIZES, face_edge, source_edge_needed, thumb_bucket,
};
use super::{
    Arc, DevelopSettings, Hash128, Hasher128, LoadOptions, MediaKind, Op, Photo, PhotoId, RenderRequest, Rendered, Rgb32f, Source, SourceInfo,
};

/// Every render uses the same interpretation, including original-cache fallback
/// and relative white balance. Keep the existing decoder-specific ORF identity.
fn render_interpretation(p: &Photo) -> u64 {
    let decoder = super::quick::decoder_key(p);
    if decoder != 0 {
        return decoder;
    }
    // Preserve existing cache hits for sensor raws whose decoder did not change.
    match crate::smart::raw_interpretation(p) {
        Some(false) => Hasher128::new().str("raw-render").u64(0).finish().0 as u64 | 1,
        _ => 0,
    }
}

/// What a profile salt ([`crate::media::MediaCache::camera_profile_salt`]) adds to a 128-bit cache key: its low half, as a camera
/// profile's 64-bit fingerprint always did, and its high half when it has one (an imported creative profile's 128-bit
/// fingerprint), so the keys of renders with a camera profile stay as they were. Nothing for no profile.
fn salt_profile(k: &mut Hasher128, salt: u128) {
    if salt != 0 {
        k.str("dcp").u64(salt as u64);
        let high = (salt >> 64) as u64;
        if high != 0 {
            k.u64(high);
        }
    }
}

/// A profile salt folded into the 64 bits of an in-memory request key.
fn fold_salt(salt: u128) -> u64 {
    salt as u64 ^ (salt >> 64) as u64
}

impl crate::Session {
    /// A legacy Smart Preview can use the catalog's as-shot WB for its pixels. The original's
    /// decoder supplies its own WB, so leave the keys of online RAW sources and renders alone.
    fn smart_wb_key(&self, p: &Photo) -> u64 {
        self.source_wb_key(p, None)
    }

    fn source_wb_key(&self, p: &Photo, source: Option<&SourceRef>) -> u64 {
        let (Some(dir), Source::File { path }) = (&self.media.smart_dir, &p.source) else { return 0 };
        if !p.develops_raw() || p.relative_wb() {
            return 0;
        }
        let offline_proxy = || self.media.availability.is_offline(path) && self.media.smart_availability.exists(dir, p);
        let proxy = match source {
            // A cached image without decoder facts also takes its white balance from the catalog.
            Some(SourceRef::Loaded(decoded) | SourceRef::Fit { from: decoded, .. }) => {
                decoded.from_proxy || (decoded.info.is_none() && offline_proxy())
            }
            Some(SourceRef::Smart { .. }) => true,
            Some(_) => false,
            None => offline_proxy(),
        };
        if !proxy {
            // Keep the original's cached render available when there is no Smart Preview.
            return 0;
        }
        let (temp, tint) = p.as_shot_wb.unwrap_or((5500.0, 0.0));
        let mut key = Hasher128::new();
        key.str("smart-preview-wb").u64(temp.to_bits()).u64(tint.to_bits());
        if p.fitted_look() {
            key.str("legacy-relative-white-balance");
        }
        key.finish().0 as u64 | 1
    }

    fn with_smart_wb(ck: Hash128, smart_wb: u64) -> Hash128 {
        if smart_wb == 0 { ck } else { Hasher128::new().u64(ck.0 as u64).u64((ck.0 >> 64) as u64).str("smart-preview-wb").u64(smart_wb).finish() }
    }

    /// Build a render job for `id` fitting `max_w × max_h`. `before` renders the unedited look.
    pub fn render_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, before: bool, apply_crop: bool) -> Option<RenderJob> {
        self.build_job(id, max_w, max_h, before, apply_crop, None)
    }

    /// A grid/filmstrip thumbnail job: the long edge is rounded up to one of [`THUMB_SIZES`]
    /// (≥ `long_edge`) and the result comes from / goes to the thumbnail cache (memory + disk).
    /// `None` for a video: the image decoders can't read one, so none is asked to (issue #2682).
    pub fn thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        let job = self.queued_thumb_job(id, long_edge)?;
        Some(self.single_job(job))
    }

    /// Keep a synchronous request usable even if its proxy is unlinked before the render.
    /// Batch jobs and the background UI must leave pixel loading to the worker.
    fn single_job(&self, job: RenderJob) -> RenderJob {
        #[cfg(not(target_arch = "wasm32"))]
        let job = {
            let mut job = job;
            if matches!(job.source, SourceRef::Smart { .. })
                && !self.media.smart_availability.is_background()
                && !job.cache_reads().any(|(cache, key)| cache.get_at(job.cache_generation, key).is_some())
                && job.cached_view().is_none()
                && let SourceRef::Smart { path, decoded } = &mut job.source
            {
                *decoded = path.load().ok().map(Box::new);
            }
            job
        };
        job
    }

    pub(crate) fn queued_thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        if self.catalog.photo(id).is_some_and(|p| p.is_video()) {
            return None;
        }
        let b = thumb_bucket(long_edge);
        let mut job = self.build_job(id, b, b, false, true, Some(b))?;
        // (a thumbnail may develop a smaller copy of the raw image that the file keeps)
        if let Some(reduced) = job.source.reduced_mut() {
            reduced.clone_from(&self.media.reduced_loader);
        }
        Some(job)
    }

    /// [`Self::thumb_job`] for a grid or filmstrip cell. A raw whose thumbnail is decoded from its file makes the
    /// photo's view preview from the same decode ([`RenderJob::view_after`]), when this view's previews are built in
    /// the background (Settings ▸ Performance): the preview build would decode the photo again for it, and the loupe
    /// once more when it got there first (issue #221: of 37 raws decoded for the grid, the build decoded 33 again).
    pub fn grid_thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        let mut job = self.thumb_job(id, long_edge)?;
        job.view_after = self.view_alongside(id, &job).map(Box::new);
        Some(job)
    }

    /// The view preview a preview build would make of photo `id` ([`crate::cmd::previews::jobs_for`]), to make from
    /// the decode of its grid thumbnail `thumb`: only for a raw (a JPEG decodes faster at a smaller size, a raw
    /// doesn't) whose thumbnail decodes its file at the preview level's size or less, without a denoised picture
    /// (which a thumbnail doesn't keep), in a library on disk whose background preparation builds this photo's
    /// previews.
    fn view_alongside(&mut self, id: PhotoId, thumb: &RenderJob) -> Option<super::render::ViewAlongside> {
        let p = self.catalog.photo(id)?;
        if p.kind != MediaKind::Raw || !matches!(thumb.source, SourceRef::File { .. }) || self.media.denoise.spec(id).is_some() {
            return None;
        }
        let want = self.prep_settings().mode(crate::prep::Mode::of(self));
        let in_scope = match want.scope {
            crate::prep::Scope::All => true,
            crate::prep::Scope::Marked => crate::prep::marked(self, id),
            crate::prep::Scope::OnScreen => false,
        };
        if !want.previews || !in_scope || self.library.as_ref().is_none_or(|l| !l.on_disk) {
            return None;
        }
        // (the build's view: the standard edge, never past the photo's own size)
        let full = p.width.max(p.height) as usize;
        let edge = crate::cmd::previews::standard_edge(self).min(full.max(1)).max(1);
        let view = self.loupe_job(id, edge, edge, true)?;
        let decodes = matches!(view.source, SourceRef::File { .. }) && view.level == SourceLevel::Preview;
        let loupe = crate::cmd::previews::loupe_box(self);
        (decodes && view.view_cache.is_some()).then_some(super::render::ViewAlongside { job: view, loupe })
    }

    /// A historical edit may need a different denoised source than the one indexed for the live edit.
    ///
    /// `temporary`: the render is a preview of settings the photo may never get (a preset hovered, a thumbnail of a
    /// preset or profile). A picture that differs from the photo's by Remove Hot Pixels alone is then only used when
    /// it is already made: such settings are common, and making it would run the whole model inside the render.
    fn snapshot_source(&mut self, p: &Photo, settings: &Arc<DevelopSettings>, level: SourceLevel, temporary: bool) -> (SourceRef, u64) {
        let mut q = p.clone();
        q.develop = settings.clone();
        // (another model, or Remove Hot Pixels switched the other way, has a denoised picture of its own: #5650)
        let other_model = settings.enhance.denoise_model != p.develop.enhance.denoise_model;
        if settings.denoise_amount() > 0.0 && (other_model || settings.removes_hot_pixels() != p.develop.removes_hot_pixels()) {
            self.denoise_refresh_active(false);
            let make_missing = self.denoise_auto() && (other_model || !temporary);
            let wanted = self.denoise_for_settings(&q, settings, make_missing).ok().flatten();
            let salt = wanted.as_ref().map_or(0, |(s, _)| Hasher128::new().str(&s.key).finish().0 as u64 | 1);
            let mut source = self.media.source_ref_uncached(&q, level);
            if let SourceRef::File { denoise, .. } = &mut source {
                *denoise = wanted;
            }
            (source, salt)
        } else {
            (self.media.source_ref(&q, level), self.media.denoise_salt(p.id, settings))
        }
    }

    fn build_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        before: bool,
        apply_crop: bool,
        thumb_bucket: Option<usize>,
    ) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        let settings = if before { Arc::new(self.before_settings(&p)) } else { p.develop.clone() };
        let level = SourceLevel::for_size(if thumb_bucket.is_some() {
            max_w.max(max_h) // (grid thumbnails of tight crops stay cheap)
        } else {
            source_edge_needed(&p, &settings, apply_crop, max_w.max(max_h))
        });
        let options = LoadOptions::of(&settings);
        // the Before side develops with the Before settings' camera profile (or none), not the edit's
        let (source, denoise_salt) = if before {
            self.snapshot_source(&p, &settings, level, false)
        } else {
            (self.media.source_ref(&p, level), self.media.denoise_salt(id, &settings))
        };
        let request = RenderRequest { apply_crop, ..RenderRequest::fit(max_w, max_h) };
        // the photo id is part of the key: two photos with the same settings and size must not
        // share a result (a view slot showing photo A would otherwise look current for photo B)
        // …and so is the file's content: a file changed on disk (Reload) renders afresh
        let content_key = content_key(&p);
        let content = Hasher128::new().str(&content_key).finish().0 as u64;
        let source_key = super::quick::source_identity(&p);
        let decoder = render_interpretation(&p);
        // Temporary "before" settings must not replace the photo's cached develop hash.
        // the whole photo, uncropped (the Crop tool): the crop changes none of its pixels, so it is no part of the render
        let (shown, settings_hash) = if before {
            let shown = if apply_crop { None } else { super::settings_hash::uncropped(&settings) }.map_or_else(|| settings.clone(), Arc::new);
            let hash = shown.hash64() ^ crate::files::render_key(&shown);
            (shown, hash)
        } else {
            let uncropped = if apply_crop { None } else { self.media.uncropped.of(id, &settings) };
            uncropped.unwrap_or_else(|| (settings.clone(), self.media.settings_hashes.get(id, &settings)))
        };
        // AI Defringe's correction, when it is on and made: its key is part of the render's
        let ai_defringe = if before { None } else { self.aidefringe_for_render(&p, &settings, false).ok().flatten() };
        let salt = denoise_salt ^ self.lama.cache_salt(&settings) ^ ai_defringe.as_ref().map_or(0, |a| a.key().rotate_left(11));
        let profile_salt = self.media.camera_profile_salt(&p, &settings.profile.id);
        let lens = super::quick::lens_key(&p);
        let (retouch, faces) = self.retouch_for(&p, &settings);
        // (fork, issue #288: Relight's field)
        let (relight, relight_in) = self.relight_for(&p, &settings);
        let smart_wb = self.source_wb_key(&p, Some(&source));
        let key = settings_hash
            ^ ((max_w as u64) << 40)
            ^ ((max_h as u64) << 20)
            ^ (apply_crop as u64)
            ^ (level as u64) << 60
            ^ id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ content.rotate_left(17)
            ^ salt
            ^ self.denoise.texture_epoch(denoise_salt)
            // (a local profile's file: nothing, so no change, for every other photo)
            ^ options.profile_key.map_or(0, |k| (k as u64) ^ ((k >> 64) as u64)).rotate_left(29)
            ^ lens.rotate_left(31)
            // (an imported camera profile's file: likewise nothing for every other photo)
            ^ fold_salt(profile_salt).rotate_left(43)
            ^ decoder.rotate_left(47)
            ^ retouch.rotate_left(53)
            ^ relight.rotate_left(59)
            // (an offline Smart Preview's white balance: nothing for every other source)
            ^ smart_wb.rotate_left(37);
        let thumb_key = |b: usize| {
            let mut k = Hasher128::new();
            k.str(&content_key).u64(settings_hash).u64(b as u64).u64(RENDER_CACHE_VERSION);
            with_process(&mut k, &settings).u64(crate::camera_profiles::cache_key());
            // (only a photo on a local profile has its file in its key, so every other thumbnail stays valid)
            if let Some(local) = options.profile_key {
                k.u64(local as u64).u64((local >> 64) as u64);
            }
            // (only a render that uses a denoised picture has it in its key, so every other thumbnail stays valid)
            if salt != 0 {
                k.u64(salt);
            }
            // (likewise an imported camera profile's file: deleted or replaced, the thumbnail renders afresh)
            salt_profile(&mut k, profile_salt);
            // (likewise a database lens profile: thumbnails of every other photo keep their keys)
            if lens != 0 {
                k.u64(lens);
            }
            if decoder != 0 {
                k.str("decoder").u64(decoder);
            }
            if retouch != 0 {
                k.str("retouch").u64(retouch);
            }
            if relight != 0 {
                k.str("relight").u64(relight);
            }
            k.finish()
        };
        let cache = thumb_bucket.map(|b| (self.media.rendered.clone(), Self::with_smart_wb(thumb_key(b), smart_wb)));
        let original_keys = OriginalKeys { cache: thumb_bucket.filter(|_| smart_wb != 0).map(thumb_key), view: None };
        // an online-only original is never read for a thumbnail: that would download it, and a grid scrolled through
        // a synced library would download it photo by photo (Build Previews still renders it). Whether it is one is
        // asked where the job runs, whatever source the job holds. What Build Previews kept, the largest size, may
        // answer a smaller one
        let cache_only = thumb_bucket.map(|b| {
            let largest = THUMB_SIZES[THUMB_SIZES.len() - 1];
            super::render::CacheOnly {
                check: self.media.online_only,
                larger: (b < largest).then(|| Self::with_smart_wb(thumb_key(largest), smart_wb)),
            }
        });
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: Some(source_key),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: SourceInfo { retouch: faces, relight: relight_in, ..self.media.with_profiles_for(&p, source_info(&p)) },
            settings: shown,
            request,
            key,
            cache,
            stages: None,
            stages_readonly: false,
            view_cache: None,
            original_keys,
            display: None,
            on_screen: false,
            slide: None,
            preview_cut: None,
            display_fit: None,
            mask_ask: None,
            view_after: None,
            stop: None,
            ai_defringe,
            curve_input: None,
            cache_only,
            source_edge: None,
        })
    }

    /// A render of `id` with `settings` in place of its own, fitting `max_w × max_h` (the loupe's
    /// temporary preview while hovering a preset or profile; nothing is committed or cached).
    pub fn preview_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool, settings: &DevelopSettings) -> Option<RenderJob> {
        self.preview_job_shared(id, max_w, max_h, apply_crop, &Arc::new(settings.clone()), settings.hash64())
    }

    /// [`Self::preview_job`] for settings a caller keeps from one frame to the next, with their hash (`settings.hash64()`):
    /// nothing is copied or hashed here, so a loupe that asks for the same preview on every frame costs no more than
    /// the job itself.
    pub fn preview_job_shared(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        apply_crop: bool,
        settings: &Arc<DevelopSettings>,
        settings_hash: u64,
    ) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        // the source as these settings develop it: another camera profile (or none) decodes anew
        let mut p = (**self.catalog.photo(id)?).clone();
        // (and another denoiser than the photo's own has its own denoised picture)
        let (source, denoise_salt) = self.snapshot_source(&p, settings, job.level, true);
        job.source = source;
        p.develop = settings.clone();
        job.settings = settings.clone();
        job.ai_defringe = self.aidefringe_for_render(&p, settings, false).ok().flatten();
        // (the imported camera profile's file is in the key, as in `render_job`'s: a profile file replaced under the
        // same id is a new picture)
        let profile_salt = self.media.camera_profile_salt(&p, &settings.profile.id);
        // (the photo's database lens profile stays part of it: a profile looked up again renders afresh)
        let lens = self.catalog.photo(id).map_or(0, |p| super::quick::lens_key(p));
        let decoder = render_interpretation(&p);
        job.key = settings_hash
            ^ denoise_salt
            ^ self.denoise.texture_epoch(denoise_salt)
            ^ crate::files::render_key(settings)
            ^ ((max_w as u64) << 40)
            ^ ((max_h as u64) << 20)
            ^ (apply_crop as u64)
            ^ (job.level as u64) << 60;
        job.key ^= lens.rotate_left(31) ^ fold_salt(profile_salt).rotate_left(43) ^ decoder.rotate_left(47);
        job.key ^= self.smart_wb_key(&p).rotate_left(37);
        // (a hover over a local profile follows its file, as every other render of it does)
        job.key ^= LoadOptions::of(settings).profile_key.map_or(0, |k| (k as u64) ^ ((k >> 64) as u64)).rotate_left(29);
        // (fork, issue #344: Relight's field for these settings, not the photo's own: `render_job` took the photo's, which
        // holds none while its light is off, so a hovered Light Preset rendered the photo unlit)
        let (relight, relight_in) = self.relight_for(&p, settings);
        job.info.relight = relight_in;
        job.key ^= relight.rotate_left(59);
        job.key ^= job.ai_defringe.as_ref().map_or(0, |a| a.key().rotate_left(11));
        Some(job)
    }

    /// `ck` with AI Defringe's correction in it, when the render uses one: a thumbnail rendered before the correction
    /// was there is not taken for one with it.
    fn with_ai_defringe(ck: Hash128, a: Option<&crate::aidefringe::ForRender>) -> Hash128 {
        match a {
            Some(a) => {
                let mut k = Hasher128::new();
                k.u64(ck.0 as u64).u64((ck.0 >> 64) as u64).str("aidefringe").u64(a.key());
                k.finish()
            }
            None => ck,
        }
    }

    /// Cache key of a variant thumbnail ([`Self::variant_job`]).
    /// `profile_salt`: [`MediaCache::camera_profile_salt`] of `settings`' profile.
    pub fn variant_key(p: &Photo, settings: &DevelopSettings, edge: usize, profile_salt: u128) -> Hash128 {
        let mut k = Hasher128::new();
        k.str(&content_key(p)).str("variant").u64(settings.hash64() ^ crate::files::render_key(settings)).u64(edge as u64).u64(RENDER_CACHE_VERSION);
        with_process(&mut k, settings).u64(crate::camera_profiles::cache_key());
        if let Some(local) = LoadOptions::of(settings).profile_key {
            k.u64(local as u64).u64((local >> 64) as u64);
        }
        salt_profile(&mut k, profile_salt);
        let lens = super::quick::lens_key(p);
        if lens != 0 {
            k.u64(lens);
        }
        let decoder = render_interpretation(p);
        if decoder != 0 {
            k.str("decoder").u64(decoder);
        }
        k.finish()
    }

    /// A thumbnail of `id` rendered with `settings` instead of its own (profile and preset
    /// browsers): from the thumbnail-level source, long edge `edge` (≤ 512), cropped. The result
    /// is cached (memory + the library's disk cache) under the photo's content and the settings
    /// hash, so a variant renders once; `key` is derived from the same hash, so a frontend can
    /// keep one texture per variant.
    pub fn variant_job(&mut self, id: PhotoId, settings: &DevelopSettings, edge: usize) -> Option<RenderJob> {
        let mut p = (**self.catalog.photo(id)?).clone();
        let edge = edge.clamp(16, SourceLevel::Thumb.max_edge());
        let level = SourceLevel::Thumb;
        // decoded as these settings develop it (their camera profile, or none; their camera colour)
        let settings = Arc::new(settings.clone());
        let (source, denoise_salt) = self.snapshot_source(&p, &settings, level, true);
        p.develop = settings.clone();
        // with AI Defringe's correction when these settings use it and it is made
        let ai_defringe = self.aidefringe_for_render(&p, &settings, false).ok().flatten();
        let base = Self::with_ai_defringe(
            Self::variant_key(&p, &settings, edge, self.media.camera_profile_salt(&p, &settings.profile.id)),
            ai_defringe.as_ref(),
        );
        let smart_wb = self.source_wb_key(&p, Some(&source));
        let (retouch, faces) = self.retouch_for(&p, &settings);
        let (relight, relight_in) = self.relight_for(&p, &settings);
        let salted = |ck: Hash128| {
            let ck = if denoise_salt == 0 {
                ck
            } else {
                Hasher128::new().u64(ck.0 as u64).u64((ck.0 >> 64) as u64).str("denoise").u64(denoise_salt).finish()
            };
            crate::retouch_input::salted(crate::retouch_input::salted(ck, retouch), relight)
        };
        let ck = salted(Self::with_smart_wb(base, smart_wb));
        let original_keys = OriginalKeys { cache: (smart_wb != 0).then(|| salted(base)), view: None };
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: Some(super::quick::source_identity(&p)),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: SourceInfo { retouch: faces, relight: relight_in, ..self.media.with_profile_for(&p, &settings.profile.id, source_info(&p)) },
            settings,
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            key: (ck.0 as u64) ^ ((ck.0 >> 64) as u64) ^ self.denoise.texture_epoch(denoise_salt),
            cache: Some((self.media.rendered.clone(), ck)),
            stages: None,
            stages_readonly: false,
            view_cache: None,
            original_keys,
            display: None,
            on_screen: false,
            slide: None,
            preview_cut: None,
            display_fit: None,
            mask_ask: None,
            view_after: None,
            stop: None,
            ai_defringe,
            curve_input: None,
            cache_only: None,
            source_edge: None,
        })
    }

    /// A square close-up of `face` (normalized, in the photo's upright frame) for a People card: the
    /// photo's own look with its crop replaced by a square around the face (room for hair and chin),
    /// at least `edge` pixels across (rounded up to [`FACE_EDGE_STEP`], ≤ 512, so a tile size
    /// between two steps reuses the cached one). An unedited raw's tile is cut from the camera's
    /// embedded preview when that holds the square at [`crate::face_tiles::SOFT_LIMIT`] of the
    /// size asked or more ([`crate::face_tiles`]); else, and for every other photo, the source
    /// level is the smallest that keeps the face sharp, up to the preview. Cached (memory and the
    /// library's thumbnail cache on disk) like [`Self::variant_job`], and `key` likewise follows
    /// the content: a later launch shows the tile without reading the original.
    pub fn face_job(&mut self, id: PhotoId, face: lightcraft_geom::Rect, edge: usize) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        // `face` is on the upright (EXIF-oriented) photo; the crop below is in the frame after the
        // user's Rotate Left/Right, so carry the box (and the photo's size) over to it.
        let orient = p.develop.orientation;
        let face = orient.map_norm_rect(face);
        let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
        let (w, h) = if orient.swaps_axes() { (h, w) } else { (w, h) };
        let side = ((face.x1 - face.x0) * w).max((face.y1 - face.y0) * h) * 1.7;
        // finite, within the photo, and never wider than its short side (so the clamps below are valid)
        let side = if side.is_finite() { side.clamp(1.0, w.min(h)) } else { w.min(h) };
        let (cx, cy) = ((face.x0 + face.x1) / 2.0 * w, (face.y0 + face.y1) / 2.0 * h);
        let (cx, cy) = (if cx.is_finite() { cx } else { w / 2.0 }, if cy.is_finite() { cy } else { h / 2.0 });
        let (x0, y0) = (cx.clamp(side / 2.0, w - side / 2.0) - side / 2.0, cy.clamp(side / 2.0, h - side / 2.0) - side / 2.0);
        let rect = lightcraft_geom::Rect { x0: x0 / w, y0: y0 / h, x1: (x0 + side) / w, y1: (y0 + side) / h };
        let mut settings = (*p.develop).clone();
        settings.crop = lightcraft_develop::Crop { geometry: lightcraft_geom::CropGeometry { rect, angle: 0.0 }, ..Default::default() };
        let edge = face_edge(edge);
        // pixels along the long edge that leave `edge` across the crop
        let needed = (edge as f64 * w.max(h) / side).ceil().min(SourceLevel::Preview.max_edge() as f64);
        let level = SourceLevel::for_size(needed as usize);
        let source = self.media.source_ref_for(&p, level, LoadOptions::of(&settings));
        // the photo's own look, so with its AI Defringe correction when it is on and made
        let ai_defringe = self.aidefringe_for_render(&p, &settings, false).ok().flatten();
        let base = Self::with_ai_defringe(
            Self::variant_key(&p, &settings, edge, self.media.camera_profile_salt(&p, &settings.profile.id)),
            ai_defringe.as_ref(),
        );
        let smart_wb = self.source_wb_key(&p, Some(&source));
        let ck = Self::with_smart_wb(base, smart_wb);
        let original_keys = OriginalKeys { cache: (smart_wb != 0).then_some(base), view: None };
        // (a raw's embedded preview has no correction: a corrected tile is rendered)
        let preview_cut = if ai_defringe.is_some() { None } else { self.face_preview_cut(&p, rect, edge, needed as usize) };
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: Some(super::quick::source_identity(&p)),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.media.with_profiles_for(&p, source_info(&p)),
            settings: Arc::new(settings),
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            key: (ck.0 as u64) ^ ((ck.0 >> 64) as u64),
            cache: Some((self.media.rendered.clone(), ck)),
            stages: None,
            stages_readonly: false,
            view_cache: None,
            original_keys,
            display: None,
            on_screen: false,
            slide: None,
            preview_cut,
            display_fit: None,
            mask_ask: None,
            view_after: None,
            stop: None,
            ai_defringe,
            curve_input: None,
            cache_only: None,
            source_edge: None,
        })
    }

    /// How a face tile of `p` can come from its embedded preview ([`crate::face_tiles`]): only an
    /// unedited raw (whose grid thumbnail is that preview too) not known to be offline, upright as
    /// imported, with a preview loader installed. `rect` is the square around the face, `edge` the
    /// tile, `needed` the source's long edge the develop render would ask for.
    fn face_preview_cut(&self, p: &Photo, rect: lightcraft_geom::Rect, edge: usize, needed: usize) -> Option<crate::face_tiles::PreviewCut> {
        let (path, loader) = self.embedded_of(p)?;
        if p.develop.orientation != lightcraft_geom::Orientation::Normal || self.media.availability.is_offline(&path) || p.width == 0 || p.height == 0
        {
            return None;
        }
        let want = needed.max(edge).max(1);
        let min = (want as f64 * crate::face_tiles::SOFT_LIMIT).ceil() as usize;
        let aspect = f64::from(p.width) / f64::from(p.height);
        Some(crate::face_tiles::PreviewCut { path, loader, want, min, rect, aspect, edge })
    }

    /// Size-independent cache key of a photo's view render (loupe) for its current settings, and the
    /// original's key when that one is salted for an offline Smart Preview. The denoised picture, camera
    /// profile and lens profile in use are part of it (as of the render's own key, [`Self::variant_key`]):
    /// a view rendered before the photo's AI Denoise result was there is not shown as the denoised one.
    pub(crate) fn view_keys(&self, p: &Photo, apply_crop: bool) -> (Hash128, Option<Hash128>) {
        self.view_keys_for(p, apply_crop, None)
    }

    fn view_keys_for(&self, p: &Photo, apply_crop: bool, source: Option<&SourceRef>) -> (Hash128, Option<Hash128>) {
        // (the memo the photo's render job has just filled: a key asked for on every frame hashes no settings)
        let settings_hash =
            self.media.settings_hashes.peek(p.id, &p.develop).unwrap_or_else(|| p.develop.hash64() ^ crate::files::render_key(&p.develop));
        self.view_keys_with_hash(p, apply_crop, settings_hash, source)
    }

    /// The same keys when many photos share one settings hash (`hash64() ^ render_key`).
    pub(crate) fn view_keys_with_hash(
        &self,
        p: &Photo,
        apply_crop: bool,
        settings_hash: u64,
        source: Option<&SourceRef>,
    ) -> (Hash128, Option<Hash128>) {
        let salt = self.media.denoise_salt(p.id, &p.develop)
            ^ self.aidefringe_salt(p).rotate_left(11)
            ^ self.retouch_salt(p, &p.develop).rotate_left(53)
            ^ self.relight_salt(p, &p.develop).rotate_left(59);
        let original = Self::view_key_with(p, settings_hash, apply_crop, self.media.camera_profile_salt(p, &p.develop.profile.id), salt);
        let smart_wb = self.source_wb_key(p, source);
        (Self::with_smart_wb(original, smart_wb), (smart_wb != 0).then_some(original))
    }

    /// The first of [`Self::view_keys`]: where a render of `p` as it is now is kept.
    #[cfg(test)]
    pub(crate) fn view_key(&self, p: &Photo, apply_crop: bool) -> Hash128 {
        self.view_keys(p, apply_crop).0
    }

    /// What tells a photo's view render apart across sessions (the prepared-preview marker), the same whether or not the
    /// original is offline: the original's key of [`Self::view_keys`] with what AI Defringe adds given
    /// ([`Self::aidefringe_identity`]: the correction, wherever it is, where the renderer's key takes
    /// [`Self::aidefringe_salt`], the correction in memory now), and without the faces and light fields held in memory (the
    /// settings that use them are in `settings_hash`, `hash64() ^ render_key`).
    pub(crate) fn original_view_key(&self, p: &Photo, apply_crop: bool, settings_hash: u64, defringe: u64) -> Hash128 {
        let salt = self.media.denoise_salt(p.id, &p.develop) ^ defringe.rotate_left(11);
        Self::view_key_with(p, settings_hash, apply_crop, self.media.camera_profile_salt(p, &p.develop.profile.id), salt)
    }

    /// The original's view key ([`Self::view_keys`]) from its parts. `profile_salt`: [`MediaCache::camera_profile_salt`] of the photo's profile;
    /// `salt`: [`MediaCache::denoise_salt`] of its settings.
    ///
    /// `settings_hash`: the hash of `p.develop` ([`SettingsHashes`], the per-photo memo: hashing the settings writes every
    /// stroke of every mask to JSON, which a key asked for on every frame must not do).
    pub(crate) fn view_key_with(p: &Photo, settings_hash: u64, apply_crop: bool, profile_salt: u128, salt: u64) -> Hash128 {
        let mut k = Hasher128::new();
        k.str(&content_key(p)).str("view").u64(settings_hash).u64(apply_crop as u64).u64(RENDER_CACHE_VERSION);
        with_process(&mut k, &p.develop).u64(crate::camera_profiles::cache_key());
        if let Some(local) = LoadOptions::of(&p.develop).profile_key {
            k.u64(local as u64).u64((local >> 64) as u64);
        }
        if salt != 0 {
            k.u64(salt);
        }
        salt_profile(&mut k, profile_salt);
        let lens = super::quick::lens_key(p);
        if lens != 0 {
            k.u64(lens);
        }
        let decoder = render_interpretation(p);
        if decoder != 0 {
            k.str("decoder").u64(decoder);
        }
        k.finish()
    }

    /// The loupe's render job: like [`Self::render_job`], and a full-quality result is kept as the
    /// photo's view preview (memory, and disk with a library) for [`Self::quick_view_job`].
    pub fn loupe_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        let job = self.queued_loupe_job(id, max_w, max_h, apply_crop)?;
        Some(self.single_job(job))
    }

    pub(crate) fn queued_loupe_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        let p = self.catalog.photo(id)?;
        // The proxy can still be decoded in memory after a build invalidated its availability.
        let (key, original) = self.view_keys_for(p, apply_crop, Some(&job.source));
        job.view_cache = Some((self.media.rendered.clone(), key));
        job.original_keys.view = original;
        Some(job)
    }

    /// The key the loupe's view render of photo `id` is kept under for its settings now ([`Self::loupe_job`]): its
    /// file's content, settings, crop, process version and the camera, local, lens and denoise inputs. Stable across
    /// sessions; the loupe's finished full-size picture is kept on disk under it and its render's own key (#178).
    pub fn view_cache_key(&mut self, id: PhotoId, apply_crop: bool) -> Option<Hash128> {
        let p = self.catalog.photo(id)?;
        self.media.settings_hashes.get(id, &p.develop);
        Some(self.view_keys(p, apply_crop).0)
    }

    /// A render of one window of the loupe's frame, for a view zoomed past what one whole-frame
    /// render can hold: the frame is `full_w × full_h` (the size the loupe would draw it at) and
    /// the result is `window`'s pixels of it, at that scale, from the source level that size needs.
    /// Nothing is cached here (a window is only worth keeping while it is on screen). `None`: no
    /// such photo, or the window reads (spots, Auto Mask strokes) more than one render can hold.
    pub fn region_job(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lightcraft_pipeline::PixelWindow,
        apply_crop: bool,
    ) -> Option<RenderJob> {
        self.region_job_of(id, full_w, full_h, window, apply_crop, false)
    }

    /// [`Self::region_job`] of the photo without its edits (its crop kept): the Before side.
    pub fn region_job_before(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lightcraft_pipeline::PixelWindow,
        apply_crop: bool,
    ) -> Option<RenderJob> {
        self.region_job_of(id, full_w, full_h, window, apply_crop, true)
    }

    fn region_job_of(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lightcraft_pipeline::PixelWindow,
        apply_crop: bool,
        before: bool,
    ) -> Option<RenderJob> {
        let mut job = self.render_job(id, full_w, full_h, before, apply_crop)?;
        // what the window's spots and Auto Mask strokes read must fit in one render: else the
        // caller keeps the whole-frame render (a window alone would come out wrong)
        let p = self.catalog.photo(id)?;
        let frame = lightcraft_pipeline::geometry::Frame::with_lens(
            p.width.max(1) as usize,
            p.height.max(1) as usize,
            &job.settings,
            apply_crop,
            p.embedded_lens.as_deref(),
        );
        let ppl = frame.px_per_long(full_w);
        lightcraft_pipeline::spots::window_for_reads_checked(&job.settings, &frame, full_w, full_h, ppl, window.clamped(full_w, full_h))?;
        job.request.window = Some(window);
        job.key = Hasher128::new()
            .u64(job.key)
            .str("window")
            .u64(window.x as u64)
            .u64(window.y as u64)
            .u64(window.w as u64)
            .u64(window.h as u64)
            .finish()
            .0 as u64;
        Some(job)
    }

    /// The embedded preview of an unedited raw (path, loader), when the app installed a loader.
    fn embedded_of(&self, p: &Photo) -> Option<(String, PreviewLoader)> {
        match (&p.source, &self.media.preview_loader) {
            // (never for a photo on macOS Colour that this Mac makes: its colours are not the camera's, so it waits)
            (Source::File { path }, Some(l)) if p.kind == MediaKind::Raw && crate::import::has_import_look(p) && !crate::files::macos_shows(p) => {
                Some((path.clone(), l.clone()))
            }
            _ => None,
        }
    }

    /// Whether `p`'s thumbnail can be the camera's own JPEG, so a frontend can skip the sensor
    /// decode behind it.
    ///
    /// The grid shows this JPEG first in any case ([`QuickJob`]: "grid thumbnails of unedited raws
    /// likewise start from the embedded preview"), and then paid for a render of the raw to replace
    /// it. That render decodes the whole sensor — 50 of a 56 MB Fuji RAF's bytes — for a 512 px
    /// thumbnail the 4 416 × 2 944 embedded JPEG already covers, and on a share at 1.2 MB/s it is
    /// 45 s a photo: a 149-photo folder spent 8.3 GB of traffic on thumbnails, and the queue behind
    /// it delayed the render the user was waiting for.
    ///
    /// Only unedited raws answer `true`: any edit must be rendered, and `has_import_look` is what
    /// says the photo still looks the way it did at import. A photo the user edits re-renders
    /// through the ordinary path, because its thumbnail key (settings hash) changes.
    pub fn embedded_thumb_is_final(&self, p: &Photo) -> bool {
        self.embedded_of(p).is_some()
    }

    /// The camera's embedded preview of a raw file, for the face scan. Faces are read from the unedited picture, so the
    /// photo's edits do not matter, and the camera's own JPEG (oriented, display-ready) costs a fraction of decoding the
    /// raw. `None` for anything else, and where the host installed no loader.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn scan_preview_of(&self, p: &Photo) -> Option<(String, PreviewLoader)> {
        match (&p.source, &self.media.preview_loader) {
            (Source::File { path }, Some(l)) if p.kind == MediaKind::Raw => Some((path.clone(), l.clone())),
            _ => None,
        }
    }

    /// Something to show in the loupe right away for `id` (see [`QuickJob`]): its cached view
    /// render, else (with `camera_jpeg`) the embedded preview of an unedited raw, else a cached or
    /// fresh thumbnail.
    ///
    /// The loupe asks for the camera's JPEG only once the raw can't be rendered: its colours and
    /// lens correction are the camera's, so swapping it for the render a moment later made the
    /// photo change colour and shift on screen.
    /// The key [`Self::quick_view_job`] gives a stand-in for `id` as the photo looks now: a stand-in
    /// texture with another key is of an older look (settings or file), and a frontend that must
    /// never show one compares it to this.
    pub fn quick_view_key(&self, id: PhotoId, apply_crop: bool, camera_jpeg: bool) -> Option<u64> {
        let p = self.catalog.photo(id)?;
        // (the loupe's render job for this frame has just remembered the hash: a frame draws without hashing the settings)
        let hash = self.media.settings_hashes.peek(id, &p.develop).unwrap_or_else(|| p.develop.hash64() ^ crate::files::render_key(&p.develop));
        Some(Self::quick_key(p, hash, apply_crop, camera_jpeg, self.media.camera_profile_salt(p, &p.develop.profile.id)) ^ self.quick_salt(p))
    }

    /// The hash of photo `id`'s develop settings as they are now (the memo [`SettingsHashes`] keeps per photo: the
    /// settings are hashed once per edit, not once per frame). `None`: no such photo.
    pub fn settings_hash(&mut self, id: PhotoId) -> Option<u64> {
        let p = self.catalog.photo(id)?;
        Some(self.media.settings_hashes.get(id, &p.develop))
    }

    /// [`Self::settings_hash`] of what a view of photo `id` shows: without the crop, its crop is no part of it.
    pub fn view_settings_hash(&mut self, id: PhotoId, with_crop: bool) -> Option<u64> {
        if with_crop {
            return self.settings_hash(id);
        }
        let uncropped = self.media.uncropped.of(id, &self.catalog.photo(id)?.develop);
        uncropped.map(|(_, hash)| hash).or_else(|| self.settings_hash(id))
    }

    /// `profile_salt`: [`MediaCache::camera_profile_salt`] of the photo's profile (0 keeps every other photo's key).
    /// `settings_hash`: the hash of `p.develop` (see [`Self::view_key_with`]).
    fn quick_key(p: &Photo, settings_hash: u64, apply_crop: bool, camera_jpeg: bool, profile_salt: u128) -> u64 {
        let mut h = Hasher128::new();
        // (the photo too: a virtual copy shares the file and, unedited, the settings)
        h.str(&content_key(p)).str("quick").u64(settings_hash).u64(apply_crop as u64).u64(camera_jpeg as u64).u64(p.id.0);
        salt_profile(&mut h, profile_salt);
        h.finish().0 as u64 ^ render_interpretation(p).rotate_left(43)
    }

    /// What the faces, the light fields and an offline Smart Preview's white balance add to [`Self::quick_key`].
    fn quick_salt(&self, p: &Photo) -> u64 {
        self.retouch_salt(p, &p.develop).rotate_left(53) ^ self.relight_salt(p, &p.develop).rotate_left(59) ^ self.smart_wb_key(p).rotate_left(47)
    }

    pub fn quick_view_job(&mut self, id: PhotoId, max_edge: usize, apply_crop: bool, camera_jpeg: bool) -> Option<QuickJob> {
        let p = self.catalog.photo(id)?.clone();
        if p.is_video() {
            return None;
        }
        let small = if apply_crop { Some(Box::new(self.thumb_job(id, THUMB_SIZES[THUMB_SIZES.len() - 1])?)) } else { None };
        // (the thumbnail job itself starts with the cached thumbnail, after the sharper embedded preview)
        let hash = self.media.settings_hashes.get(id, &p.develop);
        let profile_salt = self.media.camera_profile_salt(&p, &p.develop.profile.id);
        let (salted, original) = self.view_keys(&p, apply_crop);
        let cached = original.into_iter().chain([salted]).map(|k| (self.media.rendered.clone(), k)).collect();
        let key = Self::quick_key(&p, hash, apply_crop, camera_jpeg, profile_salt) ^ self.quick_salt(&p);
        let embedded = self.embedded_of(&p).filter(|_| camera_jpeg).map(|(path, l)| (path, l, max_edge.clamp(1, SourceLevel::Preview.max_edge())));
        let embedded_cache = embedded.as_ref().map(|(_, _, edge)| {
            let cache = self.media.rendered.clone();
            let generation = cache.generation();
            (cache, Hasher128::new().str(&content_key(&p)).str("embedded").u64(*edge as u64).finish(), generation)
        });
        Some(QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached,
            embedded,
            embedded_cache,
            embedded_on_disk: false,
            minimum_embedded_edge: None,
            small,
            small_cache_only: false,
            cache_only: None,
            tone_reference: None,
        })
    }

    /// The camera's embedded JPEG of an unedited raw at up to `max_edge` pixels (its full size for
    /// a camera that stores one), for the loupe zoomed to 100 % while LightCraft renders the window
    /// on screen: a focus check needs the pixels at once, and a 45 MP render of the window takes
    /// seconds. Not kept in any cache (a full-size picture is 180 MB). `None` for other photos.
    ///
    /// `match_view = Some(apply_crop)` matches the picture's low-frequency tone and colour to the
    /// photo's own view render ([`Self::view_keys`] in the rendered cache, where the loupe keeps
    /// it), so swapping to the camera JPEG and back does not flicker between two exposures (issue
    /// #5629). Without that view render kept (or with one of another shape) the job fails rather
    /// than show the camera's own look: ask [`Self::view_render_kept`] first. The match is part of
    /// the job's key.
    pub fn embedded_full_job(&mut self, id: PhotoId, max_edge: usize, match_view: Option<bool>) -> Option<QuickJob> {
        let p = self.catalog.photo(id)?.clone();
        let (path, l) = self.embedded_of(&p)?;
        let tone_reference = match_view.map(|crop| {
            let (key, original) = self.view_keys(&p, crop);
            (self.media.rendered.clone(), key, original)
        });
        let mut h = Hasher128::new();
        h.str(&content_key(&p)).str("embedded-full").u64(id.0).u64(max_edge as u64);
        match &tone_reference {
            Some((_, key, original)) => {
                h.str("matched");
                for k in original.iter().chain([key]) {
                    h.u64((k.0 >> 64) as u64).u64(k.0 as u64);
                }
            }
            None => {
                h.str("unmatched");
            }
        }
        let key = h.finish().0 as u64;
        Some(QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached: Vec::new(),
            embedded: Some((path, l, max_edge.max(1))),
            embedded_cache: None,
            embedded_on_disk: false,
            minimum_embedded_edge: None,
            small: None,
            small_cache_only: false,
            cache_only: None,
            tone_reference,
        })
    }

    /// Whether the view render a matched [`Self::embedded_full_job`] needs is kept (memory, or a
    /// file on disk; nothing is loaded or reordered): a memory look-up, at worst a file header
    /// read, so the loupe can ask each frame instead of sending a job that fails.
    pub fn view_render_kept(&self, id: PhotoId, apply_crop: bool) -> bool {
        self.catalog.photo(id).is_some_and(|p| {
            let (key, original) = self.view_keys(p, apply_crop);
            original.into_iter().chain([key]).any(|k| self.media.rendered.dims(k).is_some())
        })
    }

    /// A first grid thumbnail for an unedited raw: the cached render for `job` (the real
    /// thumbnail job, from [`Self::thumb_job`]) if there is one — then the result carries
    /// [`QuickSource::Cached`] and `job.key` and is final — else its embedded preview, else `job`
    /// itself: the grid queues no render behind an unedited raw's quick thumbnail
    /// ([`Self::embedded_thumb_is_final`]), so a preview that can't be read must not leave the
    /// cell empty (issue #1448). `None` for other photos (render them directly).
    pub fn quick_thumb_job(&mut self, job: &RenderJob) -> Option<QuickJob> {
        let p = self.catalog.photo(job.photo)?.clone();
        let (path, l) = self.embedded_of(&p)?;
        let edge = job.request.max_w.max(job.request.max_h);
        Some(QuickJob {
            request_id: 0,
            photo: job.photo,
            key: job.key,
            cached: job.cache_reads().map(|(c, k)| (c.clone(), k)).collect(),
            embedded: Some((path, l, edge)),
            // the camera JPEG is this thumbnail (an unedited raw): kept with the rendered ones, under
            // a key of its own, so the folder's next visit reads it from the thumbnail cache
            embedded_cache: job.cache.as_ref().map(|(c, k)| (c.clone(), embedded_thumb_key(job.original_keys.cache.unwrap_or(*k)), c.generation())),
            embedded_on_disk: true,
            minimum_embedded_edge: None,
            small: Some(Box::new(job.clone())),
            small_cache_only: false,
            cache_only: job.cache_only.zip(match &job.origin {
                Source::File { path } => Some(path.clone()),
                _ => None,
            }),
            tone_reference: None,
        })
    }

    /// Accept a finished job's loaded source into the cache. What the decode learnt about the file that the catalog
    /// has wrong is corrected too ([`Self::learn_as_shot_wb`]).
    pub fn accept(&mut self, r: &RenderResult) {
        if let Some(src) = &r.loaded {
            self.accept_loaded(r.photo, r.level, r.source_key, src);
        }
    }

    /// [`Self::accept`] of a source decoded for photo `id` at `level`: kept when it still serves the photo. Whether it was.
    pub(super) fn accept_loaded(&mut self, id: PhotoId, level: SourceLevel, source_key: Option<Hash128>, src: &DecodedSource) -> bool {
        if !self.keep_loaded(id, level, source_key, src) {
            return false;
        }
        if let Some(info) = &src.info {
            self.learn_as_shot_wb(id, info);
        }
        true
    }

    /// For a read-only query: keep a finished job's loaded source as [`Self::accept`] would, without correcting the
    /// catalog. A source that has something to teach the catalog ([`Self::learn_as_shot_wb`]) is not kept, so the
    /// next ordinary render decodes the file again and its `accept` learns it.
    pub fn cache_source_read_only(&mut self, r: &RenderResult) {
        let Some(src) = &r.loaded else { return };
        let teaches = src.info.as_ref().is_some_and(|info| self.as_shot_wb_to_learn(r.photo, info).is_some());
        if !teaches {
            self.keep_loaded(r.photo, r.level, r.source_key, src);
        }
    }

    /// Keep a decoded source in the cache when it still serves the photo: it is the photo's file, decoded for its
    /// settings, with the denoised picture the photo has now. Whether it was kept.
    fn keep_loaded(&mut self, id: PhotoId, level: SourceLevel, source_key: Option<Hash128>, src: &DecodedSource) -> bool {
        if !self.loaded_serves(id, source_key, src) {
            return false;
        }
        if let Some(twin) = &src.denoised {
            self.denoise_note_product(&twin.product_key);
        }
        // (a smart preview never has a denoised picture, and macOS Colour decodes without it while Denoise is off)
        let pairs = self.catalog.photo(id).is_some_and(|p| self.media.pairs_denoise(p, src.options));
        let wanted = self.media.denoise.spec(id).filter(|_| pairs).map(|s| &s.key);
        if !src.from_proxy && src.denoised.as_ref().map(|t| &t.product_key) != wanted {
            return false;
        }
        self.media.insert_source(id, level, src.clone());
        true
    }

    /// Record the as-shot white balance a decode of photo `id`'s file read (`info`) when the catalog has another:
    /// a raw imported before its camera's matrices gave it a Kelvin scale keeps 6500 / 0 (the relative scale's
    /// reference) until its file is next decoded (issue #730). Bookkeeping, not an undo step; the look does not
    /// change (the pipeline reads the stored settings against the real as-shot white either way), only what As Shot
    /// says and what a smart preview renders with. Only for raws edited in Kelvin.
    fn learn_as_shot_wb(&mut self, id: PhotoId, info: &SourceInfo) {
        let Some(read) = self.as_shot_wb_to_learn(id, info) else { return };
        if let Err(e) = self.apply_system(Op::SetAsShotWb { id, wb: Some(read) }) {
            log::warn!("photo {}: as-shot white balance not recorded: {e}", id.0);
        }
    }

    /// The as-shot white balance [`Self::learn_as_shot_wb`] would record from `info`; `None` when the catalog
    /// already has it or it doesn't apply.
    fn as_shot_wb_to_learn(&self, id: PhotoId, info: &SourceInfo) -> Option<(f64, f64)> {
        let p = self.catalog.photo(id)?;
        if !info.raw || info.relative_wb || !p.develops_raw() || crate::files::relative_wb(p) {
            return None;
        }
        let read = (info.as_shot_temp, info.as_shot_tint);
        (read.0.is_finite() && read.1.is_finite() && p.as_shot_wb != Some(read)).then_some(read)
    }

    /// Synchronous render (CLI, MCP, tests).
    pub fn render_now(&mut self, id: PhotoId, max_w: usize, max_h: usize) -> Result<Rendered, String> {
        lightcraft_pipeline::check_output_size(max_w, max_h)?;
        self.retouch_before_export(id);
        // (fork, `fork/retouch-background.md`: Background Swap's picture, loaded here on this thread)
        if let Some(p) = self.catalog.photo(id).cloned()
            && let Err(e) = self.backdrop_now(&p, &p.develop)
        {
            log::warn!("portrait: photo {} renders without its background picture: {e}", id.0);
        }
        // (fork, issue #288: Relight's field, made here on this thread)
        if let Err(e) = self.relight_now(id) {
            log::warn!("relight: photo {} renders without its light: {e}", id.0);
        }
        let job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        let r = job.run();
        self.accept(&r);
        r.rendered
    }

    /// Synchronous render for export: like [`Self::render_now`], into colour space `space` with
    /// sample format `depth`.
    pub fn render_export(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lightcraft_pipeline::OutputSpace,
        depth: lightcraft_pipeline::OutputDepth,
    ) -> Result<Rendered, String> {
        // (fork, `fork/retouch-background.md`: Background Swap's picture, loaded here; a missing one fails the export)
        if let Some(p) = self.catalog.photo(id).cloned()
            && lightcraft_develop::retouch::active(&p.develop)
        {
            self.backdrop_now(&p, &p.develop).map_err(|e| format!("{}: {e}", p.file_name))?;
        }
        // (fork, issue #288: Relight's field, made here; one that can't be made fails the export)
        self.relight_now(id)?;
        let r = self.export_job(id, max_w, max_h, space, depth)?.run();
        self.accept(&r);
        r.rendered
    }

    /// The job [`Self::render_export`] runs, to run elsewhere (e.g. a background export thread).
    pub fn export_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lightcraft_pipeline::OutputSpace,
        depth: lightcraft_pipeline::OutputDepth,
    ) -> Result<RenderJob, String> {
        lightcraft_pipeline::check_output_size(max_w, max_h)?;
        self.retouch_before_export(id);
        let mut job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        // An export develops from a source at least twice its size, so it is resized down with a good filter
        // rather than made from a preview just covering it (for a raw, a binned and box-reduced image)
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let level = SourceLevel::for_size(source_edge_needed(&p, &job.settings, true, max_w.max(max_h)).saturating_mul(2));
        if level.max_edge() > job.level.max_edge() {
            job.source = self.media.source_ref(&p, level);
            job.key ^= ((job.level as u64) << 60) ^ ((level as u64) << 60);
            job.level = level;
        }
        // (never from a smart preview: Use Smart Previews instead of Originals is for viewing and editing)
        self.original_job(&mut job);
        // An export renders the full image: never a thumbnail's source developed from a smaller copy of the raw
        // image that the file keeps (Lightroom's merged DNGs)
        let reduced = match &job.source {
            SourceRef::Loaded(s) => s.reduced,
            SourceRef::Fit { from, .. } => from.reduced,
            _ => false,
        };
        if reduced {
            let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
            job.source = self.media.source_ref_uncached(&p, job.level);
        }
        // An export is made from the denoised picture its Denoise amount asks for, made when the job runs if the
        // background queue has not got to it. (A source kept in memory may lack the picture, so the job reads the file.)
        if let Some(wanted) = self.denoise_for_export(id, &job.settings)? {
            let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
            job.source = self.media.source_ref_uncached(&p, job.level);
            if let SourceRef::File { denoise, .. } = &mut job.source {
                *denoise = Some(wanted);
            }
        }
        // …and with AI Defringe's correction, made when the job runs if it isn't yet
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        job.ai_defringe = self.aidefringe_for_render(&p, &job.settings, true)?;
        job.request.space = space;
        job.request.depth = depth;
        // an export shrinks with a sharp filter: a preview's soft one leaves a small export blurred (#2970)
        job.request.downscale = lightcraft_pipeline::Downscale::Sharp;
        job.key ^=
            (space as u64 + 1).wrapping_mul(0xa076_1d64_78bd_642f) ^ (depth as u64 + 1).wrapping_mul(0xe703_7ed1_a0b4_28db) ^ 0x9e37_79b9_7f4a_7c15;
        Ok(job)
    }

    /// The facts of photo `id`'s decoded source, when one is held (not the catalog's guess before a decode).
    pub(crate) fn decoded_source_info(&self, id: PhotoId) -> Option<SourceInfo> {
        let photo = self.catalog.photo(id);
        let profile = photo.and_then(|p| self.media.camera_profile_of(p)).map(|(tag, _)| tag);
        let lens = photo.and_then(|p| super::cache::chosen_lens(p));
        let header = SourceInfo { raw: false, ..SourceInfo::default() };
        Some(self.media.source_facts(id, header, profile.as_deref(), lens.as_deref())).filter(|i| i.raw)
    }

    /// Prefer decoder facts to header-only metadata for pixel-statistics commands.
    pub fn source_info(&self, id: PhotoId) -> SourceInfo {
        self.catalog.photo(id).map_or_else(SourceInfo::default, |p| self.source_info_of(p))
    }

    /// [`Session::source_info`] of photo `photo` as given (its develop settings may not be the catalog's).
    fn source_info_of(&self, photo: &Photo) -> SourceInfo {
        let profile = self.media.camera_profile_of(photo).map(|(tag, _)| tag);
        let lens = super::cache::chosen_lens(photo);
        let facts = self.media.source_facts(photo.id, source_info(photo), profile.as_deref(), lens.as_deref());
        self.media.with_profiles_for(photo, facts)
    }

    /// The source proxy for pixel-statistics commands (auto tone/WB), loading synchronously.
    pub fn source_now(&mut self, id: PhotoId, level: SourceLevel) -> Result<Arc<Rgb32f>, String> {
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let r = self.media.source_ref(&p, level).load_source()?;
        let image = r.image.clone();
        if let Some(info) = &r.info {
            self.learn_as_shot_wb(id, info);
        }
        self.media.insert_source(id, level, r);
        Ok(image)
    }

    /// [`Session::source_now`] for several photos at once, each with the facts its decoder gave
    /// ([`Session::source_info`], read before another photo can push it out of the cache): the
    /// ones not in memory are decoded in parallel, so a selection costs about one decode per core,
    /// not one after another. In the order of `asked`. Callers pass a few at a time (all of them are
    /// held decoded until this returns). Each photo is read as its develop settings (when given)
    /// would have it: the camera profile and the hot-pixel setting a source is decoded with come
    /// from them.
    pub(crate) fn sources_with(
        &mut self,
        asked: &[(PhotoId, Option<Arc<DevelopSettings>>)],
        level: SourceLevel,
    ) -> Vec<(PhotoId, Result<(Arc<Rgb32f>, SourceInfo), String>)> {
        use rayon::prelude::*;
        let reads = self.frame_reads(asked, level);
        let loaded: Vec<Result<super::source::DecodedSource, String>> = reads.par_iter().map(FrameRead::load).collect();
        loaded
            .into_iter()
            .zip(reads)
            .map(|(r, read)| {
                let FrameRead { id, photo, learns, stores, .. } = read;
                let r = r.map(|r| {
                    let image = r.image.clone();
                    if learns && let Some(info) = &r.info {
                        self.learn_as_shot_wb(id, info);
                    }
                    // read before the insert: the cache's budget may evict this very entry, and
                    // the header facts alone lack the decoder's camera colour
                    let facts = match r.info {
                        Some(_) => r.info_or(photo.as_deref().map(|p| self.media.with_profiles_for(p, source_info(p))).unwrap_or_default()),
                        None => photo.as_deref().map(|p| self.source_info_of(p)).unwrap_or_default(),
                    };
                    if stores {
                        self.media.insert_source(id, level, r);
                    }
                    (image, facts)
                });
                (id, r)
            })
            .collect()
    }

    /// How to read each of `asked` at `level`, as [`Session::sources_with`] reads them, without reading any: the
    /// reads can run on another thread ([`FrameRead::load`]) while the session stays in use.
    pub(crate) fn frame_reads(&mut self, asked: &[(PhotoId, Option<Arc<DevelopSettings>>)], level: SourceLevel) -> Vec<FrameRead> {
        // (`learns`: whether the decode is of the photo as it is, so what it reads of the file is the file's: a camera
        // profile the photo doesn't have yet changes the as-shot white a decode reads)
        // (`stores`: whether the decode may take the photo's place in the cache. One made with another camera profile or
        // hot-pixel setting than the photo has would evict the decode that stands in for it, and the next read of the photo
        // as it is would decode again, from a file that may be gone)
        let photos: Vec<(PhotoId, Option<Arc<Photo>>, bool, bool, bool)> = asked
            .iter()
            .map(|(id, develop)| {
                let (mut learns, mut stores, mut profiled) = (true, true, false);
                let photo = self.catalog.photo(*id).map(|p| match develop {
                    Some(d) if !Arc::ptr_eq(&p.develop, d) => {
                        let mut q = (**p).clone();
                        q.develop = d.clone();
                        learns = self.media.camera_profile_of(p).map(|c| c.0) == self.media.camera_profile_of(&q).map(|c| c.0);
                        profiled = !learns && self.media.camera_profile_of(&q).is_some();
                        stores = learns && p.develop.removes_hot_pixels() == q.develop.removes_hot_pixels();
                        Arc::new(q)
                    }
                    _ => p.clone(),
                });
                (*id, photo, learns, stores, profiled)
            })
            .collect();
        // (a smart preview keeps the file's own colour, no camera profile: a read made with another profile than the
        // photo's isn't served from it, whether it stands in for an offline original or an unreadable file)
        photos
            .into_iter()
            .map(|(id, photo, learns, stores, other_profile)| {
                let source = photo.as_ref().map(|p| self.media.source_ref(p, level));
                FrameRead { id, photo, source, learns, stores, other_profile }
            })
            .collect()
    }

    /// Record what a worker's reads found of the photos' files that the catalog doesn't have yet (the as-shot white
    /// balance), as [`Session::sources_with`] does for its own: `(photo, the decoder's facts)` of each read with `learns`.
    pub(crate) fn learn_from_reads(&mut self, learned: &[(PhotoId, SourceInfo)]) {
        for (id, info) in learned {
            self.learn_as_shot_wb(*id, info);
        }
    }
}

/// One photo's read of a source at a level, made ready by [`Session::frame_reads`] to run without the session.
pub(crate) struct FrameRead {
    pub id: PhotoId,
    photo: Option<Arc<Photo>>,
    source: Option<SourceRef>,
    /// The decode is of the photo as it is (see [`Session::frame_reads`]).
    pub learns: bool,
    stores: bool,
    other_profile: bool,
}

impl FrameRead {
    /// Decode the source.
    pub fn load(&self) -> Result<super::source::DecodedSource, String> {
        let mut r = self.source.clone().ok_or_else(|| "no such photo".to_string())?;
        if self.other_profile {
            without_proxy(&mut r)?;
        }
        r.load_source()
    }
}

/// Take away what would serve a read from a smart preview: its file, a decoded source made from one. An error when
/// nothing else is left to read, so the read fails with a reason.
fn without_proxy(r: &mut SourceRef) -> Result<(), String> {
    const WHY: &str = "only a smart preview is available, and it can't show the camera profile asked for";
    match r {
        SourceRef::Smart { .. } => Err(WHY.into()),
        SourceRef::Loaded(d) if d.from_proxy => Err(WHY.into()),
        SourceRef::Fit { from, .. } if from.from_proxy => Err(WHY.into()),
        SourceRef::File { fallback, .. } => {
            *fallback = None;
            Ok(())
        }
        _ => Ok(()),
    }
}
