//! The fork's own modules and code of this crate, kept out of official's `lib.rs`: a new module of the fork goes here,
//! and its name in the `use fork::{…}` list there.

#[path = "color_match.rs"]
pub mod color_match;
#[path = "color_swap/mod.rs"]
pub mod color_swap;
#[path = "decontam/mod.rs"]
pub mod decontam;
#[path = "find/mod.rs"]
pub mod find;
#[path = "keep_color/mod.rs"]
pub mod keep_color;
// fork: `fork/perf-portrait-draft.md`
#[path = "kept_budget.rs"]
pub mod kept_budget;
#[path = "learned_fill.rs"]
pub mod learned_fill;
#[path = "learned_resample.rs"]
pub(crate) mod learned_resample;
#[path = "official_stages.rs"]
pub mod official_stages;
#[path = "recolor/mod.rs"]
pub mod recolor;
/// Fork (issue #288, `fork/relight.md`): Relight's light in the render.
#[path = "relight.rs"]
pub mod relight;
#[path = "relight_drawn.rs"]
pub(crate) mod relight_drawn;
#[path = "relight_sky.rs"]
pub mod relight_sky;
#[path = "reshape_step.rs"]
pub mod reshape_step;
#[path = "residual_look.rs"]
pub mod residual_look;
#[path = "retouch_effect.rs"]
pub mod retouch_effect;
#[path = "retouch_step.rs"]
pub mod retouch_step;
#[path = "spot_area.rs"]
pub mod spot_area;
#[path = "spot_lasso.rs"]
pub mod spot_lasso;
#[path = "spots_keep.rs"]
pub mod spots_keep;
#[path = "spots_learned.rs"]
pub mod spots_learned;
#[path = "spots_scale.rs"]
pub mod spots_scale;

use super::{
    PixelWindow, Plan, Prepared, RenderRequest, SourceInfo, Src, StageCache, color_range_space, geometry, hash_of, lens_blur, local, masks, negative,
    nrc_joint, redeye, render_impl, spots,
};
use lightcraft_develop::DevelopSettings;
use lightcraft_raster::Rgb32f;
use std::borrow::Cow;
use std::sync::{Arc, Mutex};

/// Why a photo set to macOS Colour renders as Camera Matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacosUnavailable {
    /// Not a Mac, macOS older than 12, or its raw decoder lacks a setting the recipe needs.
    System,
    /// macOS does not list the camera, or LightCraft has no verified type for its raw format.
    Camera,
    /// macOS reads the raw at a size more than 2 % away from LightCraft's.
    Size,
    /// macOS could not read the raw.
    Unreadable,
    /// AI Denoise is on and the photo's colours could not be carried over to macOS's (too little colour variety, or
    /// the fit did not reproduce macOS's picture): both the plain and the denoised picture use Camera Matching. The
    /// Edit panel's line: "AI Denoise uses Camera Matching colours on this photo".
    Transfer,
}

/// Why a photo cannot use its local camera profile, and so renders as Camera Matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalUnavailable {
    /// No file of that name in the folder (the folder is empty, on another computer, or the file was renamed).
    Missing,
    /// The file is not a usable profile.
    Invalid,
    /// The file is a profile for another camera.
    OtherCamera,
}

/// The permanent note under the Profile picker for a local profile the photo cannot use (the setting stays as it is).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColourNote {
    pub why: LocalUnavailable,
    /// The profile's id (its file name without `.json`), as the photo stores it.
    pub profile: String,
}

/// The keys of a render's linear stage ([`Plan::lin_key`], [`Plan::edge_lin_key`], [`Plan::pre_nr_key`],
/// [`Plan::pre_retouch_key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinKeys {
    pub lin: u64,
    pub edge_lin: u64,
    pub pre_nr: u64,
    pub pre_retouch: u64,
}

impl LinKeys {
    /// The keys of an image made from this one's for a draft alone (issue #372: resampled from another size), never
    /// taken by a full render.
    pub fn for_draft(self) -> LinKeys {
        let k = |v: u64| hash_of(("draft from another size", v));
        LinKeys { lin: k(self.lin), edge_lin: k(self.edge_lin), pre_nr: k(self.pre_nr), pre_retouch: k(self.pre_retouch) }
    }
}

