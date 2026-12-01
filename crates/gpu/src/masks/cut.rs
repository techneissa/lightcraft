//! Dirty-cut mask assembly and on-demand mask plane readback (issue #416).
//!
//! - [`masks_for_cut`] builds the `masks` stack passed to `finish.wgsl` for only the row range
//!   `target.cut` that the per-pixel stage will execute, while keeping each costly mask's alpha in
//!   [`AlphaStore`] up to date. Single-component uninverted GPU brush masks share their row-cut
//!   [`BrushPart`] buffer directly without allocating a full-frame plane or running `combine`.
//! - [`want_planes`] serves `Want::MaskPlanes` (`Alpha` / `RegionAlpha` overlays) by checking
//!   `ask.known` first and reading only the requested mask(s) from [`AlphaStore`] (just their kept
//!   rows) or evaluating only the missing requested mask(s), without allocating the full stack.

use std::sync::Arc;

use lightcraft_develop::{Mask, MaskShape};
use lightcraft_pipeline::Plan;
use lightcraft_pipeline::finish::MASK_TERMS;
use lightcraft_pipeline::masks::{AlphaKeys, PlanesAsk, PlanesOut, alpha_key, brush_dabs, note_evaluation, note_pass, planes_signature, wanted};
use lightcraft_raster::{Plane, Rgb32f};

use super::{
    AlphaStore, BrushEnv, Cut, Images, Inner, Kept, Reach, Relit, Rows, Target, bands, brush_part_rows, copy_rows_into_cut, dabs_fit, evaluate,
    on_cpu, terms, with_earlier,
};
use crate::ctx::Buf;
use crate::render::{Cx, Host};

/// How [`masks_for_cut`] builds the masks buffer for a view render.
pub(crate) struct MaskTarget<'a> {
    /// Rows of the frame that the finish stage will read (empty when zero tiles are dirty).
    pub cut: Cut,
    /// Per visible mask `mi`, its predecessor mask and dirty rows from `dirty::masks::diff` (so
    /// multi-component or Refine Edges masks can patch only those rows into their kept alpha).
    pub patches: &'a [Option<(&'a Mask, Rows)>],
    /// Borrow `store` read-only without mutating its kept alphas or brush parts (`Slot::BrushFull`).
    pub read_only: bool,
}

/// Whether `m` is a single non-inverted unrefined GPU brush component whose alpha equals its
/// `BrushPart` buffer directly (no `combine` or `finalize` needed).
fn single_gpu_brush<'a>(cx: &Cx<'_>, plan: &Plan<'_>, m: &'a Mask) -> Option<&'a [lightcraft_develop::BrushStroke]> {
    if m.invert || m.refine > 0.0 || m.components.len() != 1 {
        return None;
    }
    let c = &m.components[0];
    if c.invert {
        return None;
    }
    let MaskShape::Brush { strokes } = &c.shape else { return None };
    let mframe = plan.frame.for_mask(m.on_photo);
    if strokes.iter().any(|s| s.auto_mask || !dabs_fit(cx, brush_dabs(s, &mframe, plan.w, plan.h).dabs.len())) {
        return None;
    }
    Some(strokes)
}

/// Whether every part of `m` is a one-pass GPU shape (Linear, Radial, LuminanceRange) with no
/// Refine Edges and no CPU fallback — cheap to evaluate directly over any row `Cut`.
fn is_cheap_mask(cx: &Cx<'_>, plan: &Plan<'_>, m: &Mask) -> bool {
    if m.refine > 0.0 || m.components.is_empty() {
        return false;
    }
    let cheap_shape = |s: &MaskShape| matches!(s, MaskShape::Linear { .. } | MaskShape::Radial { .. } | MaskShape::LuminanceRange { .. });
    m.components.iter().all(|c| cheap_shape(&c.shape)) && !on_cpu(cx, plan, m)
}

