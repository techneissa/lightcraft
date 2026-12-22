//! The fork's own mask code, kept out of official's `masks.rs`: the kept alphas, Refine Edges, and its modules.

#[path = "alpha.rs"]
pub(super) mod alpha;
#[path = "auto_edge.rs"]
pub(super) mod auto_edge;
#[path = "brush.rs"]
pub(super) mod brush;
#[path = "color_range.rs"]
pub mod color_range;
#[path = "grid.rs"]
pub mod grid;
#[path = "key.rs"]
pub(super) mod key;
#[path = "people.rs"]
pub(super) mod people;
#[path = "planes.rs"]
pub(super) mod planes;

pub use alpha::{
    AlphaCache, AlphaKeys, KEPT_ALPHA_BYTES, KEPT_ALPHAS, MaskAlpha, alpha_key, guide_plane, mask_evaluations, reads, reads_depth, uses_guide,
};
use alpha::{map_rows, zip_rows};
pub use alpha::{mask_passes, note_evaluation, note_pass};
pub use auto_edge::{AUTO_MEDIAN_LONG, AutoColor, AutoRef, AutoRefs, auto_color, dab_sample, median_at, median_radius, search_reach};
pub use brush::{
    BRUSH_ENTRIES, BrushCache, BrushCtx, brush_base, brush_chain, held_brush, note_stroke, rasterize as rasterize_brush, strokes_rasterized,
};
pub use color_range::color_range_tolerance;
pub(crate) use color_range::tonemap_for_select;
pub use planes::{MaskWant, PlanesAsk, PlanesOut, planes_signature, wanted};

use super::{Evaluated, MaskOp, Mattes, SegGrid, guided_cross, shape_alpha_in, smooth};
use crate::for_rows;
use crate::geometry::Frame;
use lightcraft_develop::{Mask, MaskShape, SegMask};
use lightcraft_geom::Point;
use lightcraft_raster::{Plane, Rgb32f};
use std::sync::Arc;

impl Evaluated {
    /// The whole frame's alpha with the mask's Amount applied: what the mask's overlay shows.
    pub fn plane(&self) -> Plane {
        let mut p = self.alpha.to_plane();
        let amt = self.amount;
        if (amt - 1.0).abs() > 1e-6 {
            map_rows(&mut p, |v| *v *= amt);
        }
        p
    }
}

/// A depth-range mask's weight at normalized depth `d` (0 = near, 1 = far) for full range `[lo, hi]`
/// with near feather `lf` and far feather `hf`: `1` inside `[lo, hi]`, smoothstep falloff over
/// `[lo - lf, lo]` and `[hi, hi + hf]`, and `0` outside. Shared by CPU and GPU (`kind == 4` in `mask.wgsl`).
#[inline]
pub fn depth_range_weight(d: f32, lo: f32, hi: f32, lf: f32, hf: f32) -> f32 {
    let low = if lf <= 1e-6 { if d >= lo { 1.0 } else { 0.0 } } else { smooth(lo - lf, lo, d) };
    let high = if hf <= 1e-6 { if d <= hi { 1.0 } else { 0.0 } } else { 1.0 - smooth(hi, hi + hf, d) };
    low * high
}

/// A radial mask's weight at `r`, the distance from its centre in radii (1 on the oval), for a feather `f` of 0..1:
/// 1 inside, fading to 0 on the oval over the feather's share of the radius. Recolor's area uses it too
/// (`color_swap::AreaK`), and the GPU kernel repeats it (`swap_area` in `color_swap.wgsl`).
#[inline]
pub fn radial_falloff(r: f32, f: f32) -> f32 {
    1.0 - smooth(1.0 - f.max(0.01), 1.0, r)
}

/// [`evaluate`], reusing the alphas `cache` holds for masks whose inputs are unchanged ([`alpha_key`]) and keeping this
/// render's there. The result is identical to [`evaluate`]'s.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_cached(
    masks: &[Mask],
    frame: &Frame,
    w: usize,
    h: usize,
    img: &Rgb32f,
    log_l: &Plane,
    ev: f32,
    mattes: Option<&Arc<Mattes>>,
    keys: AlphaKeys,
    cache: &mut AlphaCache,
) -> Vec<Evaluated> {
    evaluate_cached_with_depth(masks, frame, w, h, img, log_l, ev, mattes, None, keys, cache)
}