impl Plan<'_> {
    /// Render with the linear stage `k` names (a draft taking a full render's image, or one made for drafts).
    pub fn use_keys(&mut self, k: LinKeys) {
        (self.lin_key, self.edge_lin_key, self.pre_nr_key, self.pre_retouch_key) = (k.lin, k.edge_lin, k.pre_nr, k.pre_retouch);
    }

    /// Keys for mask alpha caching ([`masks::AlphaKeys`]).
    pub fn alpha_keys(&self) -> masks::AlphaKeys {
        masks::AlphaKeys { geo: self.geo, image: self.lin_key, depth: self.depth.as_ref().map_or(0, |d| d.key) }
    }
}

/// The original's long edge in pixels (an original reported smaller than the source is the source).
pub(crate) fn native_long(info: &SourceInfo, src_long: usize) -> usize {
    info.native_long.unwrap_or(0).max(src_long).max(1)
}

/// `work` (a window of the `full_w × full_h` output of `frame`) grown by what the lens blur, joint colour noise
/// reduction, edge decontamination and portrait retouching read around it.
pub(super) fn window_halos(
    s: &DevelopSettings,
    info: &SourceInfo,
    frame: &geometry::Frame,
    (full_w, full_h): (usize, usize),
    detail_scale: f32,
    px_per_long: f64,
    work: PixelWindow,
) -> PixelWindow {
    // the lens blur reads around the window at every depth (after the spots' growth, before the halos below)
    let mut work = lens_blur::window_for_reads(s, masks::max_masks(frame, full_w, full_h), full_w, full_h, px_per_long, work);
    if local::joint_colour_nr(s)
        && let Some(params) = local::nrc_params(s, detail_scale)
    {
        // The joint diffusion reads a chain of neighbours across its scales. Keep
        // those reads outside the requested zoom window, just as spot reads are, at every depth.
        let halo = params.passes.last().map_or(0, |p| (6.0 * p.sigma).ceil() as usize).saturating_add(4);
        let x = work.x.saturating_sub(halo);
        let y = work.y.saturating_sub(halo);
        let right = work.x.saturating_add(work.w).saturating_add(halo).min(full_w);
        let bottom = work.y.saturating_add(work.h).saturating_add(halo).min(full_h);
        work = PixelWindow { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) }.clamped(full_w, full_h);
    }
    if s.masks.iter().any(decontam::applies) {
        // (fork, `fork/decontaminate.md`: a decontaminated edge's colours are read from windows around it)
        let halo = decontam::reach(px_per_long);
        let x = work.x.saturating_sub(halo);
        let y = work.y.saturating_sub(halo);
        let right = work.x.saturating_add(work.w).saturating_add(halo).min(full_w);
        let bottom = work.y.saturating_add(work.h).saturating_add(halo).min(full_h);
        work = PixelWindow { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) }.clamped(full_w, full_h);
    }
    // (fork, `fork/retouch-eyes.md`: portrait retouching reads around a face; the window holds all of it)
    retouch_step::window_for_reads(s, info, frame, full_w, full_h, work)
}

