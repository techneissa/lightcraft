//! The fork's own steps of a render, kept out of official's `render.rs`.

#[path = "draft_from.rs"]
pub(super) mod draft_from;
mod source;
pub use draft_from::{drafts_resampled, linear_stages_made};
pub(in crate::render) use source::{PAN_KEPT_ALPHA_BYTES, SourceCut, rect_contains, sample_stage};

use super::{
    Cx, Entry, FinishParams, FinishParamsInput, GpuStages, Host, Planes, Prep, defringe, denoise, lens_blur, linear, map, nrcj, prepare, profiling,
    resize,
};
use crate::ctx::{Buf, FailKind, Gpu, fail, groups1, groups2};
use lightcraft_pipeline::nrc_joint::JointNoise;
use lightcraft_pipeline::spots_keep::{CpuKept, Kept};
use lightcraft_pipeline::{Plan, RenderRequest, SourceInfo, local};
use lightcraft_raster::Rgb32f;
use lightcraft_raster::resample::Filter;
use std::sync::Arc;

/// Compute passes recorded before a render submits them, however small: wgpu records each pass in two
/// Metal command buffers of its own, and Metal loses the device past 4096 of them not yet done. Hundreds
/// of spots (about 14 small passes each) went past it in one submission and took the app down (issue #82).
pub(crate) const FLUSH_PASSES: usize = 256;

/// Largest radius whose box pass sums each pixel's window directly: its result then depends on that window alone, so
/// a cut of the image with that margin gives the same bits (issue #111). Larger radii slide a running sum over
/// [`box_chunk`] rows (vertical) or pixels (horizontal: `box_h_run`, whose runs start on the row's first pixel, so a cut
/// of whole rows is unaffected), whose rounding a changed value carries down the run.
pub(crate) const BOX_DIRECT_MAX: usize = 7;

