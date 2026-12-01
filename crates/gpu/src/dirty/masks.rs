//! Dirty tiles of a mask edit (issue #416): where the masks' contribution can differ between the
//! last render's visible masks and this render's.
//!
//! A committed brush stroke (add, erase, or undo), a moved unwarped radial or linear gradient, or
//! an adjustment tick on an uninverted brush mask changes the finished picture only inside the
//! affected region (plus `Refine Edges`'s guided-filter reach when `refine > 0`). Every other edit
//! (reordering masks, inverting a mask, changing a decontaminated mask, editing a warped gradient
//! or a range/AI shape) returns `None` so the render falls back cleanly to the whole frame.

use lightcraft_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
use lightcraft_geom::{Point, Vec2};
use lightcraft_pipeline::Plan;
use lightcraft_pipeline::geometry::Frame;
use lightcraft_pipeline::masks::brush_dabs;

use super::cut::Rect;
use super::{TILE, Tiles};
use crate::masks::{Rows, bands, refine_sigma};

/// Tight pixel bounding box `[x0, y0, x1, y1)` of one brush stroke in a `w × h` frame, matching
/// the `stroke` kernel and CPU `brush::stamp` bounds identically. `None` when the stroke writes no
/// pixel inside the frame.
pub(crate) fn stroke_box(s: &BrushStroke, frame: &Frame, w: usize, h: usize) -> Option<Rect> {
    if w == 0 || h == 0 {
        return None;
    }
    let bd = brush_dabs(s, frame, w, h);
    if bd.dabs.is_empty() {
        return None;
    }
    let rmax = bd.r.max(0.5);
    if !rmax.is_finite() {
        return None;
    }
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for d in &bd.dabs {
        if !(d.x.is_finite() && d.y.is_finite()) {
            continue;
        }
        lo = [lo[0].min(d.x), lo[1].min(d.y)];
        hi = [hi[0].max(d.x), hi[1].max(d.y)];
    }
    if lo[0] > hi[0] || lo[1] > hi[1] {
        return None;
    }
    let clamp = |v: f64, max: usize| v.clamp(0.0, max as f64) as usize;
    let (x0, x1) = (clamp((lo[0] - rmax).floor(), w), clamp((hi[0] + rmax).ceil(), w));
    let (y0, y1) = (clamp((lo[1] - rmax).floor(), h), clamp((hi[1] + rmax).ceil(), h));
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

/// What a mask diff tells the renderer: the union of dirty tiles for the per-pixel finish stage,
/// and for each visible mask `mi` whose alpha changed from a kept predecessor in `old`, that
/// predecessor's mask and the row range where the alpha can differ (so multi-component or
/// `Refine Edges` masks can patch only those rows instead of re-evaluating the whole frame).
pub(crate) struct MaskDiff<'a> {
    pub tiles: Tiles,
    pub patches: Vec<Option<(&'a Mask, Rows)>>,
}

/// Compute the dirty tiles (and per-mask patch hints) between `old` (the last render's visible
/// masks) and `new` (this render's visible masks). `None` means fall back to a whole render.
pub(crate) fn diff<'a>(old: &'a [Mask], new: &[&Mask], plan: &Plan<'_>) -> Option<MaskDiff<'a>> {
    let size = (plan.w, plan.h);
    let mut tiles = Tiles::none(size);
    let mut patches: Vec<Option<(&'a Mask, Rows)>> = vec![None; new.len()];

    if old.len() == new.len() {
        for (mi, (o, n)) in old.iter().zip(new.iter()).enumerate() {
            if o.id != n.id {
                return None;
            }
            if o == *n {
                continue;
            }
            if lightcraft_pipeline::decontam::applies(o) || lightcraft_pipeline::decontam::applies(n) {
                return None;
            }
            if o.invert != n.invert || o.on_photo != n.on_photo || o.refine != n.refine {
                return None;
            }
            let mframe = plan.frame.for_mask(n.on_photo);
            let frame = &*mframe;
            if o.adjust == n.adjust {
                let mut t = components_dirty(&o.components, &n.components, frame, size)?;
                if n.refine > 0.0 {
                    let r = bands::guided_reach(refine_sigma(frame, size, n.refine), size);
                    t = t.grow((r, r));
                }
                let rows = t.row_cut().to_rows();
                if rows.len() > 0 {
                    patches[mi] = Some((o, rows));
                }
                tiles.union(&t);
            } else if o.components == n.components && !n.invert && n.refine == 0.0 {
                // Adjustment slider change on a mask whose non-zero area is bounded by Add brush strokes.
                let rects = mask_nonzero_rects(n, frame, size)?;
                tiles.union(&Tiles::of(size, &rects));
            } else {
                return None;
            }
        }
        return Some(MaskDiff { tiles, patches });
    }

    // One brand-new mask appended at the end (e.g. first stroke of a new brush mask).
    if new.len() == old.len() + 1 && old.iter().zip(new.iter()).all(|(o, n)| o == *n) {
        let n = new[old.len()];
        if n.invert || lightcraft_pipeline::decontam::applies(n) {
            return None;
        }
        let mframe = plan.frame.for_mask(n.on_photo);
        let frame = &*mframe;
        let rects = mask_nonzero_rects(n, frame, size)?;
        let mut t = Tiles::of(size, &rects);
        if n.refine > 0.0 {
            let r = bands::guided_reach(refine_sigma(frame, size, n.refine), size);
            t = t.grow((r, r));
        }
        tiles.union(&t);
        return Some(MaskDiff { tiles, patches });
    }

    // Last mask removed (e.g. Undo of a newly-created brush mask).
    if old.len() == new.len() + 1 && old.iter().zip(new.iter()).all(|(o, n)| o == *n) {
        let o = &old[new.len()];
        if o.invert || lightcraft_pipeline::decontam::applies(o) {
            return None;
        }
        let mframe = plan.frame.for_mask(o.on_photo);
        let frame = &*mframe;
        let rects = mask_nonzero_rects(o, frame, size)?;
        let mut t = Tiles::of(size, &rects);
        if o.refine > 0.0 {
            let r = bands::guided_reach(refine_sigma(frame, size, o.refine), size);
            t = t.grow((r, r));
        }
        tiles.union(&t);
        return Some(MaskDiff { tiles, patches });
    }

    None
}

/// Non-zero bounding boxes of an uninverted mask whose coverage is bounded by its `Add` brush
/// strokes (`Subtract` and `Intersect` parts can only shrink coverage). `None` when any `Add`
/// part is inverted or not a brush.
fn mask_nonzero_rects(m: &Mask, frame: &Frame, (w, h): (usize, usize)) -> Option<Vec<Rect>> {
    if m.invert || m.components.is_empty() {
        return None;
    }
    let mut rects = Vec::new();
    for (i, c) in m.components.iter().enumerate() {
        let is_add = i == 0 || c.op == MaskOp::Add;
        if !is_add {
            continue;
        }
        if c.invert {
            return None;
        }
        let MaskShape::Brush { strokes } = &c.shape else { return None };
        for s in strokes {
            if let Some(r) = stroke_box(s, frame, w, h) {
                rects.push(r);
            }
        }
    }
    Some(rects)
}

/// Tiles where the combined pre-refine alpha of `old` and `new` components can differ.
fn components_dirty(old: &[MaskComponent], new: &[MaskComponent], frame: &Frame, size: (usize, usize)) -> Option<Tiles> {
    let (w, h) = size;
    if old.len() == new.len() {
        let mut tiles = Tiles::none(size);
        for (oc, nc) in old.iter().zip(new.iter()) {
            if oc == nc {
                continue;
            }
            if oc.op != nc.op || oc.invert != nc.invert {
                return None;
            }
            match (&oc.shape, &nc.shape) {
                (MaskShape::Brush { strokes: os }, MaskShape::Brush { strokes: ns }) => {
                    let prefix = os.iter().zip(ns.iter()).take_while(|(a, b)| a == b).count();
                    let mut rects = Vec::new();
                    for s in os.iter().skip(prefix).chain(ns.iter().skip(prefix)) {
                        if let Some(r) = stroke_box(s, frame, w, h) {
                            rects.push(r);
                        }
                    }
                    tiles.union(&Tiles::of(size, &rects));
                }
                (
                    MaskShape::Radial { center: c0, rx: rx0, ry: ry0, angle: a0, invert: i0, .. },
                    MaskShape::Radial { center: c1, rx: rx1, ry: ry1, angle: a1, invert: i1, .. },
                ) if i0 == i1 && frame.warp.is_none() => {
                    let mut rects = Vec::new();
                    if let Some(r) = radial_box(*c0, *rx0, *ry0, *a0, frame, size) {
                        rects.push(r);
                    }
                    if let Some(r) = radial_box(*c1, *rx1, *ry1, *a1, frame, size) {
                        rects.push(r);
                    }
                    tiles.union(&Tiles::of(size, &rects));
                }
                (MaskShape::Linear { start: s0, end: e0 }, MaskShape::Linear { start: s1, end: e1 }) if frame.warp.is_none() => {
                    tiles.union(&linear_dirty((*s0, *e0), (*s1, *e1), frame, size));
                }
                _ => return None,
            }
        }
        return Some(tiles);
    }

    // A non-inverted Add or Subtract Brush component appended at the end (Intersect zeros outside).
    if new.len() == old.len() + 1 && old.iter().zip(new.iter()).all(|(a, b)| a == b) {
        let nc = &new[old.len()];
        if nc.invert || nc.op == MaskOp::Intersect {
            return None;
        }
        if let MaskShape::Brush { strokes } = &nc.shape {
            let rects: Vec<Rect> = strokes.iter().filter_map(|s| stroke_box(s, frame, w, h)).collect();
            return Some(Tiles::of(size, &rects));
        }
        return None;
    }

    // Last non-inverted Add or Subtract Brush component removed.
    if old.len() == new.len() + 1 && old.iter().zip(new.iter()).all(|(a, b)| a == b) {
        let oc = &old[new.len()];
        if oc.invert || oc.op == MaskOp::Intersect {
            return None;
        }
        if let MaskShape::Brush { strokes } = &oc.shape {
            let rects: Vec<Rect> = strokes.iter().filter_map(|s| stroke_box(s, frame, w, h)).collect();
            return Some(Tiles::of(size, &rects));
        }
        return None;
    }

    None
}

/// Output pixel bounding box of an unwarped radial gradient ellipse (with a 2 px safety margin for
/// f32 rounding). `None` when the ellipse does not intersect the frame or has non-finite inputs.
fn radial_box(center: Point, rx: f64, ry: f64, angle: f64, frame: &Frame, (w, h): (usize, usize)) -> Option<Rect> {
    if w == 0 || h == 0 || !center.x.is_finite() || !center.y.is_finite() || !rx.is_finite() || !ry.is_finite() || !angle.is_finite() {
        return None;
    }
    let long = frame.ow.max(frame.oh);
    if !(long > 0.0 && frame.ow > 0.0 && frame.oh > 0.0) {
        return None;
    }
    let c = frame.norm_to_long(center);
    let rx = rx.max(1e-6);
    let ry = ry.max(1e-6);
    let (sn, co) = angle.to_radians().sin_cos();
    let ex = (rx * co).hypot(ry * sn);
    let ey = (rx * sn).hypot(ry * co);
    let to_out = frame.norm_to_out(w, h);
    let corners = [
        Point::new((c.x - ex) * long / frame.ow, (c.y - ey) * long / frame.oh),
        Point::new((c.x + ex) * long / frame.ow, (c.y - ey) * long / frame.oh),
        Point::new((c.x + ex) * long / frame.ow, (c.y + ey) * long / frame.oh),
        Point::new((c.x - ex) * long / frame.ow, (c.y + ey) * long / frame.oh),
    ];
    let (mut x0, mut y0) = (f64::MAX, f64::MAX);
    let (mut x1, mut y1) = (f64::MIN, f64::MIN);
    for p in corners {
        let q = to_out.apply(p);
        x0 = x0.min(q.x);
        y0 = y0.min(q.y);
        x1 = x1.max(q.x);
        y1 = y1.max(q.y);
    }
    let clamp = |v: f64, max: usize| v.clamp(0.0, max as f64) as usize;
    let r = [clamp((x0 - 2.0).floor(), w), clamp((y0 - 2.0).floor(), h), clamp((x1 + 2.0).ceil(), w), clamp((y1 + 2.0).ceil(), h)];
    (r[0] < r[2] && r[1] < r[3]).then_some(r)
}

/// Tiles of a `w × h` frame where two unwarped linear gradients `(s0, e0)` and `(s1, e1)` can
/// differ. Because `t(x, y)` is affine on an unwarped frame, its extrema on any tile occur at the
/// tile's four corners: a tile where both gradients are `<= -eps` (alpha 1) or both `>= 1 + eps`
/// (alpha 0) at every corner is identical everywhere inside it.
fn linear_dirty((s0, e0): (Point, Point), (s1, e1): (Point, Point), frame: &Frame, (w, h): (usize, usize)) -> Tiles {
    let mut tiles = Tiles::none((w, h));
    if w == 0 || h == 0 {
        return tiles;
    }
    let long = frame.ow.max(frame.oh);
    let [a, b, c, d, e, f] = frame.out_to_norm(w, h).0;
    let (kx, ky) = (frame.ow / long, frame.oh / long);
    let pos = |px: f64, py: f64| Point::new((a * px + c * py + e) * kx, (b * px + d * py + f) * ky);
    let grad = |s: Point, end: Point| {
        let pa = frame.norm_to_long(s);
        let pb = frame.norm_to_long(end);
        let dd = pb - pa;
        (pa, dd, dd.dot(dd).max(1e-12))
    };
    let (a0, d0, l0) = grad(s0, e0);
    let (a1, d1, l1) = grad(s1, e1);
    let eval = |p: Point, pa: Point, dd: Vec2, len2: f64| (p - pa).dot(dd) / len2;
    const EPS: f64 = 1e-4;
    let cols = w.div_ceil(TILE);
    let rows = h.div_ceil(TILE);
    for ty in 0..rows {
        let y0 = (ty * TILE) as f64;
        let y1 = ((ty + 1) * TILE).min(h) as f64;
        for tx in 0..cols {
            let x0 = (tx * TILE) as f64;
            let x1 = ((tx + 1) * TILE).min(w) as f64;
            let cs = [pos(x0, y0), pos(x1, y0), pos(x0, y1), pos(x1, y1)];
            let (mut lo0, mut hi0) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut lo1, mut hi1) = (f64::INFINITY, f64::NEG_INFINITY);
            for p in cs {
                let t0 = eval(p, a0, d0, l0);
                let t1 = eval(p, a1, d1, l1);
                lo0 = lo0.min(t0);
                hi0 = hi0.max(t0);
                lo1 = lo1.min(t1);
                hi1 = hi1.max(t1);
            }
            let same_one = hi0 <= -EPS && hi1 <= -EPS;
            let same_zero = lo0 >= 1.0 + EPS && lo1 >= 1.0 + EPS;
            if !(same_one || same_zero) {
                tiles.set(tx, ty);
            }
        }
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::{DevelopSettings, LocalAdjustments};
    use lightcraft_pipeline::{RenderRequest, SourceInfo};
    use lightcraft_raster::Rgb32f;

    fn plan_for(w: usize, h: usize, s: &DevelopSettings) -> Plan<'_> {
        let src = Rgb32f::new(w, h);
        lightcraft_pipeline::plan(&src, &SourceInfo { raw: true, ..Default::default() }, s, &RenderRequest::fit(w, h))
    }

    fn brush_mask(id: u32, strokes: Vec<BrushStroke>) -> Mask {
        Mask {
            id,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
            adjust: LocalAdjustments { exposure: 1.0, ..Default::default() },
            ..Default::default()
        }
    }

    #[test]
    fn adding_or_undoing_a_stroke_dirties_only_that_strokes_tiles() {
        let s0 = BrushStroke { points: vec![Point::new(0.1, 0.1), Point::new(0.2, 0.1)].into(), size: 0.02, ..Default::default() };
        let s1 = BrushStroke { points: vec![Point::new(0.8, 0.8), Point::new(0.85, 0.82)].into(), size: 0.02, ..Default::default() };
        let old = vec![brush_mask(1, vec![s0.clone()])];
        let settings = DevelopSettings { masks: vec![brush_mask(1, vec![s0.clone(), s1.clone()])], ..Default::default() };
        let plan = plan_for(1280, 896, &settings);
        let new: Vec<&Mask> = settings.masks.iter().collect();
        let d = diff(&old, &new, &plan).expect("dirty diff");
        assert!(d.tiles.count() > 0 && d.tiles.count() * 10 < d.tiles.len(), "{} of {}", d.tiles.count(), d.tiles.len());
        // Undoing s1 produces the exact same dirty tiles.
        let settings_old = DevelopSettings { masks: old.clone(), ..Default::default() };
        let plan_old = plan_for(1280, 896, &settings_old);
        let d_undo = diff(&settings.masks, &settings_old.masks.iter().collect::<Vec<_>>(), &plan_old).expect("undo diff");
        assert_eq!(d.tiles, d_undo.tiles);
    }

    #[test]
    fn refine_edges_grows_the_dirty_tiles_and_decontam_falls_back() {
        let s0 = BrushStroke { points: vec![Point::new(0.5, 0.5)].into(), size: 0.01, ..Default::default() };
        let mut m_old = brush_mask(1, vec![]);
        m_old.refine = 15.0;
        let mut m_new = brush_mask(1, vec![s0.clone()]);
        m_new.refine = 15.0;
        let settings = DevelopSettings { masks: vec![m_new.clone()], ..Default::default() };
        let plan = plan_for(1280, 896, &settings);
        let old_ref = [m_old.clone()];
        let d_ref = diff(&old_ref, &[&m_new], &plan).expect("refined diff");
        let plain_old = [brush_mask(1, vec![])];
        let plain_new = brush_mask(1, vec![s0]);
        let d_plain = diff(&plain_old, &[&plain_new], &plan).expect("plain diff");
        assert!(d_ref.tiles.count() > d_plain.tiles.count(), "refine grows reach: {} vs {}", d_ref.tiles.count(), d_plain.tiles.count());
        assert!(d_ref.tiles.count() < d_ref.tiles.len(), "small refine still stays partial");

        m_new.decontaminate = 50.0;
        assert!(diff(&[m_old], &[&m_new], &plan).is_none(), "decontaminated mask falls back to whole render");
    }

    #[test]
    fn moving_a_radial_or_linear_gradient_dirties_a_subset_of_tiles() {
        let rad = |x: f64| Mask {
            id: 1,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: Point::new(x, 0.5), rx: 0.08, ry: 0.08, angle: 0.0, feather: 50.0, invert: false },
            }],
            adjust: LocalAdjustments { exposure: 0.5, ..Default::default() },
            ..Default::default()
        };
        let old_r = vec![rad(0.25)];
        let s_r = DevelopSettings { masks: vec![rad(0.32)], ..Default::default() };
        let p_r = plan_for(1280, 896, &s_r);
        let d_r = diff(&old_r, &[&s_r.masks[0]], &p_r).expect("radial diff");
        assert!(d_r.tiles.count() > 0 && d_r.tiles.count() * 3 < d_r.tiles.len(), "{} of {}", d_r.tiles.count(), d_r.tiles.len());

        let lin = |y: f64| Mask {
            id: 1,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Linear { start: Point::new(0.5, y), end: Point::new(0.5, y + 0.15) },
            }],
            adjust: LocalAdjustments { exposure: 0.5, ..Default::default() },
            ..Default::default()
        };
        let old_l = vec![lin(0.2)];
        let s_l = DevelopSettings { masks: vec![lin(0.25)], ..Default::default() };
        let p_l = plan_for(1280, 896, &s_l);
        let d_l = diff(&old_l, &[&s_l.masks[0]], &p_l).expect("linear diff");
        assert!(d_l.tiles.count() > 0 && d_l.tiles.count() * 2 < d_l.tiles.len(), "{} of {}", d_l.tiles.count(), d_l.tiles.len());
    }
}