thread_local! {
    static NOISE_MEASURED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Noise models [`colour_noise`] measured on this thread so far (a test counts them).
pub fn noise_measured() -> usize {
    NOISE_MEASURED.with(std::cell::Cell::get)
}

/// Record that a colour noise model was measured on this thread (for GPU-accelerated measurement).
pub fn note_noise_measured() {
    NOISE_MEASURED.with(|c| c.set(c.get().wrapping_add(1)));
}

/// The last noise model ([`colour_noise`]) a view measured, by [`Plan::noise_key`]: the key holds nothing of the window,
/// so every window and pan of a frame takes it (issue #176: each new window measured it again). Also holds the
/// pre-white-balance sampled tiles of the last frame so Temperature / Tint edits reuse them without resampling.
#[derive(Debug, Default)]
pub struct NoiseMemo {
    pub(super) model: Mutex<Option<(u64, nrc_joint::JointNoise)>>,
    pub(super) tiles: Mutex<Option<(u64, Arc<Vec<Rgb32f>>)>>,
}

impl NoiseMemo {
    /// The model kept under `key`.
    pub fn get(&self, key: u64) -> Option<(u64, nrc_joint::JointNoise)> {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).filter(|(k, _)| *k == key)
    }

    /// Keep `model` (with its key).
    pub fn put(&self, model: (u64, nrc_joint::JointNoise)) {
        *self.model.lock().unwrap_or_else(|e| e.into_inner()) = Some(model);
    }

    /// The pre-WB sampled tiles kept under `key`.
    pub fn get_tiles(&self, key: u64) -> Option<Arc<Vec<Rgb32f>>> {
        self.tiles.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(k, _)| *k == key).map(|(_, t)| t.clone())
    }

    /// Keep pre-WB sampled `tiles` (with their geometry key).
    pub fn put_tiles(&self, key: u64, tiles: Arc<Vec<Rgb32f>>) {
        *self.tiles.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, tiles));
    }

    /// Forget both the model and the kept tiles.
    pub fn clear(&self) {
        *self.model.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.tiles.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Host bytes held by the cached pre-white-balance sampled tiles.
    pub fn bytes(&self) -> usize {
        self.tiles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |(_, tiles)| tiles.iter().map(|t| t.data.len() * std::mem::size_of::<[f32; 3]>()).sum())
    }
}

/// Whether `plan` approximates joint colour NR with the faster chroma-Gaussian blur during an
/// interactive drag (`Quality::Draft`). Full renders always run the exact joint colour NR.
pub fn draft_fast_colour_nr(plan: &Plan<'_>) -> bool {
    plan.draft && local::joint_colour_nr(&plan.settings) && local::nr_params(&plan.settings, plan.detail_scale).1.is_some()
}

/// Evaluate white balance + YUV + high-pass noise residuals directly on the strided sample pixels
/// of `tiles` (bit-identical to `local::white_balance` + `nrc_joint::noise_of_tiles`, without
/// cloning or transforming the ~95 % of pixels the stride skips). `signed`: keep the negative half of the noise
/// ([`Plan::signed_nr`], `local::white_balance_for_nr`).
pub(super) fn noise_from_wb_tiles(tiles: &[Rgb32f], wb: Option<[[f32; 3]; 3]>, signed: bool) -> nrc_joint::JointNoise {
    let total: usize = tiles.iter().map(Rgb32f::len).sum();
    let stride = nrc_joint::noise_sample_stride(total);
    let yuv_at = |tile: &Rgb32f, idx: usize| -> [f32; 3] {
        let Some(&p) = tile.data.get(idx) else { return [0.0; 3] };
        let c = match &wb {
            Some(m) => [
                m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
                m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
                m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
            ],
            None => p,
        };
        let c = if signed { c } else { c.map(|v| v.max(0.0)) };
        let y = lightcraft_color::luminance_2020(c);
        [y, c[0] - y, c[2] - y]
    };
    let sample_tile = |tile: &Rgb32f| -> Vec<nrc_joint::NoiseSample> {
        let mut out = Vec::new();
        if tile.width < 3 || tile.height < 3 {
            return out;
        }
        let w = tile.width;
        let h = tile.height;
        out.reserve(tile.len().div_ceil(stride));
        for index in (0..tile.len()).step_by(stride) {
            let (x, y) = (index % w, index / w);
            if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
                continue;
            }
            let c = yuv_at(tile, index);
            let mut residual = [[0.0f32; 3]; 3];
            let mut brightness = 0.0;
            let mut valid = true;
            for (scale, delta) in [1usize, 2, 4].into_iter().enumerate() {
                let d = delta.min(x).min(y).min(w - x - 1).min(h - y - 1);
                let ns = [yuv_at(tile, index - d), yuv_at(tile, index + d), yuv_at(tile, index - d * w), yuv_at(tile, index + d * w)];
                let mut m = [0.0f32; 3];
                for p in ns {
                    for i in 0..3 {
                        m[i] += 0.25 * p[i];
                    }
                }
                for i in 0..3 {
                    let diff = c[i] - m[i];
                    residual[scale][i] = diff * diff;
                }
                brightness += m[0] / 3.0;
                valid &= c.iter().chain(m.iter()).all(|v| v.is_finite());
            }
            if valid {
                out.push((brightness.max(0.0), residual));
            }
        }
        out
    };
    use rayon::prelude::*;
    let per_tile: Vec<Vec<nrc_joint::NoiseSample>> = tiles.par_iter().map(sample_tile).collect();
    let count: usize = per_tile.iter().map(Vec::len).sum();
    if count == 0 {
        return nrc_joint::noise_of_tiles(&[]);
    }
    let mut samples = Vec::with_capacity(count);
    for mut chunk in per_tile {
        samples.append(&mut chunk);
    }
    nrc_joint::noise_from_samples(samples)
}