/// [`evaluate_cached`] with the photo's depth field (`depth`), for Depth Range masks.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_cached_with_depth(
    masks: &[Mask],
    frame: &Frame,
    w: usize,
    h: usize,
    img: &Rgb32f,
    log_l: &Plane,
    ev: f32,
    mattes: Option<&Arc<Mattes>>,
    depth: Option<&lightcraft_relight::Field>,
    keys: AlphaKeys,
    cache: &mut AlphaCache,
) -> Vec<Evaluated> {
    let old = cache.take(mattes);
    let mut used = Vec::new();
    let out = masks
        .iter()
        .filter(|m| m.renders())
        .map(|m| {
            let key = alpha_key(m, keys, ev);
            let alpha = match old.iter().find(|(k, _)| *k == key) {
                Some((_, a)) => a.clone(),
                None => {
                    let guide = m.components.iter().any(|c| uses_guide(&c.shape)).then(|| cache.guide(w, h)).flatten();
                    let brush = Some(BrushCtx { cache: &mut cache.brushes, geo: keys.geo, image: keys.image });
                    Arc::new(evaluate_alpha_guided_depth(m, frame, w, h, (img, log_l, guide.as_deref()), ev, mattes.map(|a| &**a), depth, brush))
                }
            };
            // (a mask twice with the same definition holds one alpha)
            if !used.iter().any(|(k, _)| *k == key) {
                used.push((key, alpha.clone()));
            }
            Evaluated { id: m.id, alpha, amount: amount_of(m), adjust: m.adjust }
        })
        .collect();
    let rest = old.into_iter().filter(|(k, _)| !used.iter().any(|(u, _)| u == k)).collect();
    cache.keep(mattes, keys.geo, used, rest);
    out
}

/// A mask's Amount (0..100 %) as a factor.
pub(super) fn amount_of(m: &Mask) -> f32 {
    (m.adjust.amount / 100.0) as f32
}

/// [`evaluate_one`] with the photo's depth field (`depth`), for Depth Range masks.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_one_with_depth(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    img: &Rgb32f,
    log_l: &Plane,
    ev: f32,
    mattes: Option<&Mattes>,
    depth: Option<&lightcraft_relight::Field>,
) -> Plane {
    let mut alpha = evaluate_alpha_guided_depth(m, frame, w, h, (img, log_l, None), ev, mattes, depth, None).to_plane();
    let amt = amount_of(m);
    if (amt - 1.0).abs() > 1e-6 {
        map_rows(&mut alpha, |v| *v *= amt);
    }
    alpha
}

/// [`evaluate_one`] without the mask's Amount (the finish stage applies it to the effect terms), held for its bounds.
/// `brush`: keeps and reuses the planes of brush parts.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_alpha(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    img: &Rgb32f,
    log_l: &Plane,
    ev: f32,
    mattes: Option<&Mattes>,
    brush: Option<BrushCtx<'_>>,
) -> MaskAlpha {
    evaluate_alpha_guided_depth(m, frame, w, h, (img, log_l, None), ev, mattes, None, brush)
}

/// [`evaluate_alpha`] with the picture a stored selection's edges follow (`guide`, [`guide_plane`]; `None`: `log_l`).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_alpha_guided(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    (img, log_l, guide): (&Rgb32f, &Plane, Option<&Plane>),
    ev: f32,
    mattes: Option<&Mattes>,
    brush: Option<BrushCtx<'_>>,
) -> MaskAlpha {
    evaluate_alpha_guided_depth(m, frame, w, h, (img, log_l, guide), ev, mattes, None, brush)
}

