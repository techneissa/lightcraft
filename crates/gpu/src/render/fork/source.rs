//! Which part of the source a render samples and uploads (issue #410), and the sampling stage.

use std::sync::Arc;

use lightcraft_geom::Orientation;
use lightcraft_pipeline::Plan;
use lightcraft_pipeline::geometry::SampleMode;
use lightcraft_raster::Rgb32f;

use crate::ctx::Buf;
use crate::render::{Cx, GpuStages, Host, RETAIN_SOURCE_BYTES, SHARED_SOURCE, orient_map, rgb_words, sample, shared_source};

/// The most bytes of other windows' alphas and brush planes a pan keeps ([`GpuStages::drop_windowed`]): small
/// windows still hit on a pan back, a large one's go before the new window allocates (issue #410). Separate from
/// `KEPT_ALPHA_BYTES`, which also bounds what a Fit drag keeps for its rest render.
pub(in crate::render) const PAN_KEPT_ALPHA_BYTES: usize = 48 << 20;

pub(in crate::render) fn rect_contains(outer: [usize; 4], inner: [usize; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

/// Drop the shared source cut if it does not cover `(src, want)`, returning whether a buffer was
/// released (so the caller can flush `RETIRED` into the pool before uploading the replacement).
fn release_stale_shared_source(src: &Arc<Rgb32f>, want: [usize; 4]) -> bool {
    let mut g = SHARED_SOURCE.lock().unwrap_or_else(|e| e.into_inner());
    let keep = g.as_ref().is_some_and(|(weak, held, _)| weak.upgrade().is_some_and(|s| Arc::ptr_eq(&s, src)) && rect_contains(*held, want));
    if keep || g.is_none() {
        return false;
    }
    *g = None;
    true
}

/// The sub-rectangles of `raw` (`src_w × src_h`), `oriented` (`ow × oh`) and `base` (`bw × bh`)
/// that `sample` reads for an output of `w × h` (issue #410).
pub(in crate::render) struct SourceCut {
    pub(in crate::render) raw: [usize; 4],
    pub(in crate::render) oriented: [usize; 4],
    pub(in crate::render) base: [usize; 4],
    /// Prefilter resample weights along x and y when `sp.prefilter` is `Some`.
    pub(in crate::render) prefilter_weights: Option<(Vec<(usize, Vec<f32>)>, Vec<(usize, Vec<f32>)>)>,
}

/// Clamp float bounds `[min_x, min_y, max_x, max_y]` (pixel coords before the bilinear `-0.5`
/// shift) into a non-empty `[x0, y0, x1, y1)` rectangle of `bw × bh`, with a 4-px safety margin
/// covering bilinear `+1` taps and `f32`/`f64` rounding differences in the GPU resample shaders.
fn clamp_base_rect(bounds: [f64; 4], bw: usize, bh: usize) -> [usize; 4] {
    if bw == 0 || bh == 0 || bounds.iter().any(|v| !v.is_finite()) {
        return [0, 0, bw, bh];
    }
    const PAD: f64 = 4.0;
    let axis = |lo: f64, hi: f64, n: usize| {
        let a = ((lo - 0.5).floor() - PAD).clamp(0.0, (n - 1) as f64) as usize;
        let b = (((hi - 0.5).floor() + 1.0 + PAD).clamp(0.0, (n - 1) as f64) as usize + 1).min(n);
        (a, b.max(a + 1).min(n))
    };
    let (x0, x1) = axis(bounds[0], bounds[2], bw);
    let (y0, y1) = axis(bounds[1], bounds[3], bh);
    [x0, y0, x1, y1]
}

/// Compute the minimal rectangles of `base`, `oriented` and `raw` read when sampling `src_w × src_h`
/// through `fr` / `sp` into `w × h` (issue #410). Falls back to the whole image when bounds cannot
/// be guaranteed (e.g. a perspective horizon inside the output).
pub(in crate::render) fn source_cut(
    fr: &lightcraft_pipeline::geometry::Frame,
    sp: &lightcraft_pipeline::geometry::SamplePlan,
    (src_w, src_h): (usize, usize),
    (w, h): (usize, usize),
) -> SourceCut {
    let (bw, bh) = sp.prefilter.unwrap_or((sp.ow, sp.oh));
    let whole_base = [0, 0, bw, bh];
    let base = if w == 0 || h == 0 || bw == 0 || bh == 0 {
        whole_base
    } else {
        let affine_bounds = |xf: &lightcraft_geom::Affine| -> [usize; 4] {
            let corners = [(0.5, 0.5), (w as f64 - 0.5, 0.5), (0.5, h as f64 - 0.5), (w as f64 - 0.5, h as f64 - 0.5)];
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for (px, py) in corners {
                let p = xf.apply(lightcraft_geom::Point::new(px, py));
                min_x = min_x.min(p.x);
                min_y = min_y.min(p.y);
                max_x = max_x.max(p.x);
                max_y = max_y.max(p.y);
            }
            clamp_base_rect([min_x, min_y, max_x, max_y], bw, bh)
        };
        match (&sp.mode, fr.warp.as_ref()) {
            (SampleMode::Copy, _) => whole_base,
            (SampleMode::Affine(xf), _) => affine_bounds(xf),
            (SampleMode::Warp(o2t), None) => affine_bounds(&(lightcraft_geom::Affine::scale(sp.sx, sp.sy) * *o2t)),
            (SampleMode::Warp(o2t), Some(wp)) => match wp.source_bounds(o2t, w, h) {
                Some([x0, y0, x1, y1]) => clamp_base_rect([x0 * sp.sx, y0 * sp.sy, x1 * sp.sx, y1 * sp.sy], bw, bh),
                None => whole_base,
            },
        }
    };
    let (oriented, prefilter_weights) = match sp.prefilter {
        Some((pw, ph)) => {
            let wx = lightcraft_raster::resample::weights(sp.ow, pw, fr.downscale);
            let wy = lightcraft_raster::resample::weights(sp.oh, ph, fr.downscale);
            let span = |ws: &[(usize, Vec<f32>)], a: usize, b: usize, limit: usize| {
                let slice = ws.get(a..b).unwrap_or(&[]);
                let lo = slice.iter().map(|(lo, _)| *lo).min().unwrap_or(0).min(limit.saturating_sub(1));
                let hi = slice.iter().map(|(lo, v)| lo + v.len()).max().unwrap_or(lo + 1).clamp(lo + 1, limit);
                (lo, hi)
            };
            let (ox0, ox1) = span(&wx, base[0], base[2], sp.ow);
            let (oy0, oy1) = span(&wy, base[1], base[3], sp.oh);
            ([ox0, oy0, ox1, oy1], Some((wx, wy)))
        }
        None => (base, None),
    };
    let raw = if fr.orient == Orientation::Normal || oriented[0] >= oriented[2] || oriented[1] >= oriented[3] {
        oriented
    } else {
        let m = orient_map(fr.orient, src_w, src_h);
        let [ox0, oy0, ox1, oy1] = oriented;
        let corners = [(ox0 as i32, oy0 as i32), (ox1 as i32 - 1, oy0 as i32), (ox0 as i32, oy1 as i32 - 1), (ox1 as i32 - 1, oy1 as i32 - 1)];
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for (x, y) in corners {
            let sx = m[0] * x + m[1] * y + m[2];
            let sy = m[3] * x + m[4] * y + m[5];
            min_x = min_x.min(sx);
            min_y = min_y.min(sy);
            max_x = max_x.max(sx);
            max_y = max_y.max(sy);
        }
        let sx0 = min_x.clamp(0, src_w.saturating_sub(1) as i32) as usize;
        let sy0 = min_y.clamp(0, src_h.saturating_sub(1) as i32) as usize;
        let sx1 = (max_x.clamp(0, src_w.saturating_sub(1) as i32) as usize + 1).min(src_w);
        let sy1 = (max_y.clamp(0, src_h.saturating_sub(1) as i32) as usize + 1).min(src_h);
        [sx0, sy0, sx1, sy1]
    };
    SourceCut { raw, oriented, base, prefilter_weights }
}

fn rect_words(r: [usize; 4]) -> usize {
    r[2].saturating_sub(r[0]).saturating_mul(r[3].saturating_sub(r[1])).saturating_mul(3)
}

/// Stage 1: sample the source into the render's frame (on the CPU when the needed source cut exceeds the device's
/// storage-buffer limit or the warp needs f64).
pub(in crate::render) fn sample_stage(
    cx: &mut Cx<'_>,
    src: &Arc<Rgb32f>,
    plan: &Plan<'_>,
    stages: Option<&GpuStages>,
    windowed: bool,
    host: &mut Host,
) -> Arc<Buf> {
    let (w, h) = (plan.w, plan.h);
    let sp = plan.frame.sample_plan(src.width, src.height, w, h);
    let cut = source_cut(&plan.frame, &sp, (src.width, src.height), (w, h));
    let retain_whole = stages.is_some() && !windowed && src.data.len() * 12 <= RETAIN_SOURCE_BYTES;
    let upload_words = if retain_whole { src.data.len() * 3 } else { rect_words(cut.raw) };
    let orient_words = if plan.frame.orient == Orientation::Normal { 0 } else { rect_words(cut.oriented) };
    let prefilter_tmp =
        if sp.prefilter.is_some() { (cut.base[2] - cut.base[0]).saturating_mul(cut.oriented[3] - cut.oriented[1]).saturating_mul(3) } else { 0 };
    let prefilter_out = if sp.prefilter.is_some() { rect_words(cut.base) } else { 0 };
    let fits = cx.gpu.fits(upload_words)
        && cx.gpu.fits(orient_words)
        && cx.gpu.fits(prefilter_tmp)
        && cx.gpu.fits(prefilter_out)
        && !plan.frame.warp.as_ref().is_some_and(|wp| wp.needs_f64());
    if fits {
        let whole_raw = [0, 0, src.width, src.height];
        // Keep a small whole-frame preview with the view's stages (fast Fit crop drags);
        // for big sources and zoom windows, upload only the sub-rectangle read (#410).
        let uploaded = match stages {
            Some(c) if retain_whole => (c.source(src, || cx.gpu.upload(rgb_words(src))), whole_raw),
            Some(_) => {
                if release_stale_shared_source(src, cut.raw) {
                    cx.gpu.submit([]);
                }
                shared_source(src, cut.raw, || cx.gpu.upload_rgb_rect(src, cut.raw))
            }
            None => (Arc::new(cx.gpu.upload_rgb_rect(src, cut.raw)), cut.raw),
        };
        sample(cx, src, uploaded, plan, &sp, &cut)
    } else {
        let img = plan.frame.sample(src, w, h);
        let b = Arc::new(cx.gpu.upload(rgb_words(&img)));
        host.sampled = Some(img);
        b
    }
}