/// What a render is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want<'a> {
    /// Pixels in host memory.
    Image,
    /// A texture on the window's device when [`can_display`], else pixels. `fit` optionally shrinks
    /// the finished picture on the device with a Lanczos3 filter (as `Want::ImageFit` does); `curves`
    /// optionally applies a matrix/TRC display profile's per-channel proxy → device tone curves.
    Display { fit: Option<(usize, usize)>, curves: Option<&'a [[u8; 256]; 3]> },
    /// Pixels, and the picture shrunk to fit this size with a Lanczos filter on the device before it is read back (the CPU's
    /// `fit_for_display`, in the same colour space), when the picture is larger and nothing is drawn over it on the CPU.
    ImageFit((usize, usize)),
    /// Only the planes `ask` names, with each mask's Amount applied (`lightcraft_pipeline::mask_planes`): the photo is not
    /// finished, and the planes are not read back when the asker holds them.
    MaskPlanes(&'a lightcraft_pipeline::masks::PlanesAsk),
}

/// Combine spatial-plane dirty tiles with mask-edit dirty tiles (`dirty::masks::diff`) and choose
/// the row cut for `masks_for_cut`.
pub(super) fn dirty_mask_plan<'a>(
    start: Option<&'a crate::dirty::Last>,
    t_planes: Option<crate::dirty::Tiles>,
    visible: &[&lightcraft_develop::Mask],
    plan: &Plan<'_>,
    req: &RenderRequest,
) -> (Option<crate::dirty::Tiles>, crate::masks::Cut, Vec<Option<(&'a lightcraft_develop::Mask, crate::masks::Rows)>>) {
    let mask_diff = start.zip(t_planes.as_ref()).and_then(|(l, _)| crate::dirty::masks::diff(&l.masks, visible, plan));
    let (t_out, patches) = match (t_planes, mask_diff) {
        (Some(mut tp), Some(md)) => {
            tp.union(&md.tiles);
            (Some(tp), md.patches)
        }
        _ => (None, Vec::new()),
    };
    let deep = req.depth != lightcraft_pipeline::OutputDepth::U8;
    let has_decontam = plan.settings.masks.iter().any(lightcraft_pipeline::decontam::applies);
    let mask_cut = match t_out.as_ref().filter(|_| !deep && req.overlay == lightcraft_pipeline::Overlay::None && !has_decontam) {
        Some(tiles) => tiles.row_cut(),
        None => crate::masks::Cut::whole(plan.h),
    };
    (t_out, mask_cut, patches)
}

/// Pack the finish kernel's `tex` binding: the texture plane, then (process V3) the sharpening
/// plane at `SHARP_OFF` (one binding for both keeps the kernel within the storage-buffer count
/// every supported device has); one plane alone is bound as it is.
pub(super) fn pack_tex_buf(cx: &mut Cx<'_>, prep: &Prep, n: usize) -> Option<Arc<Buf>> {
    match (&prep.texture, &prep.sharpen) {
        (Some(t), Some(sh)) => {
            let both = cx.gpu.buffer(2 * n);
            cx.copy_into(t, &both, 0);
            cx.copy_into(sh, &both, n);
            Some(Arc::new(both))
        }
        (Some(b), None) | (None, Some(b)) => Some(b.clone()),
        (None, None) => None,
    }
}

/// Set `MASK_N` and `MASK_Y0` in finish kernel params `p` when `masks` holds only `mask_cut` rows.
pub(super) fn apply_mask_cut(p: &mut [u32], w: usize, h: usize, mask_cut: crate::masks::Cut) {
    if mask_cut == crate::masks::Cut::whole(h) {
        return;
    }
    if let Some(n_at) = crate::params::index("MASK_N") {
        p[n_at] = (w * mask_cut.rows) as u32;
    }
    if let Some(my0_at) = crate::params::index("MASK_Y0") {
        p[my0_at] = mask_cut.y0 as u32;
    }
}

/// A complete dispatch cannot detect missing source rows: out-of-bounds storage reads can return zeros. So the raster
/// is checked before planning, which can itself sample the image on the CPU.
pub(super) fn whole_source(src: &Rgb32f) -> Option<()> {
    if src.width == 0 || src.height == 0 || src.width.checked_mul(src.height) != Some(src.data.len()) {
        fail(FailKind::Limit, format!("invalid {}×{} source with {} pixels", src.width, src.height, src.data.len()));
        return None;
    }
    Some(())
}

/// Whether the frame's largest image binding fits the device: either RGB or, in a render that holds its masks whole
/// (not `banded_masks`), all visible mask alphas followed by the three optional chromaticity channels.
pub(super) fn frame_fits(gpu: &Gpu, plan: &Plan<'_>, req: &RenderRequest, banded_masks: bool) -> bool {
    let count = if banded_masks { 0 } else { plan.settings.masks.iter().filter(|m| m.renders()).count() };
    let chroma = count != 0 && local::plane_sigmas(&plan.settings, plan.px_per_long, plan.detail_scale, req.quality, plan.lr_tone).chroma.is_some();
    let stride = (count + if chroma { 3 } else { 0 }).max(3);
    (plan.w * plan.h) as u64 <= gpu.limit() / 4 / stride as u64
}

/// Whether an export over the device's limit can be finished in bands of rows ([`banded`]).
/// A view with a stage cache (interactive renders) is not banded: banding redoes the whole CPU preparation on every
/// frame, where the CPU fallback reuses the view's cached stages. Exports have no stage cache.
/// (Nor is a render with a decontaminated mask: its edges are looked up by the whole frame's rows.)
pub(super) fn can_band(plan: &Plan<'_>) -> bool {
    !plan.settings.masks.iter().any(lightcraft_pipeline::decontam::applies) && lightcraft_pipeline::check_output_size(plan.w, plan.h).is_ok()
}

/// The image before the retouch step a Portrait slider's ⌥-drag view (`Overlay::RetouchEffect`) retouches again: the
/// one kept on the device, read back. `None` for any other overlay.
pub(super) fn effect_pre(
    cx: &mut Cx<'_>,
    o: lightcraft_pipeline::Overlay,
    kept: Option<&crate::pre_retouch::PreRetouch>,
    plan: &Plan<'_>,
) -> Option<Rgb32f> {
    if !matches!(o, lightcraft_pipeline::Overlay::RetouchEffect { .. }) {
        return None;
    }
    let images = kept.and_then(|p| p.kept.get())?;
    (images.dev.len == plan.w * plan.h * 3).then(|| cx.read_rgb(&images.dev, plan.w, plan.h))
}

/// What a Portrait slider changes (`Overlay::RetouchEffect`): measured on the CPU, from the image before the retouch
/// step the render kept (`pre`; made again from `src` without it). `None` for any other overlay.
pub(super) fn retouch_effect(
    o: lightcraft_pipeline::Overlay,
    src: &Rgb32f,
    pre: Option<&Rgb32f>,
    info: &SourceInfo,
    plan: &Plan<'_>,
) -> Option<lightcraft_raster::Plane> {
    let lightcraft_pipeline::Overlay::RetouchEffect { feature, control, face } = o else { return None };
    lightcraft_pipeline::retouch_effect::effect(src, pre, info, plan, feature, control, face)
}

/// A view's stages and what they kept for this render's size: the entry, and the last render when this one differs
/// from it only in its spots (issue #111).
pub(super) struct ViewAt<'a> {
    pub(super) stages: Option<&'a GpuStages>,
    pub(super) read_stages: Option<&'a GpuStages>,
    pub(super) src: &'a Arc<Rgb32f>,
    pub(super) cached: Option<&'a Entry>,
    pub(super) start: Option<&'a crate::dirty::Last>,
}