/// [`evaluate_alpha_guided`] with the photo's depth field (`depth`), for Depth Range masks.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_alpha_guided_depth(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    (img, log_l, guide): (&Rgb32f, &Plane, Option<&Plane>),
    ev: f32,
    mattes: Option<&Mattes>,
    depth: Option<&lightcraft_relight::Field>,
    mut brush: Option<BrushCtx<'_>>,
) -> MaskAlpha {
    note_evaluation();
    // its coordinates on the photo before the warp, or (an old mask) on the corrected frame
    let frame = &*frame.for_mask(m.on_photo);
    let mut alpha = Plane::new(w, h);
    let mut first = true;
    for comp in &m.components {
        let mut c = shape_alpha_in(&comp.shape, frame, w, h, (img, log_l, guide), ev, mattes, depth, brush.as_mut());
        if comp.invert != (first && m.invert) {
            map_rows(&mut c, |v| *v = 1.0 - *v);
        }
        // the first part is the base, whatever its mode says (an Intersect or Subtract has nothing to cut from)
        if first {
            alpha = c;
            first = false;
            continue;
        }
        match comp.op {
            MaskOp::Add => zip_rows(&mut alpha, &c, |a, c| *a = a.max(c)),
            MaskOp::Subtract => zip_rows(&mut alpha, &c, |a, c| *a *= 1.0 - c),
            MaskOp::Intersect => zip_rows(&mut alpha, &c, |a, c| *a *= c),
        }
    }
    // an inverted mask with no part selects everything
    if m.invert && m.components.is_empty() {
        map_rows(&mut alpha, |v| *v = 1.0);
    }
    if m.refine > 0.0 {
        // Refine Edges: 3-channel colour guided filter over a resolution-scaled window, snapping to
        // real luminance and colour edges while smoothly feathering uniform regions without leaving
        // a residual hard-step cliff from the unrefined mask.
        let sigma = refine_sigma(frame, w, h, m.refine);
        let refined =
            if img.width == w && img.height == h { guided_color(img, &alpha, sigma, REFINE_EPS) } else { guided_cross(log_l, &alpha, sigma, 0.02) };
        let t = refine_mix(m.refine);
        if t >= 1.0 {
            alpha = refined;
        } else {
            zip_rows(&mut alpha, &refined, |a, r| *a += (r - *a) * t);
        }
    }
    MaskAlpha::from_plane(alpha)
}

/// [`shape_alpha`] with the photo's depth field (`depth`), for Depth Range shapes.
#[allow(clippy::too_many_arguments)]
pub fn shape_alpha_with_depth(
    shape: &MaskShape,
    frame: &Frame,
    w: usize,
    h: usize,
    img: &Rgb32f,
    log_l: &Plane,
    ev: f32,
    mattes: Option<&Mattes>,
    depth: Option<&lightcraft_relight::Field>,
) -> Plane {
    shape_alpha_in(shape, frame, w, h, (img, log_l, None), ev, mattes, depth, None)
}

/// [`shape_alpha`] with the picture a stored selection's edges follow (`guide`, [`guide_plane`]; `None`: `log_l`).
#[allow(clippy::too_many_arguments)]
pub fn shape_alpha_guided(
    shape: &MaskShape,
    frame: &Frame,
    w: usize,
    h: usize,
    (img, log_l, guide): (&Rgb32f, &Plane, Option<&Plane>),
    ev: f32,
    mattes: Option<&Mattes>,
) -> Plane {
    shape_alpha_in(shape, frame, w, h, (img, log_l, guide), ev, mattes, None, None)
}

/// What the model id of a selection whose edge was refined on the photo ends with (fork, issue #240:
/// `lightcraft_engine::hair_edges::refine`). Its grids already follow the photo's edges at their own cells.
pub const REFINED: &str = "+refined";

/// Whether a stored selection's edge was drawn by an edge model or refined on the photo, so a render must not filter
/// it again (it would draw another outline in a preview than in an export): BiRefNet Matting (`+matting`), Apple
/// Vision (`+vision`), or refined (`+refined`) with its finer grids (a refined grid that lost them, through an older
/// build, is filtered as any other).
pub(crate) fn edge_drawn(seg: Option<&SegMask>, detail: &[SegMask], people: bool) -> bool {
    let model = seg.or(detail.first()).and_then(|s| s.model.as_deref());
    model.is_some_and(|m| m.ends_with("+matting") || m.ends_with("+vision") || (m.ends_with(REFINED) && (people || !detail.is_empty())))
}