/// [`lin_cpu`] up to the portrait retouching: the white-balanced, defringed image with its spots and red eye (the
/// image keyed by [`Plan::pre_retouch_key`]).
pub fn lin_cpu_pre_retouch(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    retouch_step::note_pre_retouch_run();
    let s = &*p.settings;
    if p.spots_at.paste.is_some() {
        // (a window whose spots are kept pastes them, issue #176)
        spots_keep::lin_cpu_pre_retouch(img, info, p, None);
        return;
    }
    if !p.spots_after_wb {
        // (which turns a negative into the positive first)
        spots_on_source(img, info, p);
        // (before the white balance: the gain's input is the as-shot development, as in the file)
        spots_keep::before_classic(img, info, p);
    } else {
        negative::apply_in(img, s, Some(&p.frame));
        let done = learned_spots(img, info, p);
        spots_keep::before_classic(img, info, p);
        spots::apply_except(img, &s.spots, &done, &p.frame, p.px_per_long, spots::HealMethod::of(s), p.black);
    }
    redeye::apply(img, &p.eyes);
}

/// The LaMa spots on the resampled source, before the white balance (the learned fill then depends on the picture
/// alone); which of them drew.
fn learned_spots(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Vec<bool> {
    let s = &*p.settings;
    let learned = learned_fill::current().filter(|_| s.spots.iter().any(spots_learned::is_learned));
    learned
        .map(|l| spots_learned::apply(img, &s.spots, &p.frame, p.px_per_long, native_long(info, p.src_long) as f64, &*l, p.draft))
        .unwrap_or_default()
}

/// Every spot on the resampled source (issue #184's order): the LaMa ones, then the Classic ones on what they left.
/// A negative becomes the positive before them.
pub(crate) fn spots_on_source(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    negative::apply_in(img, &p.settings, Some(&p.frame));
    let done = learned_spots(img, info, p);
    spots::apply_except(img, &p.settings.spots, &done, &p.frame, p.px_per_long, spots::HealMethod::of(&p.settings), p.black);
}

/// The planes `ask` names, as the render for `req` evaluates the masks (each with its Amount applied), without finishing the
/// photo: the masks' own work only, reusing `cache` as [`render_cached`] does. When the asker already holds them
/// ([`masks::PlanesAsk::known`] is the signature) none are made. The planes are the render's size (the window's for a windowed
/// request).
pub fn mask_planes(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    cache: Option<&StageCache>,
    ask: &masks::PlanesAsk,
) -> masks::PlanesOut {
    let mut job = PlanesJob { ask, out: None };
    render_impl(Src::Shared(src), info, s, req, cache, None, Some(&mut job));
    job.out.unwrap_or(masks::PlanesOut { signature: 0, planes: Some(Vec::new()) })
}

/// Fixes the source of each spot of a window that has none (once per spot, kept for every window and scale; a spot that
/// reads no source is never searched: issue #176), from one small render of the whole frame.
pub(super) fn fix_spot_sources(src: &Rgb32f, info: &SourceInfo, settings: &mut Cow<'_, DevelopSettings>) {
    let source = spots_scale::fingerprint(src);
    // (one small render for all of them, made for the first one searched)
    let proxy = std::cell::OnceCell::new();
    let picked: Vec<Option<lightcraft_geom::Point>> = settings
        .spots
        .iter()
        .map(|sp| match sp.source_offset {
            Some(o) => Some(o),
            None if !spots_scale::reads_source(sp) => None,
            None => spots_scale::picked(spots_scale::pick_key(source, settings, info, sp), || {
                proxy.get_or_init(|| spots::SourceProxy::new(src, info, settings)).as_ref()?.pick(sp, None)
            }),
        })
        .collect();
    for (sp, o) in settings.to_mut().spots.iter_mut().zip(picked) {
        sp.source_offset = o;
    }
}

/// The image before the retouch step a view keeps, and its key.
type PreRetouch = (u64, kept_budget::Kept<Rgb32f>);

/// The white-balanced image with its spots, before the retouch step: the one the view kept, or made from `sampled`;
/// with what the view keeps of it, and a copy for a Portrait slider's ⌥-drag map (`wants_map`).
pub(super) fn linear_before_retouch(
    (shared, sampled): (Option<(&Arc<Rgb32f>, &StageCache)>, &Arc<Rgb32f>),
    kept_pre_retouch: Option<(u64, kept_budget::Kept<Rgb32f>, Arc<Rgb32f>)>,
    info: &SourceInfo,
    plan: &Plan<'_>,
    wants_map: bool,
) -> (Rgb32f, Option<PreRetouch>, Option<Arc<Rgb32f>>) {
    let geo = plan.geo;
    let img = match (shared, &kept_pre_retouch) {
        (Some(_), Some((_, _, pre))) => (**pre).clone(),
        (Some((a, c)), None) => {
            let mut img = (**sampled).clone();
            let kept = spots_keep::lin_cpu_pre_retouch(&mut img, info, plan, c.spots.get(a, geo).as_deref());
            let bytes = kept.as_ref().map_or(0, |k| k.bytes());
            c.spots.put(a, geo, kept, bytes);
            img
        }
        // Without a cache the resampled buffer is ours: work on it in place.
        (None, _) => {
            let mut img = Arc::unwrap_or_clone(sampled.clone());
            lin_cpu_pre_retouch(&mut img, info, plan);
            img
        }
    };
    let mut pre_retouch = None;
    if shared.is_some() && retouch_step::active(&plan.settings) {
        pre_retouch = Some(match kept_pre_retouch {
            Some((k, kept, _)) => (k, kept),
            None => {
                let bytes = img.data.len() * std::mem::size_of::<[f32; 3]>();
                (plan.pre_retouch_key, kept_budget::Kept::new(Arc::new(img.clone()), &[(&kept_budget::HOST, bytes)]))
            }
        });
    }
    let map_pre = wants_map.then(|| Arc::new(img.clone()));
    (img, pre_retouch, map_pre)
}

/// A request for mask planes handed to [`render_impl`], and its answer.
pub(super) struct PlanesJob<'a> {
    pub(super) ask: &'a masks::PlanesAsk,
    pub(super) out: Option<masks::PlanesOut>,
}