/// What the linear stage made (`linear_stage`).
pub(super) struct Linear {
    /// The white-balanced, retouched, denoised image.
    pub(super) lin: Arc<Buf>,
    /// The tiles of it that differ from the one `start` was made from (when it was).
    pub(super) tiles: Option<crate::dirty::Tiles>,
    /// The image after the spots it was made from.
    pub(super) post: std::sync::Weak<Buf>,
    /// The joint colour NR's noise model of the whole frame (`Entry::colour_noise`).
    pub(super) colour_noise: Option<(u64, JointNoise)>,
    /// `Entry::pre_retouch` and `Entry::retouch_boxes`.
    pub(super) pre_retouch: Option<crate::pre_retouch::PreRetouch>,
    pub(super) retouch_boxes: Option<Vec<lightcraft_pipeline::spots_keep::Rect>>,
}

/// [`linear_stage`], or for a draft made from a full render's image at a larger size (`larger`, `draft_from`), that
/// image resampled: no spots kept with it, no noise model, no image before the retouching, and its retouching may have
/// written anywhere.
pub(super) fn linear_or_drafted(
    cx: &mut Cx<'_>,
    (at, larger): (&ViewAt<'_>, Option<&draft_from::Larger>),
    sampled: &Buf,
    info: &SourceInfo,
    plan: &Plan<'_>,
    host: &mut Host,
) -> Linear {
    match larger {
        Some(l) => {
            let lin = draft_from::resample(cx, l, plan);
            Linear { lin, tiles: None, post: std::sync::Weak::new(), colour_noise: None, pre_retouch: None, retouch_boxes: None }
        }
        None => linear_stage(cx, at, sampled, info, plan, host),
    }
}

/// The white-balanced, retouched, denoised image and what goes with it ([`Linear`]).
fn linear_stage(cx: &mut Cx<'_>, at: &ViewAt<'_>, sampled: &Buf, info: &SourceInfo, plan: &Plan<'_>, host: &mut Host) -> Linear {
    let (src, size) = (at.src, (plan.w, plan.h));
    let old_lin = at.cached.and_then(|e| e.lin.clone());
    let old_post = at.cached.map_or_else(std::sync::Weak::new, |e| e.post.clone());
    let mut colour_noise = at
        .cached
        .and_then(|e| e.colour_noise)
        .filter(|(k, _)| *k == plan.noise_key)
        .or_else(|| at.read_stages.and_then(|g| g.noise.get(plan.noise_key)));
    let old_retouch = at.cached.map_or(Some(Vec::new()), |e| e.retouch_boxes.clone());
    if let Some((_, b)) = old_lin.clone().filter(|(k, _)| *k == plan.lin_key) {
        let same = at.start.is_some_and(|l| l.lin_key == plan.lin_key).then(|| crate::dirty::Tiles::none(size));
        let pre_retouch = at.cached.and_then(|e| e.pre_retouch.clone());
        return Linear { lin: b, tiles: same, post: old_post, colour_noise, pre_retouch, retouch_boxes: old_retouch };
    }
    draft_from::note_linear();
    if !lightcraft_pipeline::draft_fast_colour_nr(plan) && colour_noise.is_none() {
        let memo = at.stages.map(|g| &g.noise).or_else(|| at.read_stages.map(|g| &g.noise));
        colour_noise = gpu_colour_noise(cx, sampled, info, plan)
            .or_else(|| lightcraft_pipeline::colour_noise_memo(src, info, plan, memo))
            .map(|n| (plan.noise_key, n));
        if let (Some(g), Some(n)) = (at.stages, colour_noise) {
            g.noise.put(n);
        }
    }
    let kept = at.stages.map(|c| (c.spots.get(src, plan.geo), c.spots_cpu.get(src, plan.geo))).unwrap_or_default();
    let s = &*plan.settings;
    let retouch_alone = lightcraft_pipeline::retouch_step::active(s)
        && !lightcraft_pipeline::lin_needs_cpu_stage(info, s)
        && !s.spots.iter().any(lightcraft_pipeline::spots_learned::is_learned);
    let (pre, post, redone, pre_retouch, retouch_boxes) = if retouch_alone {
        // portrait retouching (fork `fork/perf-portrait-draft.md`): from the image before it, redone where it writes
        let kept_pre = at.cached.and_then(|e| e.pre_retouch.as_ref());
        let r = crate::pre_retouch::linear(cx, sampled, host.sampled.take(), info, plan, kept_pre, (kept.0.as_deref(), kept.1.as_deref()));
        if let (Some(c), Some(drawn)) = (at.stages, r.spots) {
            let device = drawn.0.as_ref().map_or(0, |k| crate::spots_keep::bytes(k));
            c.spots.put(src, plan.geo, drawn.0, device);
            let host = drawn.1.as_ref().map_or(0, |k| k.bytes());
            c.spots_cpu.put(src, plan.geo, drawn.1, host);
        }
        let from = r.from;
        let redone =
            crate::pre_retouch::changed(old_retouch.as_deref(), r.boxes.as_deref()).map(|rects| crate::dirty::Redone { from: from.clone(), rects });
        (r.img, from, redone, Some(r.pre), r.boxes)
    } else {
        let (pre, k, redone) = linear(cx, sampled, info, plan, host, (kept.0.as_deref(), kept.1.as_deref()));
        let post = k.0.as_ref().map_or_else(std::sync::Weak::new, |k| Arc::downgrade(&k.post));
        if let Some(c) = at.stages {
            let device = k.0.as_ref().map_or(0, |k| crate::spots_keep::bytes(k));
            c.spots.put(src, plan.geo, k.0, device);
            let host = k.1.as_ref().map_or(0, |k| k.bytes());
            c.spots_cpu.put(src, plan.geo, k.1, host);
        }
        // (no retouching drew on it, or the CPU stage did without saying where)
        let boxes = (!lightcraft_pipeline::retouch_step::active(s)).then(Vec::new);
        (pre, post, redone, None, boxes)
    };
    let noise = colour_noise.as_ref().map(|c| &c.1);
    // only the boxes the spots rewrote, when the kept linear image was made from the image they started from
    // and no mask/CPU-linear stage prevents incremental linear updates
    let dirty = match (at.start, &redone, &old_lin) {
        (Some(l), Some(r), Some((k, old)))
            if *k == l.lin_key && std::sync::Weak::ptr_eq(&r.from, &old_post) && crate::dirty::eligible_linear(info, plan) =>
        {
            crate::dirty::linear(cx, &pre, old, plan, &crate::dirty::Tiles::of(size, &r.rects), noise)
        }
        _ => None,
    };
    let (lin, tiles) = match dirty {
        Some((b, tiles)) => (Arc::new(b), Some(tiles)),
        None => {
            let t = profiling().then(std::time::Instant::now);
            let b = denoise(cx, pre, plan, noise);
            let b = lens_blur(cx, b, plan);
            if let Some(t) = t {
                cx.sync();
                eprintln!("    gpu denoise: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            }
            (Arc::new(b), None)
        }
    };
    Linear { lin, tiles, post, colour_noise, pre_retouch, retouch_boxes }
}

/// The planes of `lin` (with its tiles that changed from `start`'s, only there) and the output tiles that change from
/// `start`'s output (`None`: all of them, or no `start`).
pub(super) fn planes_stage(
    cx: &mut Cx<'_>,
    at: &ViewAt<'_>,
    (lin, t_lin): (&Arc<Buf>, Option<&crate::dirty::Tiles>),
    plan: &Plan<'_>,
    req: &RenderRequest,
) -> (Planes, Prep, Option<crate::dirty::Tiles>) {
    let old = at.cached.map(|e| e.planes.clone());
    let dirty = match (t_lin, &old, at.start) {
        (Some(tiles), Some(p), Some(l)) if p.key == l.lin_key && p.key != plan.lin_key => crate::dirty::planes(cx, lin, plan, req, p, tiles),
        _ => None,
    };
    let (planes, mut prep, mut t_out) = match dirty {
        Some((planes, prep, tiles)) => (planes, prep, Some(tiles)),
        None => {
            let mut planes = match old {
                Some(p) if p.key == plan.lin_key => p,
                _ => Planes { key: plan.lin_key, ..Default::default() },
            };
            let prep = prepare(cx, lin, plan, req, &mut planes);
            // (the same linear image gives the same planes)
            (planes, prep, t_lin.filter(|tiles| tiles.count() == 0).cloned())
        }
    };
    // a window dehazes with the whole frame's airlight
    if let Some(a) = plan.fixed_air {
        prep.air = a;
    }
    // an airlight that moved changes every pixel
    if let (Some(l), Some(tiles)) = (at.start, &mut t_out)
        && l.air != prep.air.to_bits()
    {
        *tiles = crate::dirty::Tiles::all((plan.w, plan.h));
    }
    (planes, prep, t_out)
}

static DEVICE_FITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many display fits the device has made in this process (a test says a job's fit was made there, not on the CPU).
pub fn device_fits() -> u64 {
    DEVICE_FITS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The finished picture `out` (`w × h` packed RGBA8) shrunk to fit `max` with a Lanczos3 filter, as `fit_for_display` does on the
/// CPU: the 8-bit values filtered as floats with the same taps (`resample::weights`), rounded and clamped. `None` when the
/// picture already fits, or the device cannot hold the floats (the buffers are three floats a pixel, the first pass as wide as
/// the result and as tall as the picture).
pub(super) fn fit_on_device(cx: &mut Cx<'_>, out: &Buf, (w, h): (usize, usize), (max_w, max_h): (usize, usize)) -> Option<(Buf, (usize, usize))> {
    let (fw, fh) = lightcraft_raster::resample::fit_size(w, h, max_w.max(1), max_h.max(1));
    if (fw, fh) == (w, h) || fw > w || fh > h {
        return None;
    }
    let floats = |px: usize| px.checked_mul(3).filter(|words| cx.gpu.fits(*words));
    floats(w * h)?;
    floats(fw * h)?;
    floats(fw * fh)?;
    DEVICE_FITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let f = cx.gpu.buffer(w * h * 3);
    cx.run("unpack_rgb8", &[(w * h) as u32], &[Some(out), Some(&f), None], groups1(w * h));
    let small = resize(cx, &f, (w, h), (fw, fh), 3, Filter::Lanczos3);
    let packed = cx.gpu.buffer(fw * fh);
    cx.run("pack_rgb8", &[(fw * fh) as u32], &[None, Some(&small), Some(&packed)], groups1(fw * fh));
    Some((packed, (fw, fh)))
}

/// The per-pixel stage's parameters for `plan` (`air`: the airlight of its dark channel, before exposure).
pub(super) fn finish_params(plan: &Plan<'_>, info: &SourceInfo, req: &RenderRequest, air: f32) -> FinishParams {
    let mut fp = FinishParams::new(FinishParamsInput {
        settings: &plan.settings,
        frame: &plan.frame,
        info,
        image_size: (plan.w, plan.h),
        px_per_long: plan.px_per_long,
        air_pre: air,
        hs_range: plan.hs_range,
        space: req.space,
        draft: req.quality == lightcraft_pipeline::Quality::Draft,
        profile_look_applied: plan.profile_look_applied,
    });
    // soft proofing as the CPU's `finish` sets it up (an output-device table never gets here: see `render`)
    fp.proof = req.proof.map(|pr| pr.params(req.space));
    // a float render is `finish_deep`: its samples are the output space's, whatever the display
    if let Some(d) = req.display.as_ref().filter(|_| req.depth == lightcraft_pipeline::OutputDepth::U8) {
        fp.for_display(d, req.proof);
    }
    fp
}

/// Fail the render over to the CPU: its buffers are larger than the device takes.
pub(super) fn over_limit<T>(gpu: &Gpu, plan: &Plan<'_>) -> Option<T> {
    fail(FailKind::Limit, format!("{}×{} render exceeds the device's {} MiB storage-buffer limit", plan.w, plan.h, gpu.limit() >> 20));
    None
}

/// What a view keeps of its last render's spots, on the device and on the host.
pub(crate) type KeptSpots = (Option<Arc<Kept<Buf, Buf>>>, Option<Arc<CpuKept>>);

/// Whether a spot of the plan has no GPU kernel (LaMa, Content-Aware, a shaped spot: `spots::drawn_on_cpu`), so the
/// spots are drawn on the CPU. (A window that pastes its finished spots draws none, so it stays on the device: issue
/// #176.)
pub(crate) fn cpu_spots(plan: &Plan<'_>) -> bool {
    plan.spots_at.paste.is_none() && plan.settings.spots.iter().any(lightcraft_pipeline::spots::drawn_on_cpu)
}

/// The scene-linear stage before the retouch step on the device: white balance, defringe, the spots (each drawn
/// again only where an edit reaches it when `kept`, the view's last ones, allows) and red eye; with what to keep of the
/// spots and what they redrew. Spots with no GPU kernel (`spots::drawn_on_cpu`) are not drawn here.
pub(crate) fn linear_on_device(
    cx: &mut Cx<'_>,
    sampled: &Buf,
    info: &SourceInfo,
    plan: &Plan<'_>,
    kept: Option<&Kept<Buf, Buf>>,
) -> (Buf, Option<Arc<Kept<Buf, Buf>>>, Option<crate::dirty::Redone>) {
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let s = &*plan.settings;
    // `lin_cpu`'s order: spots, white balance, defringe, red eye (issue #184); or in the old order, white balance,
    // defringe, spots, red eye
    let balanced = |cx: &mut Cx<'_>, img: &Buf| {
        let m = local::wb_matrix_for(info, s);
        let out = cx.gpu.buffer(n * 3);
        cx.white_balance(n, m, plan.signed_nr, img, &out);
        defringe(cx, out, plan)
    };
    let (out, keep, redone) = if plan.spots_after_wb {
        crate::spots_keep::spots(cx, info, plan, kept, |cx| balanced(cx, sampled))
    } else {
        let (spotted, k, r) = crate::spots_keep::spots(cx, info, plan, kept, |cx| cx.copy(sampled));
        // (what the spots rewrote changes after the white balance where they wrote, and defringe's radius around it)
        let reach = lightcraft_pipeline::optics::defringe_params(s, plan.px_per_long / lightcraft_pipeline::optics::DEFRINGE_REF_LONG)
            .map_or(0, |d| d.radius.saturating_add(1));
        let redone = r.map(|mut r| {
            for b in &mut r.rects {
                *b = [b[0].saturating_sub(reach), b[1].saturating_sub(reach), b[2].saturating_add(reach).min(w), b[3].saturating_add(reach).min(h)];
            }
            r
        });
        (balanced(cx, &spotted), k, redone)
    };
    let img = if plan.eyes.is_empty() {
        out
    } else {
        let mut p = vec![w as u32, plan.eyes.len() as u32];
        p.extend(plan.eyes.iter().flat_map(|e| e.words()).map(f32::to_bits));
        let eyed = cx.gpu.buffer(n * 3);
        map(cx, "redeye_k", n, &p, [Some(&out), None, None], &eyed);
        eyed
    };
    (img, keep, redone)
}

/// Record the histogram kernel into `bins` (zeroed, at least `4 * Histogram::BINS + 1` words).
/// When `display` is `Some`, each sampled pixel (sRGB-curve encoded in `display`'s primaries) is
/// converted into sRGB before binning so the histogram stays sRGB.
pub(super) fn record_histogram(
    cx: &mut Cx<'_>,
    out: &Buf,
    w: usize,
    region: (usize, usize, usize, usize),
    display: Option<&lightcraft_pipeline::DisplaySpace>,
    bins: &Buf,
) {
    let (x0, y0, rw, rh) = region;
    let step = (((rw * rh) as f64 / 1_000_000.0).sqrt().ceil() as usize).max(1);
    let (nx, ny) = (rw.div_ceil(step), rh.div_ceil(step));
    let mut p = vec![w as u32, x0 as u32, y0 as u32, nx as u32, ny as u32, step as u32, display.is_some() as u32];
    if let Some(d) = display {
        let srgb = lightcraft_pipeline::OutputSpace::Srgb.from_working();
        for row in 0..3 {
            for col in 0..3 {
                let v: f32 = (0..3).map(|k| srgb[row][k] * d.to_working[k][col]).sum();
                p.push(v.to_bits());
            }
        }
    }
    cx.run("histogram", &p, &[Some(out), Some(bins)], groups2(nx, ny, [16, 16]));
}

/// `img`'s `n` pixels clamped to black (`local::clamp_after_nr`).
pub(crate) fn clamp_rgb(cx: &mut Cx<'_>, img: &Buf, n: usize) -> Buf {
    let out = cx.gpu.buffer(n * 3);
    map(cx, "clamp_rgb_k", n, &[], [Some(img), None, None], &out);
    out
}

/// Measure the whole frame's joint colour NR noise model (`lightcraft_pipeline::colour_noise`)
/// directly on the GPU from the already-sampled whole-frame buffer `sampled`, avoiding CPU
/// resampling and white-balancing of the 144 tiles on Temperature / Tint edits. Returns `None`
/// when the render is a window or needs per-tile work on the CPU (local tone, Convert Negative, luminance NR), so the
/// caller falls back to [`lightcraft_pipeline::colour_noise_memo`].
fn gpu_colour_noise(cx: &mut Cx<'_>, sampled: &Buf, info: &SourceInfo, plan: &Plan<'_>) -> Option<JointNoise> {
    use lightcraft_pipeline::nrc_joint;
    let s = &*plan.settings;
    if !local::joint_colour_nr(s) || local::nrc_params(s, plan.detail_scale).is_none() {
        return None;
    }
    let (_, fw, fh) = &plan.full;
    if (plan.w, plan.h) != (*fw, *fh) {
        return None;
    }
    let (lum, _) = local::nr_params(s, plan.detail_scale);
    if lum.is_some() || lightcraft_pipeline::lin_needs_cpu_stage(info, s) {
        return None;
    }
    let windows = nrc_joint::tiles(*fw, *fh);
    if windows.len() == 1 && !lightcraft_pipeline::retouch_step::touches(s, info) {
        return None;
    }
    let total: usize = windows.iter().map(|t| t.w * t.h).sum();
    let stride = nrc_joint::noise_sample_stride(total);
    let per_tile = windows.iter().map(|t| (t.w * t.h).div_ceil(stride)).max().unwrap_or(0);
    let total_slots = windows.len().checked_mul(per_tile)?;
    if total_slots == 0 || !cx.gpu.fits(11usize.checked_mul(total_slots)?) {
        return None;
    }
    lightcraft_pipeline::note_noise_measured();
    let started = profiling().then(std::time::Instant::now);
    let tile_words: Vec<f32> = windows.iter().flat_map(|t| [t.x as u32, t.y as u32, t.w as u32, t.h as u32]).map(f32::from_bits).collect();
    let tiles_buf = cx.gpu.upload(&tile_words);
    let wb = local::wb_matrix_for(info, s);
    let mut p = Vec::with_capacity(15);
    p.extend_from_slice(&[total_slots as u32, per_tile as u32, stride as u32, plan.w as u32, wb.is_some() as u32]);
    if let Some(m) = wb {
        p.extend(m.iter().flatten().map(|v| v.to_bits()));
    } else {
        p.extend([0u32; 9]);
    }
    p.push(u32::from(plan.signed_nr));
    let smp = cx.gpu.buffer(11 * total_slots);
    nrcj(cx, "nrcj_tile_samples", total_slots, &p, sampled, Some(&tiles_buf), &smp);
    let raw: Vec<f32> = cx.read(&smp, 11 * total_slots);
    drop((smp, tiles_buf));
    if crate::ctx::failed() {
        return None;
    }
    let samples: Vec<nrc_joint::NoiseSample> = raw
        .as_chunks::<11>()
        .0
        .iter()
        .filter(|s| s[0] == 1.0 && s.iter().all(|v| v.is_finite()))
        .map(|s| (s[1], [[s[2], s[3], s[4]], [s[5], s[6], s[7]], [s[8], s[9], s[10]]]))
        .collect();
    let noise = if samples.is_empty() { nrc_joint::noise_of_tiles(&[]) } else { nrc_joint::noise_from_samples(samples) };
    if let Some(t) = started {
        eprintln!("  gpu colour noise ({} tiles): {:.1} ms", windows.len(), t.elapsed().as_secs_f64() * 1e3);
    }
    Some(noise)
}

/// Rows one band of the joint colour NR may have, its halos included, on a `w` × `h` image. `budget`
/// (`NRV2_GPU_BAND_MB` or the free device memory) holds the whole output and one band. Where it is unknown,
/// `share` ([`crate::set_band_budget`]) is for the band alone, and a band has at least four halos of rows: half
/// of it or more is kept, so a small share doesn't make hundreds of bands that mostly repeat their halos.
pub(super) fn band_rows(budget: Option<usize>, share: usize, w: usize, h: usize, halo: usize) -> usize {
    // about 12 values of 4 bytes per band pixel; 3 per output pixel
    let per_row = 48 * w;
    match budget {
        Some(budget) => budget.saturating_sub(12 * w * h) / per_row,
        None => (share / per_row).max(4 * halo),
    }
}

/// Rows (and columns) a pixel of the joint colour NR with the scales `plan` depends on: a wrong value at a band edge
/// (treated as an image border) moves inwards by delta per sweep, two sweeps per scale; at the farthest row it reaches,
/// a scale's weight and path still read up to delta rows further (at most the largest delta); the guide's blur and
/// pilot reach a few rows, the speck brake two more. Hence 2·Σdelta + max delta + 10. The sweeps go across as they go
/// down, so a cut of the image with this margin on every side gives the whole image's result inside it (issue #111).
pub(crate) fn joint_halo(plan: &[(usize, f32)]) -> usize {
    plan.iter().map(|d| 2 * d.0).sum::<usize>() + plan.last().map_or(0, |d| d.0) + 10
}

/// Parameters for filtering one horizontal band of the joint colour NR ([`joint_band`]).
pub(crate) struct JointBand<'a> {
    pub(crate) img: &'a Buf,
    pub(crate) w: usize,
    pub(crate) b0: usize,
    pub(crate) bh: usize,
    pub(crate) noise: &'a lightcraft_pipeline::nrc_joint::JointNoise,
    pub(crate) brake: lightcraft_pipeline::nrc_joint::SpeckBrake,
    pub(crate) plan: &'a [(usize, f32)],
}

impl GpuStages {
    /// Keep `last` with the entry of `src` at `geo`.
    pub(super) fn set_last(&self, src: &Arc<Rgb32f>, geo: u64, last: crate::dirty::Last) {
        if let Some(e) = self.lock().iter_mut().find(|e| e.geo == geo && std::ptr::eq(e.src.as_ptr(), Arc::as_ptr(src))) {
            e.last = Some(last);
        }
    }

    /// Drop any kept zoom-window entry (and, if no whole-frame entry shares this store, any
    /// mask/brush/decontam/spot caches from earlier windows) before a pan allocates a new window's
    /// buffers, so peak memory stays one window instead of holding old and new windows together.
    pub(super) fn drop_windowed(&self, keep_geo: u64) {
        let whole_frame = {
            let mut v = self.lock();
            v.retain(|e| !e.windowed);
            !v.is_empty()
        };
        if !whole_frame {
            self.alphas.trim_other_geo(keep_geo, PAN_KEPT_ALPHA_BYTES);
            self.decontam.clear();
            self.spots.clear();
            self.spots_cpu.clear();
        }
        *self.host.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// [`Self::bytes`] by part.
    pub fn parts(&self) -> crate::StageParts {
        let mut seen: Vec<*const Buf> = Vec::new();
        let mut parts = crate::StageParts::default();
        let mut add = |to: &mut usize, b: &Arc<Buf>| {
            let p = Arc::as_ptr(b);
            if !seen.contains(&p) {
                seen.push(p);
                *to += b.len * 4;
            }
        };
        for e in self.lock().iter() {
            let to = &mut parts.images;
            add(to, &e.sampled);
            if let Some((_, b)) = &e.lin {
                add(to, b);
            }
            if let Some(l) = &e.last {
                add(to, &l.out);
            }
            if let Some(p) = e.pre_retouch.as_ref().and_then(|p| p.kept.peek()) {
                add(to, &p.dev);
            }
            let p = &e.planes;
            p.log_l.iter().for_each(|b| add(&mut parts.planes, b));
            p.base.iter().for_each(|(_, b)| add(&mut parts.planes, b));
            p.clarity.iter().for_each(|(_, b)| add(&mut parts.planes, b));
            p.texture.iter().for_each(|(_, b)| add(&mut parts.planes, b));
            p.sharpen.iter().for_each(|(_, b)| add(&mut parts.planes, b));
            p.dark.iter().for_each(|(_, b, _)| add(&mut parts.planes, b));
            p.chroma.iter().for_each(|(_, b)| add(&mut parts.planes, b));
        }
        if let Some((_, b)) = &*self.source.lock().unwrap_or_else(|e| e.into_inner()) {
            add(&mut parts.source, b);
        }
        self.alphas.each(|part, b| {
            let to = match part {
                crate::masks::AlphaPart::Current => &mut parts.alphas,
                crate::masks::AlphaPart::Other => &mut parts.other_alphas,
                crate::masks::AlphaPart::Brush => &mut parts.brushes,
            };
            add(to, b)
        });
        self.decontam.each(|b| add(&mut parts.other, b));
        // (each spot's patches are its own)
        parts.other += self.spots.bytes();
        parts.host =
            self.host.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |k| k.bytes) + self.alphas.host_bytes() + self.noise.bytes();
        parts
    }

    /// The kept mask alphas (tests).
    #[cfg(test)]
    pub(crate) fn alphas(&self) -> &crate::masks::AlphaStore {
        &self.alphas
    }
}

impl<'a> Cx<'a> {
    /// The most compute passes one submission of this render held.
    #[cfg(test)]
    pub fn most_passes(&self) -> usize {
        self.most_passes.max(self.passes)
    }

    /// Forget what was recorded since the last submit (it was just submitted).
    pub(super) fn submitted(&mut self) {
        self.pending = 0;
        self.most_passes = self.most_passes.max(self.passes);
        self.passes = 0;
    }

    /// `None` (and the render failed) when a counted workgroup did not run: for a result the finish kernel does not
    /// check, such as mask planes. One value is read back, and nothing when nothing was counted.
    pub(super) fn grid_ran(&mut self) -> Option<()> {
        let Some(completed) = self.completed.take() else { return Some(()) };
        let ran = self.read::<u32>(&completed, 1).first().copied().unwrap_or(0);
        self.completed = Some(completed);
        if crate::ctx::failed() {
            return None;
        }
        if ran != self.grid_groups {
            fail(FailKind::Incomplete, format!("the GPU returned an incomplete image ({ran} of {} resampling workgroups ran)", self.grid_groups));
            return None;
        }
        Some(())
    }

    /// Fault injection ([`crate::Fault::Validation`]): a dispatch the device rejects (too many workgroups), past the
    /// check in [`Self::run`].
    pub(super) fn rejected_dispatch(&mut self, src: &Buf, dst: &Buf) {
        let gpu = self.gpu;
        let enc = self.enc.get_or_insert_with(|| gpu.encoder());
        let groups = [gpu.device.limits().max_compute_workgroups_per_dimension + 1, 1, 1];
        gpu.run(enc, "box_h", &[0; 6], &[Some(src), Some(dst)], groups, None);
    }

    /// Zero `len` values of `b` from `offset` (32-bit words; recorded).
    pub fn clear_range(&mut self, b: &Buf, offset: usize, len: usize) {
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.clear_buffer(b.raw(), (offset * 4) as u64, Some((len * 4) as u64));
    }

    /// Copy `len` values of `src` from `from` into `dst` at `to` (all in 32-bit words; recorded).
    pub fn copy_range(&mut self, src: &Buf, from: usize, dst: &Buf, to: usize, len: usize) {
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_buffer(src.raw(), (from * 4) as u64, dst.raw(), (to * 4) as u64, (len * 4) as u64);
    }
}

#[cfg(test)]
mod tests;
// (`fork/retouch-reshape.md`)
#[cfg(test)]
#[path = "tests_reshape.rs"]
mod tests_reshape;