/// Upload or copy Relight's planes for rows `cut` into `alpha` after the first `from` planes
/// (`cut_n = w * cut.rows` values per plane).
fn fill_relit_cut(
    cx: &mut Cx<'_>,
    relit: &[lightcraft_pipeline::masks::Evaluated],
    alpha: &Buf,
    from: usize,
    (w, h, cut): (usize, usize, Cut),
    kept: &[Relit],
) {
    let n = w * h;
    let cut_n = w * cut.rows;
    if cut_n == 0 {
        return;
    }
    for (k, e) in relit.iter().enumerate() {
        if let Some((_, stack, at)) = kept.iter().find(|(a, ..)| std::ptr::eq(a.as_ptr(), Arc::as_ptr(&e.alpha))) {
            cx.copy_range(stack, *at + cut.y0 * w, alpha, (from + k) * cut_n, cut_n);
            continue;
        }
        #[cfg(test)]
        super::tests::UPLOADS.with(|c| c.set(c.get() + 1));
        let plane = e.alpha.to_plane();
        if plane.data.len() == n {
            let buf = cx.gpu.upload(cut.of(&plane.data, w));
            cx.copy_into(&buf, alpha, (from + k) * cut_n);
        }
    }
}

/// Patch `patch_rows` from `eval_buf` (covering `in_cut`) into a copy of `old_k` (covering
/// `old_rows`), returning the updated full-frame alpha cut to `old_rows.union(patch_rows)`.
fn patch_kept_rows(cx: &mut Cx<'_>, old_k: &Kept, eval_buf: &Buf, in_cut: Cut, patch_rows: Rows, w: usize) -> (Arc<Buf>, Rows) {
    let old_rows = old_k.rows(w);
    let merged = old_rows.union(patch_rows);
    if merged.len() == 0 {
        return (Arc::new(cx.gpu.buffer(0)), Rows::default());
    }
    let buf = cx.zeroed(w * merged.len());
    if old_k.buf.len > 0 && old_rows.len() > 0 {
        cx.copy_range(&old_k.buf, 0, &buf, (old_rows.y0 - merged.y0) * w, old_k.buf.len);
    }
    if patch_rows.len() > 0 {
        let src_off = (patch_rows.y0 - in_cut.y0) * w;
        let dst_off = (patch_rows.y0 - merged.y0) * w;
        cx.copy_range(eval_buf, src_off, &buf, dst_off, patch_rows.len() * w);
    }
    (Arc::new(buf), merged)
}

fn same_mattes(a: &Option<Arc<lightcraft_pipeline::masks::Mattes>>, b: &Option<Arc<lightcraft_pipeline::masks::Mattes>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

fn read_only_kept(store: Option<(&AlphaStore, &Arc<Rgb32f>)>, plan: &Plan<'_>) -> (Vec<Kept>, Vec<Relit>) {
    let Some((st, src)) = store else {
        return (Vec::new(), Vec::new());
    };
    let g = st.lock();
    let same_src = g.source.as_ref().is_some_and(|wk| std::ptr::eq(wk.as_ptr(), Arc::as_ptr(src)));
    if same_src && same_mattes(&g.mattes, &plan.mattes) { (g.slots.clone(), g.relit.clone()) } else { (Vec::new(), Vec::new()) }
}

fn take_writable_kept(held: &mut Inner, src: Option<&Arc<Rgb32f>>, plan: &Plan<'_>, whole_cut: bool) -> (Vec<Kept>, Vec<Relit>) {
    if let Some(src) = src
        && !held.source.as_ref().is_some_and(|wk| std::ptr::eq(wk.as_ptr(), Arc::as_ptr(src)))
    {
        *held = Inner { source: Some(Arc::downgrade(src)), ..Inner::default() };
    }
    let old = if same_mattes(&held.mattes, &plan.mattes) { std::mem::take(&mut held.slots) } else { Vec::new() };
    let old_relit = if whole_cut { std::mem::take(&mut held.relit) } else { held.relit.clone() };
    (old, old_relit)
}

fn note_and_rows(reach: Reach, h: usize) -> Option<Rows> {
    match reach {
        Reach::Cheap => {
            note_pass();
            None
        }
        Reach::Rows(r) => {
            note_evaluation();
            Some(r)
        }
        Reach::Whole => {
            note_evaluation();
            Some(Rows { y0: 0, y1: h })
        }
    }
}

/// Shared state passed across visible masks in [`masks_for_cut`].
struct CutState<'a> {
    cut: Cut,
    whole_cut: bool,
    keep: bool,
    keys: AlphaKeys,
    ev: f32,
    planes: Option<&'a Buf>,
    old: &'a [Kept],
    held: &'a mut Inner,
    comp_cut: Option<Buf>,
    comp_whole: Option<Buf>,
    used: Vec<Kept>,
}