/// [`prepare_cpu`]'s result.
pub(super) struct PreparedCpu {
    pub(super) prep: Prepared,
    /// The image before the retouch step, for a Portrait slider's ⌥-drag map (`retouch_effect`).
    pub(super) overlay_pre: Option<Arc<Rgb32f>>,
}

/// The colours of the pixels `x0..x1 × y0..y1` of a `w`-wide plane of `labs`.
pub(super) fn labs_in(labs: &[[f32; 3]], w: usize, (x0, x1): (usize, usize), (y0, y1): (usize, usize)) -> Vec<[f32; 3]> {
    (y0..y1).flat_map(|y| (x0..x1).filter_map(move |x| labs.get(y * w + x).copied())).collect()
}

/// The colours (at most `max`) a colour-range mask would sample from the box between normalized image points `a` and
/// `b` (a drag with the eyedropper): enough to cover the colours in it ([`masks::color_range::representatives`]).
/// `None` when the box misses the image.
pub fn color_range_box(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    (a, b): (lightcraft_geom::Point, lightcraft_geom::Point),
    max: usize,
) -> Option<Vec<[f64; 3]>> {
    let (w, h, labs, at) = color_range_space(src, info, s, req, &[a, b]);
    let (p, q) = (at.first()?, at.get(1)?);
    let span = |u: f64, v: f64, n: usize| -> Option<(usize, usize)> {
        // (a box wholly left of or above the photo, in the margin around it, misses it: not its edge pixels)
        if u.max(v) <= 0.0 {
            return None;
        }
        let (lo, hi) = (u.min(v).floor().max(0.0), u.max(v).ceil().min(n as f64));
        // (at least the pixel under a box thinner than one)
        let hi = if hi <= lo { lo + 1.0 } else { hi };
        (lo.is_finite() && hi.is_finite() && lo < n as f64).then(|| (lo as usize, (hi as usize).min(n)))
    };
    let (xs, ys) = (span(p.x, q.x, w)?, span(p.y, q.y, h)?);
    let reps = masks::color_range::representatives(&labs_in(&labs, w, xs, ys), max);
    (!reps.is_empty()).then_some(reps)
}