/// [`sample_seg`] for grids drawn from the photo ([`SegGrid::exact`]): their coverage, interpolated as coverage
/// ([`SegGrid::coverage`]), as logits (times `gain`). Where a pixel spans more than a cell (a fitted view of a fine
/// grid) it takes the mean coverage of up to 4 × 4 points over it, so each pixel reads the share of it the grid
/// covers.
pub(super) fn sample_coverage(coarse: Option<&SegGrid>, patches: &[SegGrid], gain: f32, frame: &Frame, w: usize, h: usize, out: &mut Plane) {
    let m = frame.out_to_mask(w, h);
    let at = |x: f64, y: f64| {
        let n = m.apply(Point::new(x, y));
        let fine = patches.iter().filter(|p| p.contains(n)).map(|p| p.coverage(n)).reduce(f32::max);
        fine.or_else(|| coarse.map(|c| c.coverage(n))).unwrap_or(0.0)
    };
    // points a side over a pixel: as many as the finest grid has cells over it (at most 4)
    let finest = coarse.into_iter().chain(patches).map(|g| g.cell_px(frame, w)).fold(f64::INFINITY, f64::min);
    let k = if finest.is_finite() && finest < 1.0 { (1.0 / finest.max(0.25)).ceil() as usize } else { 1 };
    let to_logit = |c: f32| {
        let c = if c.is_finite() { c.clamp(1e-7, 1.0 - 1e-7) } else { 0.0 };
        (c / (1.0 - c)).ln() * gain
    };
    for_rows(&mut out.data, w, |y, row| {
        let y = y as f64;
        for (x, v) in row.iter_mut().enumerate() {
            let x = x as f64;
            let centre = at(x + 0.5, y + 0.5);
            // (a pixel whose corners read what its centre does holds no edge: its centre is its mean)
            let plain = k == 1 || [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].iter().all(|(dx, dy)| (at(x + dx, y + dy) - centre).abs() < 1e-3);
            let c = if plain {
                centre
            } else {
                let step = 1.0 / k as f64;
                let mut sum = 0.0;
                for j in 0..k {
                    for i in 0..k {
                        sum += at(x + (i as f64 + 0.5) * step, y + (j as f64 + 0.5) * step);
                    }
                }
                sum / (k * k) as f32
            };
            *v = to_logit(c);
        }
    });
}

/// Clears `out` (a `w × h` plane of `frame`) outside `r`, normalized `[x0, y0, x1, y1]` mask coordinates.
pub(super) fn clip_to(out: &mut Plane, frame: &Frame, w: usize, h: usize, r: [f64; 4]) {
    let m = frame.out_to_mask(w, h);
    for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            if !(n.x >= r[0] && n.x <= r[2] && n.y >= r[1] && n.y <= r[3]) {
                *v = 0.0;
            }
        }
    });
}

/// Regularization for Refine Edges' 3-channel colour guided filter (squared perceptual guide units,
/// [`refine_guide`]): suppresses sensor/shadow noise while snapping cleanly to real luminance and
/// colour boundaries.
pub const REFINE_EPS: f32 = 0.004;

/// Refine Edges' guided-filter window sigma (px) at `refine` (0..100) on a `w × h` frame: rises
/// smoothly up to 4 % of the output long edge (`k^1.3`, at least 0.85 px) so low-to-mid values
/// stay localized to the edge while high values still reach across wide soft transitions. Scales
/// with output resolution so previews and exports match. Only the windows that straddle the mask's
/// edge move it ([`refine_reach`]).
pub fn refine_sigma(frame: &Frame, w: usize, h: usize, refine: f64) -> f32 {
    let k = (refine / 100.0).clamp(0.0, 1.0) as f32;
    (0.04 * frame.output_long(w, h) as f32 * k.powf(1.3)).max(0.85)
}

/// Blend factor for Refine Edges: ramps smoothly 0..1 over the bottom 5 % of the slider (where
/// [`refine_sigma`] meets its pixel floor) and stays 1.0 from 5 % upward, so none of the unrefined
/// hard step leaks back into the refined transition.
pub fn refine_mix(refine: f64) -> f32 {
    let k = (refine / 100.0).clamp(0.0, 1.0) as f32;
    smooth(0.0, 0.05, k)
}