/// Evaluate or reuse a single visible mask `m` (at index `mi`) into `st.planes` and `st.used`.
fn eval_one_mask(
    cx: &mut Cx<'_>,
    img: &Images<'_>,
    plan: &Plan<'_>,
    host: &mut Host,
    st: &mut CutState<'_>,
    (mi, m): (usize, &Mask),
    patch: Option<(&Mask, Rows)>,
) {
    let (w, h) = (plan.w, plan.h);
    let (n, cut_n) = (w * h, w * st.cut.rows);
    let key = alpha_key(m, st.keys, st.ev);
    let fresh = !st.used.iter().any(|u| u.key == key);

    // 1. AlphaStore hit: copy only the rows overlapping `cut`.
    if let Some(k) = st.old.iter().find(|k| k.key == key && k.plane == n) {
        if let Some(alpha) = st.planes {
            copy_rows_into_cut(cx, &k.buf, k.rows(w), alpha, mi * cut_n, st.cut, w);
        }
        if fresh && st.keep {
            st.used.push(Kept { geo: plan.geo, ..k.clone() });
        }
        return;
    }

    // 2. Single non-inverted unrefined GPU brush mask: stamp only new strokes into `new_rows`,
    //    share the `Arc<Buf>` directly with `BrushPart`, no `combine` or full-frame allocation.
    if let Some(strokes) = single_gpu_brush(cx, plan, m) {
        let mframe = plan.frame.for_mask(m.on_photo);
        let env = BrushEnv { lin: img.lin, log_l: &img.prep.log_l, frame: &mframe, w, h, cut: Cut::whole(h), keys: st.keys };
        if let Some((buf, rows)) = brush_part_rows(cx, &env, strokes, &mut st.held.brushes, st.keep) {
            note_evaluation();
            if let Some(alpha) = st.planes {
                copy_rows_into_cut(cx, &buf, rows, alpha, mi * cut_n, st.cut, w);
            }
            if fresh && st.keep {
                st.used.push(Kept { key, geo: plan.geo, plane: n, at: rows.y0 * w, buf });
            }
            return;
        }
    }

    // 3. Cheap one-pass mask (Linear, Radial, LuminanceRange, no Refine Edges): evaluate only
    //    over `cut` (nothing is kept in AlphaStore).
    if is_cheap_mask(cx, plan, m) {
        if let Some(alpha) = st.planes {
            let comp = st.comp_cut.get_or_insert_with(|| cx.gpu.buffer(cut_n));
            evaluate(cx, img, plan, host, (st.held, st.keep), m, Target { cut: st.cut, dst: alpha, at: mi, comp });
            note_pass();
        }
        return;
    }

    // 4. Patchable multi-component / Refine Edges / inverted mask: evaluate only the dirty
    //    rows plus filter reach, then patch into a copy of the predecessor's kept alpha.
    if try_patch_mask(cx, img, plan, host, st, (mi, m, key, fresh), patch) {
        return;
    }

    // 5. Full-frame evaluation (first render, ColorRange, CPU / AI / Auto Mask, wide Refine).
    eval_whole_mask(cx, img, plan, host, st, (mi, m, key, fresh));
}