impl StageCache {
    /// A cache whose finished spots and LaMa fills are its own, not the store views share (a test counts its work).
    pub fn isolated() -> Self {
        StageCache { spot_finals: Arc::default(), ..Default::default() }
    }

    /// The finished spots and LaMa fills this view uses (`spots_scale`).
    pub fn spot_finals(&self) -> &Arc<spots_scale::FinalsStore> {
        &self.spot_finals
    }

    /// [`Self::keep_source`] for a render whose source was made in steps (each remembered by the picture it was made from,
    /// held weakly): all of them live as long as the view shows the last.
    pub fn keep_sources(&self, sources: Vec<Arc<Rgb32f>>) {
        *self.kept.lock().unwrap_or_else(|e| e.into_inner()) = sources;
    }

    /// The mask cache of the last entry made from `src` (of any frame).
    pub(super) fn latest_masks(&self, src: &Arc<Rgb32f>) -> Option<masks::AlphaCache> {
        self.lock().iter().rev().find(|e| std::ptr::eq(e.src.as_ptr(), Arc::as_ptr(src))).map(|e| e.masks.clone())
    }
}

#[cfg(test)]
#[path = "tests_color_swap_render.rs"]
mod tests_color_swap_render;
#[cfg(test)]
#[path = "tests_decontam.rs"]
mod tests_decontam;
#[cfg(test)]
#[path = "tests_learned_fill.rs"]
pub(crate) mod tests_learned_fill;
#[cfg(test)]
#[path = "tests_macos_wb.rs"]
mod tests_macos_wb;
#[cfg(test)]
#[path = "tests_recolor_render.rs"]
mod tests_recolor_render;
#[cfg(test)]
#[path = "tests_relight.rs"]
mod tests_relight;
#[cfg(test)]
#[path = "tests_relight_presets.rs"]
mod tests_relight_presets;
#[cfg(test)]
#[path = "tests_relight_sky.rs"]
mod tests_relight_sky;
#[cfg(test)]
#[path = "tests_relight_water.rs"]
mod tests_relight_water;
#[cfg(test)]
#[path = "tests_retouch_blemish.rs"]
mod tests_retouch_blemish;
#[cfg(test)]
#[path = "tests_retouch_cache.rs"]
mod tests_retouch_cache;
#[cfg(test)]
#[path = "tests_retouch_glare.rs"]
mod tests_retouch_glare;
#[cfg(test)]
#[path = "tests_retouch_refine.rs"]
mod tests_retouch_refine;
#[cfg(test)]
#[path = "tests_retouch_teeth_lips.rs"]
mod tests_retouch_teeth_lips;
#[cfg(test)]
#[path = "tests_sharpen_mask.rs"]
mod tests_sharpen_mask;
#[cfg(test)]
#[path = "tests_slider_strength.rs"]
mod tests_slider_strength;
#[cfg(test)]
#[path = "tests_spot_hidden.rs"]
mod tests_spot_hidden;
#[cfg(test)]
#[path = "tests_spot_order.rs"]
mod tests_spot_order;
#[cfg(test)]
#[path = "tests_spot_reuse.rs"]
mod tests_spot_reuse;
#[cfg(test)]
#[path = "tests_tone_sliders.rs"]
mod tests_tone_sliders;