/// Perceptual 3-channel guide colour for Refine Edges from scene-linear Rec.2020 `c`: bounded in
/// `[0, 1)`, mid grey (0.18) near 0.5, sensitive to both luminance and colour edges without the
/// shadow-noise blowup or optical-mix distortion of log luminance.
#[inline]
pub fn refine_guide(c: [f32; 3]) -> [f32; 3] {
    c.map(|v| {
        let v = if v.is_finite() { v.max(0.0) } else { 0.0 };
        (v / (v + 0.5)).sqrt()
    })
}

/// 3-channel colour guided filter (He, Sun & Tang) of `p` steered by the perceptual guide of
/// scene-linear `img` ([`refine_guide`]), clamped to 0..1: `p`'s edges snap to both luminance and
/// colour edges in `img` and smoothly feather across uniform areas.
pub fn guided_color(img: &Rgb32f, p: &Plane, sigma: f32, eps: f32) -> Plane {
    use lightcraft_raster::blur::gaussian;
    let (w, h) = (p.width, p.height);
    if img.width != w || img.height != h || w == 0 || h == 0 || !sigma.is_finite() {
        return p.clone();
    }
    let guide = Rgb32f { width: w, height: h, data: img.data.iter().map(|&c| refine_guide(c)).collect() };
    let mi = gaussian(&guide, sigma);
    let mp = gaussian(p, sigma);
    let ip = Rgb32f { width: w, height: h, data: guide.data.iter().zip(&p.data).map(|(g, &v)| [g[0] * v, g[1] * v, g[2] * v]).collect() };
    let mip = gaussian(&ip, sigma);
    drop(ip);
    let ii_d = Rgb32f { width: w, height: h, data: guide.data.iter().map(|g| [g[0] * g[0], g[1] * g[1], g[2] * g[2]]).collect() };
    let mii_d = gaussian(&ii_d, sigma);
    drop(ii_d);
    let ii_o = Rgb32f { width: w, height: h, data: guide.data.iter().map(|g| [g[0] * g[1], g[0] * g[2], g[1] * g[2]]).collect() };
    let mii_o = gaussian(&ii_o, sigma);
    drop(ii_o);

    let mut a = Rgb32f::new(w, h);
    let mut b = Plane::new(w, h);
    let mut reach = Plane::new(w, h);
    for i in 0..p.data.len() {
        let m = mi.data[i];
        let m_p = mp.data[i];
        let cov = [mip.data[i][0] - m[0] * m_p, mip.data[i][1] - m[1] * m_p, mip.data[i][2] - m[2] * m_p];
        let d = mii_d.data[i];
        let o = mii_o.data[i];
        let s00 = (d[0] - m[0] * m[0]).max(0.0) + eps;
        let s11 = (d[1] - m[1] * m[1]).max(0.0) + eps;
        let s22 = (d[2] - m[2] * m[2]).max(0.0) + eps;
        let s01 = o[0] - m[0] * m[1];
        let s02 = o[1] - m[0] * m[2];
        let s12 = o[2] - m[1] * m[2];
        let c00 = s11 * s22 - s12 * s12;
        let c01 = s12 * s02 - s01 * s22;
        let c02 = s01 * s12 - s11 * s02;
        let c11 = s00 * s22 - s02 * s02;
        let c12 = s01 * s02 - s00 * s12;
        let c22 = s00 * s11 - s01 * s01;
        let det = s00 * c00 + s01 * c01 + s02 * c02;
        let k = if det.is_finite() && det > 1e-12 {
            [
                (c00 * cov[0] + c01 * cov[1] + c02 * cov[2]) / det,
                (c01 * cov[0] + c11 * cov[1] + c12 * cov[2]) / det,
                (c02 * cov[0] + c12 * cov[1] + c22 * cov[2]) / det,
            ]
        } else {
            [0.0; 3]
        };
        a.data[i] = k;
        b.data[i] = m_p - (k[0] * m[0] + k[1] * m[1] + k[2] * m[2]);
        reach.data[i] = refine_reach(m_p, (s00 + s11 + s22) / 3.0 - eps, eps);
    }
    drop((mi, mp, mip, mii_d, mii_o));
    let ma = gaussian(&a, sigma);
    let mb = gaussian(&b, sigma);
    let mr = gaussian(&reach, sigma);
    let near = gaussian(p, refine_band(sigma));
    let mut q = Plane::new(w, h);
    for i in 0..q.data.len() {
        let g = guide.data[i];
        let k = ma.data[i];
        let v = k[0] * g[0] + k[1] * g[1] + k[2] * g[2] + mb.data[i];
        let old = p.data[i];
        q.data[i] = if v.is_finite() { old + refine_moves(mr.data[i], near.data[i]) * (v.clamp(0.0, 1.0) - old) } else { old };
    }
    q
}