fn try_patch_mask(
    cx: &mut Cx<'_>,
    img: &Images<'_>,
    plan: &Plan<'_>,
    host: &mut Host,
    st: &mut CutState<'_>,
    (mi, m, key, fresh): (usize, &Mask, u64, bool),
    patch: Option<(&Mask, Rows)>,
) -> bool {
    let (w, h) = (plan.w, plan.h);
    let (n, cut_n) = (w * h, w * st.cut.rows);
    let Some((old_m, patch_rows)) = patch.filter(|(_, r)| r.len() > 0) else {
        return false;
    };
    if on_cpu(cx, plan, m) {
        return false;
    }
    let old_key = alpha_key(old_m, st.keys, st.ev);
    let Some(old_k) = st.old.iter().find(|k| k.key == old_key && k.plane == n) else {
        return false;
    };
    let r = bands::reach(plan, m);
    let in_y0 = patch_rows.y0.saturating_sub(r);
    let in_y1 = patch_rows.y1.saturating_add(r).min(h);
    let in_cut = Cut { y0: in_y0, rows: in_y1 - in_y0 };
    if in_cut.rows == 0 || in_cut.rows >= h {
        return false;
    }
    let eval_buf = cx.zeroed(w * in_cut.rows);
    let eval_comp = cx.gpu.buffer(w * in_cut.rows);
    let reach = evaluate(cx, img, plan, host, (st.held, st.keep), m, Target { cut: in_cut, dst: &eval_buf, at: 0, comp: &eval_comp });
    let keep_it = note_and_rows(reach, h).is_some();
    let (buf, merged_rows) = patch_kept_rows(cx, old_k, &eval_buf, in_cut, patch_rows, w);
    if let Some(alpha) = st.planes {
        copy_rows_into_cut(cx, &buf, merged_rows, alpha, mi * cut_n, st.cut, w);
    }
    if fresh && st.keep && keep_it {
        st.used.push(Kept { key, geo: plan.geo, plane: n, at: merged_rows.y0 * w, buf });
    }
    true
}

fn eval_whole_mask(
    cx: &mut Cx<'_>,
    img: &Images<'_>,
    plan: &Plan<'_>,
    host: &mut Host,
    st: &mut CutState<'_>,
    (mi, m, key, fresh): (usize, &Mask, u64, bool),
) {
    let (w, h) = (plan.w, plan.h);
    let (n, cut_n) = (w * h, w * st.cut.rows);
    let comp = st.comp_whole.get_or_insert_with(|| cx.gpu.buffer(n));
    if st.whole_cut
        && let Some(alpha) = st.planes
    {
        let reach = evaluate(cx, img, plan, host, (st.held, st.keep), m, Target { cut: Cut::whole(h), dst: alpha, at: mi, comp });
        if let Some(r) = note_and_rows(reach, h).filter(|_| fresh && st.keep) {
            st.used.push(Kept { key, geo: plan.geo, plane: n, at: r.y0 * w, buf: Arc::new(r.cut(cx, alpha, mi * n, w)) });
        }
    } else {
        // Dirty cut render: evaluate only this one mask in a single-plane temporary buffer
        // instead of allocating a full-frame stack for every mask.
        let tmp = cx.zeroed(n);
        let reach = evaluate(cx, img, plan, host, (st.held, st.keep), m, Target { cut: Cut::whole(h), dst: &tmp, at: 0, comp });
        if let Some(alpha) = st.planes {
            copy_rows_into_cut(cx, &tmp, Rows { y0: 0, y1: h }, alpha, mi * cut_n, st.cut, w);
        }
        if let Some(r) = note_and_rows(reach, h).filter(|_| fresh && st.keep) {
            let buf = if r.y0 == 0 && r.y1 == h { Arc::new(tmp) } else { Arc::new(r.cut(cx, &tmp, 0, w)) };
            st.used.push(Kept { key, geo: plan.geo, plane: n, at: r.y0 * w, buf });
        }
    }
}

/// Evaluate/assemble the masks' alpha stack over rows `target.cut` (whole frame or dirty row cut)
/// and return `(masks_buffer, terms)`.
pub(crate) fn masks_for_cut(
    cx: &mut Cx<'_>,
    img: &Images<'_>,
    plan: &Plan<'_>,
    host: &mut Host,
    store: Option<(&AlphaStore, &Arc<Rgb32f>)>,
    target: MaskTarget<'_>,
) -> (Option<Arc<Buf>>, Vec<[f32; MASK_TERMS]>) {
    let s = &*plan.settings;
    let list: Vec<_> = s.masks.iter().filter(|m| m.renders()).collect();
    let relit = lightcraft_pipeline::relight::masks(plan);
    if list.is_empty() && relit.is_empty() {
        return (None, Vec::new());
    }
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let cut = target.cut;
    let cut_n = w * cut.rows;
    let whole_cut = cut == Cut::whole(h);
    let stack = list.len() + relit.len();
    let keep = store.is_some() && !target.read_only;

    let mut guard = (!target.read_only).then(|| store.map(|(s, _)| s.lock())).flatten();
    let mut unkept = Inner::default();
    let (held, old, old_relit) = if target.read_only {
        let (old, old_relit) = read_only_kept(store, plan);
        (&mut unkept, old, old_relit)
    } else {
        let held = guard.as_deref_mut().unwrap_or(&mut unkept);
        let (old, old_relit) = take_writable_kept(held, store.map(|(_, src)| src), plan, whole_cut);
        (held, old, old_relit)
    };

    let planes: Option<Arc<Buf>> = if cut_n > 0 {
        let total = cut_n * stack + if img.prep.chroma.is_some() { 3 * cut_n } else { 0 };
        let buf = Arc::new(cx.zeroed(total));
        if let Some(ch) = &img.prep.chroma {
            cx.copy_range(ch, 3 * cut.y0 * w, &buf, cut_n * stack, 3 * cut_n);
        }
        fill_relit_cut(cx, &relit, &buf, list.len(), (w, h, cut), &old_relit);
        Some(buf)
    } else {
        None
    };

    let mut st = CutState {
        cut,
        whole_cut,
        keep,
        keys: AlphaKeys { geo: plan.geo, image: plan.lin_key },
        ev: s.light.exposure as f32,
        planes: planes.as_deref(),
        old: &old,
        held,
        comp_cut: None,
        comp_whole: None,
        used: Vec::new(),
    };
    for (mi, m) in list.iter().enumerate() {
        eval_one_mask(cx, img, plan, host, &mut st, (mi, m), target.patches.get(mi).copied().flatten());
    }
    let used = st.used;

    if !target.read_only && !crate::ctx::failed() {
        held.mattes = plan.mattes.clone();
        held.slots = with_earlier(used, old, plan.geo);
        if whole_cut
            && keep
            && let Some(p) = &planes
            && p.len.saturating_mul(4) <= lightcraft_pipeline::masks::KEPT_ALPHA_BYTES
        {
            held.relit = relit.iter().enumerate().map(|(k, e)| (Arc::downgrade(&e.alpha), p.clone(), (list.len() + k) * n)).collect();
        }
    }

    (planes, terms(plan, &list, &relit))
}