/// How much of the filter's change a pixel takes, from the mean `reach` of the windows that hold it ([`refine_reach`]:
/// all of it once a third of them straddle an edge, as most windows near a mask's edge hold only one side of it) and
/// the mask's alpha `near` it, blurred over [`refine_band`]: only a pixel close to the mask's own edge, or inside a soft
/// one, moves (a hard mask's subject keeps its texture out of the mask a little way in).
#[inline]
pub fn refine_moves(reach: f32, near: f32) -> f32 {
    let near = 1.0 - (2.0 * near - 1.0).abs();
    if near.is_finite() { ((3.0 * reach).clamp(0.0, 1.0) * near).clamp(0.0, 1.0) } else { 0.0 }
}

/// The blur (Gaussian sigma, px) of the alpha that says how close a pixel is to the mask's edge ([`refine_moves`]), for
/// Refine Edges' window `sigma`: half of it.
#[inline]
pub fn refine_band(sigma: f32) -> f32 {
    (0.5 * sigma).max(0.5)
}

/// How far Refine Edges may move the alpha in a window, from the window's mean alpha `m_p` and the guide's
/// mean per-channel variance `var` there (`eps`: [`REFINE_EPS`]): only where the window straddles the mask's edge (mean
/// alpha between 0 and 1) and the photo has an edge to follow (variance well over `eps`). A window wholly inside or
/// outside the mask, or over a flat part of the photo, keeps the alpha as it was: no texture printed into the mask, no
/// glow spread over a plain sky. Averaged over the windows that hold a pixel, as the filter's coefficients are.
#[inline]
pub fn refine_reach(m_p: f32, var: f32, eps: f32) -> f32 {
    // (squared: a window mostly on one side moves little, so a subject's texture near its edge stays out of the mask)
    let unsure = (1.0 - (2.0 * m_p - 1.0).abs()).powi(2);
    // (sensor noise over a plain sky reads as no edge at all)
    let var = var.max(0.0);
    let edge = smooth(0.02, 0.3, var / (var + eps));
    if unsure.is_finite() && edge.is_finite() { (unsure * edge).clamp(0.0, 1.0) } else { 0.0 }
}

impl SegGrid {
    /// The bilinearly sampled coverage at normalized image point `n`: each cell's coverage, not its logit, interpolated.
    /// A grid drawn from the photo ([`REFINED`]) keeps each cell's mean coverage, so this reads between two cells'
    /// coverages, as the photo's edge was.
    pub fn coverage(&self, n: Point) -> f32 {
        self.bilinear(n, |l| 1.0 / (1.0 + (-l).exp()))
    }
}

#[cfg(test)]
#[path = "tests_cache.rs"]
mod tests_cache;
#[cfg(test)]
#[path = "tests_color_range.rs"]
mod tests_color_range;
#[cfg(test)]
#[path = "tests_edges.rs"]
mod tests_edges;
#[cfg(test)]
#[path = "tests_grid.rs"]
mod tests_grid;
#[cfg(test)]
#[path = "tests_matting.rs"]
mod tests_matting;
#[cfg(test)]
#[path = "tests_people.rs"]
mod tests_people;
#[cfg(test)]
#[path = "tests_vision_edges.rs"]
mod tests_vision_edges;