/// Answer `Want::MaskPlanes(ask)` directly from [`AlphaStore`] (reading back only the kept rows of
/// each requested mask, and evaluating only any missing requested mask in a single plane), without
/// building the full-frame mask stack for unrequested masks.
pub(crate) fn want_planes(
    cx: &mut Cx<'_>,
    img: &Images<'_>,
    plan: &Plan<'_>,
    host: &mut Host,
    store: Option<(&AlphaStore, &Arc<Rgb32f>)>,
    (source, keep): (usize, bool),
    ask: &PlanesAsk,
) -> PlanesOut {
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let signature = planes_signature(plan, source, ask.want);
    if ask.known == Some(signature) {
        return PlanesOut { signature, planes: None };
    }
    if n == 0 {
        return PlanesOut { signature, planes: Some(Vec::new()) };
    }

    let ev = plan.settings.light.exposure as f32;
    let keys = AlphaKeys { geo: plan.geo, image: plan.lin_key };

    // Snapshot matching kept alphas from `store` without mutating or evicting anything.
    let kept: Vec<Kept> = match store {
        Some((st, src)) => {
            let g = st.lock();
            let same_src = g.source.as_ref().is_some_and(|wk| std::ptr::eq(wk.as_ptr(), Arc::as_ptr(src)));
            let same_mattes = match (&g.mattes, &plan.mattes) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            };
            if same_src && same_mattes { g.slots.clone() } else { Vec::new() }
        }
        None => Vec::new(),
    };

    let mut out = Vec::new();
    let mut comp: Option<Buf> = None;
    let mut cpu_host: Option<(Rgb32f, Plane)> = None;
    let mut unkept = Inner::default();
    let mut new_kept: Vec<Kept> = Vec::new();

    for m in wanted(&plan.settings.masks, ask.want) {
        let mut plane = if m.renders() {
            let key = alpha_key(m, keys, ev);
            if let Some(k) = kept.iter().find(|k| k.key == key && k.plane == n) {
                let mut p = Plane::new(w, h);
                if k.buf.len > 0 {
                    let rows: Vec<f32> = cx.read(&k.buf, k.buf.len);
                    let end = (k.at + rows.len()).min(p.data.len());
                    if k.at < end {
                        p.data[k.at..end].copy_from_slice(&rows[..end - k.at]);
                    }
                }
                p
            } else {
                let tmp = cx.zeroed(n);
                let c = comp.get_or_insert_with(|| cx.gpu.buffer(n));
                let reach = evaluate(cx, img, plan, host, (&mut unkept, false), m, Target { cut: Cut::whole(h), dst: &tmp, at: 0, comp: c });
                let p = cx.read_plane(&tmp, w, h);
                // a costly mask (Refine Edges, a range, an AI part) is kept, so the view's render after this overlay job
                // reads it instead of evaluating it again
                if let Some(r) = note_and_rows(reach, h).filter(|_| keep && !new_kept.iter().any(|k| k.key == key)) {
                    let buf = if r.y0 == 0 && r.y1 == h { Arc::new(tmp) } else { Arc::new(r.cut(cx, &tmp, 0, w)) };
                    new_kept.push(Kept { key, geo: plan.geo, plane: n, at: r.y0 * w, buf });
                }
                p
            }
        } else {
            let (limg, llog) = cpu_host.get_or_insert_with(|| (cx.read_rgb(img.lin, w, h), cx.read_plane(&img.prep.log_l, w, h)));
            lightcraft_pipeline::masks::evaluate_one(m, &plan.frame, w, h, limg, llog, ev, plan.mattes.as_deref())
        };

        let amount = (m.adjust.amount / 100.0) as f32;
        if (amount - 1.0).abs() > 1e-6 {
            plane.data.iter_mut().for_each(|v| *v *= amount);
        }
        let out_plane = match plan.keep {
            Some(k) => plane.crop(k.x, k.y, k.w, k.h),
            None => plane,
        };
        out.push((m.id, out_plane));
    }

    if let Some((st, src)) = store.filter(|_| !new_kept.is_empty() && !crate::ctx::failed()) {
        let mut g = st.lock();
        let same_src = g.source.as_ref().is_some_and(|wk| std::ptr::eq(wk.as_ptr(), Arc::as_ptr(src)));
        if same_src && same_mattes(&g.mattes, &plan.mattes) {
            // (this frame's other alphas stay: the overlay job evaluated only the masks it shows)
            let (mut used, earlier): (Vec<Kept>, Vec<Kept>) =
                std::mem::take(&mut g.slots).into_iter().filter(|k| !new_kept.iter().any(|f| f.key == k.key)).partition(|k| k.geo == plan.geo);
            new_kept.append(&mut used);
            g.slots = with_earlier(new_kept, earlier, plan.geo);
        }
    }

    PlanesOut { signature, planes: Some(out) }
}
