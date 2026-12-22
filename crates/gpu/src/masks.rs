//! Mask evaluation on the device (`lightcraft_pipeline::masks`): each visible mask's alpha plane
//! and its effect terms.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lightcraft_develop::BrushStroke;
use lightcraft_pipeline::Plan;
use lightcraft_pipeline::finish::{MASK_TERMS, effect_terms_with};
use lightcraft_pipeline::geometry::Frame;
use lightcraft_pipeline::masks::grid::{PosGrid, Ramp};
use lightcraft_pipeline::masks::{
    AlphaKeys, BRUSH_ENTRIES, BrushCache, BrushCtx, MaskAlpha, Mattes, brush_base, brush_chain, brush_dabs, held_brush, note_stroke, rasterize_brush,
};
use lightcraft_raster::Rgb32f;

use crate::ctx::{Buf, groups1, groups2};
use crate::render::{Cx, Host, Prep, gaussian_at, map};

#[path = "masks/bands.rs"]
pub(crate) mod bands;
#[path = "masks/cut.rs"]
pub(crate) mod cut;

/// The alphas of the last render's masks and the brush parts they were built from, on the device: the
/// GPU twin of `lightcraft_pipeline::masks::AlphaCache`, kept next to the view's other stages. An
/// effect slider, the Amount or Exposure for a brush changes nothing a mask's alpha is built from, so no
/// costly mask is evaluated again (each kept alpha is copied into the render's stack of planes), and a
/// brush part extended by a stroke stamps only that stroke. Only alphas that cost more than one kernel pass to
/// make are kept, each in a buffer of its own: a brush's cut to the rows its strokes reach (issue #413).
#[derive(Default)]
pub(crate) struct AlphaStore {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// The source the alphas were evaluated on: a mask that reads the image (a range, Sky, Refine Edges, Auto Mask) keeps no
    /// alpha for another picture, whatever its settings say (`alpha_key`'s image half has no picture's identity). Weak: the
    /// store never keeps a photo alive, and a dropped source's address can't be taken again while this is held.
    source: Option<std::sync::Weak<Rgb32f>>,
    mattes: Option<Arc<Mattes>>,
    /// The alphas by key, with the frame (`plan.geo`) each was evaluated for.
    slots: Vec<Kept>,
    brushes: Vec<BrushPart>,
    /// The planes of brush parts with Auto Mask strokes, which the CPU stamps (they read the photo around each dab).
    cpu_brushes: BrushCache,
    /// The edges a stored selection follows (`masks::guide_plane` of the resampled photo) for the frame `plan.geo` keys.
    guide: Option<(u64, Arc<lightcraft_raster::Plane>)>,
    /// Fork (issue #376): Relight's planes the last render read, each at its place in that render's stack. The same plane
    /// back (the pipeline keeps the ones a drag leaves alone) is copied from there, not taken up from the host again.
    relit: Vec<Relit>,
    /// The photo's depth field (`field.depth_values()`) kept on the device for Depth Range masks, keyed by `depth.key`.
    depth: Option<(u64, Arc<Buf>)>,
}

/// One of [`Inner::relit`]: the plane (weak: held so its address names no other), the stack and where in it.
type Relit = (std::sync::Weak<MaskAlpha>, Arc<Buf>, usize);

/// A mask's alpha kept from a render, copied out of its stack of planes: the values of its plane (`plane` values, the
/// frame's size) from `at`, the rows outside which it is zero; every other value is zero (issue #413).
#[derive(Clone)]
struct Kept {
    key: u64,
    /// The frame (`plan.geo`) it was evaluated for.
    geo: u64,
    plane: usize,
    at: usize,
    buf: Arc<Buf>,
}

impl Kept {
    fn rows(&self, w: usize) -> Rows {
        if w == 0 || self.buf.len == 0 {
            return Rows::default();
        }
        let y0 = self.at / w;
        Rows { y0, y1: y0 + self.buf.len / w }
    }
}

/// A brush part's plane and the strokes it holds (`masks::brush_chain`): its rows `rows` (zero elsewhere).
#[derive(Clone)]
struct BrushPart {
    base: u64,
    /// The frame (`plan.geo`) it was stamped for.
    geo: u64,
    chain: Vec<u64>,
    rows: Rows,
    plane: Arc<Buf>,
}

/// Rows `y0..y1` of a frame; empty when `y0 >= y1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rows {
    pub y0: usize,
    pub y1: usize,
}

impl Rows {
    pub(crate) fn len(self) -> usize {
        self.y1.saturating_sub(self.y0)
    }

    pub(crate) fn union(self, o: Rows) -> Rows {
        match (self.len(), o.len()) {
            (0, _) => o,
            (_, 0) => self,
            _ => Rows { y0: self.y0.min(o.y0), y1: self.y1.max(o.y1) },
        }
    }

    pub(crate) fn overlap(self, cut: Cut) -> Rows {
        let y0 = self.y0.max(cut.y0);
        let y1 = self.y1.min(cut.end());
        if y0 < y1 { Rows { y0, y1 } } else { Rows::default() }
    }

    /// These rows of plane `at` (values) of `src`, a `w`-wide frame, as a buffer of their own (recorded).
    fn cut(self, cx: &mut Cx<'_>, src: &Buf, at: usize, w: usize) -> Buf {
        match w * self.len() {
            0 => cx.gpu.buffer(0),
            len => cx.slice(src, at + self.y0 * w, len),
        }
    }
}

/// Copy the rows of `src` (holding `src_rows` of a `w`-wide frame) that overlap `dst_cut` into
/// `dst` (whose plane starting at `dst_plane_off` holds `dst_cut`).
pub(crate) fn copy_rows_into_cut(cx: &mut Cx<'_>, src: &Buf, src_rows: Rows, dst: &Buf, dst_plane_off: usize, dst_cut: Cut, w: usize) {
    let ov = src_rows.overlap(dst_cut);
    if ov.len() > 0 && src.len > 0 {
        let src_off = (ov.y0 - src_rows.y0) * w;
        let dst_off = dst_plane_off + (ov.y0 - dst_cut.y0) * w;
        cx.copy_range(src, src_off, dst, dst_off, ov.len() * w);
    }
}

/// What a mask's alpha costs to make again and where it may be non-zero ([`evaluate`]): what a render with a store
/// keeps of it (issue #413).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// One kernel pass a part (gradients, luminance ranges; no Refine Edges): evaluated again, not kept.
    Cheap,
    /// Zero outside these rows (brush strokes the device stamped): kept as these rows.
    Rows(Rows),
    /// Anywhere: kept whole.
    Whole,
}

impl Reach {
    /// The reach of a mask whose parts so far reach `self`, after a part that reaches `part` joins with `op`.
    fn join(self, part: Reach, op: lightcraft_develop::MaskOp) -> Reach {
        use lightcraft_develop::MaskOp;
        match (self, part) {
            (Reach::Cheap, Reach::Cheap) => Reach::Cheap,
            // (`max`: non-zero where either is)
            (Reach::Rows(a), Reach::Rows(b)) if op == MaskOp::Add => Reach::Rows(a.union(b)),
            // (`a · (1 - b)`, `a · b`: zero where the mask so far is)
            (Reach::Rows(a), _) if op != MaskOp::Add => Reach::Rows(a),
            _ => Reach::Whole,
        }
    }
}

impl AlphaStore {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop everything.
    pub(crate) fn clear(&self) {
        *self.lock() = Inner::default();
    }

    /// Drop kept alphas and brush planes from frames other than `geo` when they exceed `keep_bytes`
    /// (preserving frame-independent `mattes`), so a pan between large zoom windows releases the
    /// old window's mask buffers before stage 1 allocates, while small windows still hit on pan-back.
    pub(crate) fn trim_other_geo(&self, geo: u64, keep_bytes: usize) {
        let mut g = self.lock();
        let slot_bytes: usize = g.slots.iter().filter(|k| k.geo != geo).map(|k| k.buf.len * 4).sum();
        let brush_bytes: usize = g.brushes.iter().filter(|p| p.geo != geo).map(|p| p.plane.len * 4).sum();
        if slot_bytes.saturating_add(brush_bytes) > keep_bytes {
            g.slots.retain(|k| k.geo == geo);
            g.brushes.retain(|p| p.geo == geo);
            g.cpu_brushes = BrushCache::default();
            if g.guide.as_ref().is_some_and(|(gg, _)| *gg != geo) {
                g.guide = None;
            }
        }
    }

    /// Host memory held (the planes of Auto Mask brush parts).
    pub(crate) fn host_bytes(&self) -> usize {
        self.lock().cpu_brushes.bytes()
    }

    /// Hand every device buffer held to `add` with its part (the caller counts each once: the alphas of a render share
    /// its stack).
    pub(crate) fn each(&self, mut add: impl FnMut(AlphaPart, &Arc<Buf>)) {
        let g = self.lock();
        // (the last render's alphas come first, then the ones of earlier frames)
        let current = g.slots.first().map(|k| k.geo);
        g.slots.iter().for_each(|k| add(if Some(k.geo) == current { AlphaPart::Current } else { AlphaPart::Other }, &k.buf));
        g.brushes.iter().for_each(|p| add(AlphaPart::Brush, &p.plane));
        if let Some((_, b)) = &g.depth {
            add(AlphaPart::Current, b);
        }
    }
}

/// Which of a view's kept alphas a device buffer is ([`AlphaStore::each`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AlphaPart {
    /// The last render's.
    Current,
    /// An earlier window's or scale's.
    Other,
    /// A brush part's plane.
    Brush,
}

/// Rows `y0..y0 + rows` of a render's `w × h` frame: what a mask is evaluated over (issue #406). A whole render's is
/// the whole frame; a band's ([`bands`]) is the band and its mask's reach around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    pub y0: usize,
    pub rows: usize,
}

impl Cut {
    pub(crate) fn whole(h: usize) -> Cut {
        Cut { y0: 0, rows: h }
    }

    pub(crate) fn end(self) -> usize {
        self.y0 + self.rows
    }

    pub(crate) fn to_rows(self) -> Rows {
        Rows { y0: self.y0, y1: self.end() }
    }

    /// Its rows of a plane of the whole frame, `w` wide.
    fn of(self, data: &[f32], w: usize) -> &[f32] {
        data.get(self.y0 * w..self.end() * w).unwrap_or(&[])
    }
}

/// The images a render's masks are evaluated on: its linear image, its resampled photo and the planes of `prep`.
pub(crate) struct Images<'a> {
    pub lin: &'a Buf,
    pub sampled: &'a Buf,
    pub prep: &'a Prep,
}

/// What a brush part is stamped against: rows `cut` of the frame, `w × h`.
struct BrushEnv<'a> {
    lin: &'a Buf,
    log_l: &'a Buf,
    frame: &'a Frame,
    w: usize,
    h: usize,
    cut: Cut,
    keys: AlphaKeys,
}

/// Stamp the un-inverted brush strokes `strokes` into a buffer holding ONLY the frame rows they
/// touch (`Rows`), extending any held prefix in `parts` without allocating a whole-frame plane.
/// Returns `None` when Auto Mask is present or a stroke's dabs exceed the device buffer limit.
fn brush_part_rows(cx: &mut Cx<'_>, env: &BrushEnv<'_>, strokes: &[BrushStroke], parts: &mut Vec<BrushPart>, keep: bool) -> Option<(Arc<Buf>, Rows)> {
    if strokes.iter().any(|s| s.auto_mask) {
        return None;
    }
    let base = brush_base(env.keys.geo, env.keys.image, false, env.w, env.h);
    let chain = brush_chain(strokes);
    let hit = parts
        .iter()
        .enumerate()
        .filter(|(_, e)| e.base == base && !e.chain.is_empty() && e.chain.len() <= chain.len() && chain.starts_with(&e.chain))
        .max_by_key(|(_, e)| e.chain.len())
        .map(|(i, _)| i);
    let (old, from) = match hit {
        Some(i) => {
            let e = parts.remove(i);
            parts.push(e.clone());
            if e.chain.len() == chain.len() {
                return Some((e.plane, e.rows));
            }
            let len = e.chain.len();
            (Some(e), len)
        }
        None => (None, 0),
    };
    // Pre-compute the row span of the strokes to stamp (and check dab buffer limits before allocating).
    let mut final_rows = old.as_ref().map_or(Rows::default(), |e| e.rows);
    for s in strokes.iter().skip(from) {
        let bd = brush_dabs(s, env.frame, env.w, env.h);
        if !dabs_fit(cx, bd.dabs.len()) {
            return None;
        }
        if let Some(r) = crate::dirty::masks::stroke_box(s, env.frame, env.w, env.h) {
            final_rows = final_rows.union(Rows { y0: r[1], y1: r[3] });
        }
    }
    if final_rows.len() == 0 {
        let empty = Arc::new(cx.gpu.buffer(0));
        if keep && !strokes.is_empty() && from < strokes.len() {
            parts.push(BrushPart { base, geo: env.keys.geo, chain, rows: final_rows, plane: empty.clone() });
            while parts.len() > BRUSH_ENTRIES {
                parts.remove(0);
            }
        }
        return Some((empty, final_rows));
    }
    let plane = cx.zeroed(env.w * final_rows.len());
    let mut rows = Rows::default();
    if let Some(e) = &old {
        if e.plane.len > 0 && e.rows.len() > 0 {
            cx.copy_range(&e.plane, 0, &plane, (e.rows.y0 - final_rows.y0) * env.w, e.plane.len);
        }
        rows = e.rows;
    }
    let row_env = BrushEnv { cut: Cut { y0: final_rows.y0, rows: final_rows.len() }, ..*env };
    for s in strokes.iter().skip(from) {
        if !stamp_stroke(cx, &row_env, s, &plane, &mut rows) {
            return None;
        }
    }
    let plane = Arc::new(plane);
    if keep && !strokes.is_empty() && from < strokes.len() {
        parts.push(BrushPart { base, geo: env.keys.geo, chain, rows: final_rows, plane: plane.clone() });
        while parts.len() > BRUSH_ENTRIES {
            parts.remove(0);
        }
    }
    Some((plane, final_rows))
}

/// The plane of brush strokes `strokes` on the device (`masks::brush`) over the rows `env.cut`, and the frame's rows
/// outside which it is zero before `inverted` turns it around, or `None` when the device can't hold their dabs (the CPU
/// rasterizes the part). Strokes that extend a part held in `parts` are stamped over a copy of its plane; the result is
/// kept there, cut to its rows, when `keep` (a render with a store: one that keeps nothing copies nothing). Parts with
/// Auto Mask strokes are not stamped here (`None`).
fn brush_part(
    cx: &mut Cx<'_>,
    env: &BrushEnv<'_>,
    strokes: &[BrushStroke],
    inverted: bool,
    parts: &mut Vec<BrushPart>,
    keep: bool,
) -> Option<(Buf, Rows)> {
    let n = env.w * env.cut.rows;
    if strokes.iter().any(|s| s.auto_mask) {
        return None;
    }
    let whole = env.cut == Cut::whole(env.h);
    let (plane, rows) = if keep || whole {
        let (full, rows) = brush_part_rows(cx, env, strokes, parts, keep)?;
        let out = cx.zeroed(n);
        copy_rows_into_cut(cx, &full, rows, &out, 0, env.cut, env.w);
        (out, rows)
    } else {
        // Banded export / full-size render (keeps nothing): stamp only `env.cut` directly.
        let plane = cx.zeroed(n);
        let mut rows = Rows::default();
        for s in strokes {
            if !stamp_stroke(cx, env, s, &plane, &mut rows) {
                return None;
            }
        }
        (plane, rows)
    };
    if inverted && n > 0 {
        // (the kernel's unused `c` binding is writable, so it can't be the unused read-only dummy as well)
        let unused = cx.gpu.buffer(1);
        cx.run("finalize", &[n as u32, 0, 0, 1, 1f32.to_bits()], &[None, None, None, Some(&unused), Some(&plane)], groups1(n));
    }
    Some((plane, rows))
}

/// A brush part with Auto Mask strokes, stamped on the CPU (they read the photo around each dab, `masks::auto_edge`)
/// with its planes kept in `cache`, so a new stroke stamps only that stroke; the rows `env.cut` of it uploaded.
/// `inverted`: the part is turned around.
fn auto_brush_part(cx: &mut Cx<'_>, host: &mut Host, env: &BrushEnv<'_>, strokes: &[BrushStroke], inverted: bool, cache: &mut BrushCache) -> Buf {
    let (w, h) = (env.w, env.h);
    let mut ctx = BrushCtx { cache, geo: env.keys.geo, image: env.keys.image };
    // (a part held whole needs no picture: the read-back is only for strokes to stamp)
    let mut v = match held_brush(strokes, w, h, &mut ctx) {
        Some(v) => v,
        None => {
            let img = host.lin.get_or_insert_with(|| Arc::new(cx.read_rgb(env.lin, w, h))).clone();
            let l = host.log_l.get_or_insert_with(|| Arc::new(cx.read_plane(env.log_l, w, h))).clone();
            rasterize_brush(strokes, env.frame, w, h, &img, &l, Some(&mut ctx))
        }
    };
    if inverted {
        v.data.iter_mut().for_each(|x| *x = 1.0 - *x);
    }
    cx.gpu.upload(env.cut.of(&v.data, w))
}

/// Whether `count` dabs fit a device buffer (five words a dab, pen pressure applied).
fn dabs_fit(cx: &Cx<'_>, count: usize) -> bool {
    count.checked_mul(5).is_some_and(|words| cx.gpu.fits(words))
}

/// Whether a part of mask `m` is evaluated on the CPU over the whole frame ([`evaluate`]): a shape with no kernel, Auto
/// Mask strokes, a gradient too sharp for the warp's position grid in `f32` ([`gradient`]), or a stroke with more dabs
/// than a device buffer holds ([`stamp_stroke`]).
fn on_cpu(cx: &Cx<'_>, plan: &Plan<'_>, m: &lightcraft_develop::Mask) -> bool {
    use lightcraft_develop::MaskShape;
    let (w, h) = (plan.w, plan.h);
    let mframe = plan.frame.for_mask(m.on_photo);
    let frame = &*mframe;
    let mut grid = None;
    m.components.iter().any(|c| match &c.shape {
        MaskShape::LuminanceRange { .. } | MaskShape::ColorRange { .. } => false,
        MaskShape::DepthRange { .. } => {
            plan.frame.for_mask(true).mask_warp().is_some() || plan.depth.as_ref().is_some_and(|d| !cx.gpu.fits(d.field.depth_values().len()))
        }
        MaskShape::Linear { start, end } => {
            let a = frame.norm_to_long(*start);
            let ramp = Ramp::linear(a, frame.norm_to_long(*end) - a);
            grid.get_or_insert_with(|| lightcraft_pipeline::masks::grid::pos_grid(frame, w, h)).as_deref().is_some_and(|g| !g.fits(&ramp, GRID_F32))
        }
        MaskShape::Radial { center, rx, ry, angle, feather, .. } => {
            let ramp = Ramp::radial(frame.norm_to_long(*center), *rx, *ry, *angle, *feather / 100.0);
            grid.get_or_insert_with(|| lightcraft_pipeline::masks::grid::pos_grid(frame, w, h)).as_deref().is_some_and(|g| !g.fits(&ramp, GRID_F32))
        }
        MaskShape::Brush { strokes } => strokes.iter().any(|s| s.auto_mask || !dabs_fit(cx, brush_dabs(s, frame, w, h).dabs.len())),
        _ => true,
    })
}

/// Stamp one stroke (not Auto Mask) into `plane` (the rows `env.cut`) inside its bounding box (the `stroke` kernel), and
/// add the box's rows in the frame to `rows` (the stroke writes nothing outside them).
fn stamp_stroke(cx: &mut Cx<'_>, env: &BrushEnv<'_>, s: &BrushStroke, plane: &Buf, rows: &mut Rows) -> bool {
    note_stroke();
    let (w, h) = (env.w, env.h);
    let bd = brush_dabs(s, env.frame, w, h);
    if bd.dabs.is_empty() {
        return true;
    }
    if !dabs_fit(cx, bd.dabs.len()) {
        return false;
    }
    let rmax = bd.r.max(0.5);
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for d in &bd.dabs {
        lo = [lo[0].min(d.x), lo[1].min(d.y)];
        hi = [hi[0].max(d.x), hi[1].max(d.y)];
    }
    let clamp = |v: f64, max: usize| v.clamp(0.0, max as f64) as usize;
    let (x0, x1) = (clamp((lo[0] - rmax).floor(), w), clamp((hi[0] + rmax).ceil(), w));
    let (y0, y1) = (clamp((lo[1] - rmax).floor(), h), clamp((hi[1] + rmax).ceil(), h));
    if x0 < x1 {
        *rows = rows.union(Rows { y0, y1 });
    }
    // the box's rows in the cut, from the first of the whole box's 16-row tiles there: each pixel is in the tile it is
    // in when the whole frame is stamped, which picks the same dabs in the same order
    let cut = env.cut;
    let (t0, y1) = (y0 + cut.y0.saturating_sub(y0) / 16 * 16, y1.min(cut.end()));
    if x0 >= x1 || y0 >= y1 || t0 >= y1 {
        return true;
    }
    let aux: Vec<f32> = bd
        .dabs
        .iter()
        .enumerate()
        .flat_map(|(k, d)| {
            let (r, hard, flow) = bd.dab(k);
            [d.x as f32, d.y as f32, r as f32, hard as f32, flow]
        })
        .collect();
    let aux = cx.gpu.upload(&aux);
    let mut p = vec![w as u32, cut.end() as u32, cut.y0 as u32, 0, 0, 0, 0, 0, 0, 0];
    p.extend([x0, t0, x1, y1, bd.dabs.len()].map(|v| v as u32));
    p.extend([bd.density.to_bits(), bd.erase as u32, bd.feather_by_stroke as u32, 0]);
    let grid = groups2(x1 - x0, y1 - t0, [16, 16]);
    cx.run("stroke", &p, &[Some(env.lin), Some(env.log_l), Some(&aux), Some(plane), None], grid);
    true
}

/// The blurred coefficients of the cross guided filter (`masks::guided_cross`) of `p` steered by `guide`, both `w × h` cuts of a
/// frame (`whole`: its size and the cut's first row, as `gaussian_at`): interleaved (a, b), the model `q = a · guide + b`.
#[allow(clippy::too_many_arguments)]
fn guided_ab(cx: &mut Cx<'_>, guide: &Buf, p: &Buf, (w, h): (usize, usize), whole: ((usize, usize), usize), sigma: f32, eps: f32) -> Buf {
    let n = w * h;
    let (m0, m1) = (cx.gpu.buffer(2 * n), cx.gpu.buffer(2 * n));
    map(cx, "xguided_pre", n, &[0], [Some(guide), Some(p), None], &m0);
    map(cx, "xguided_pre", n, &[1], [Some(guide), Some(p), None], &m1);
    let (b0, b1) = (gaussian_at(cx, &m0, (w, h), 2, sigma, whole), gaussian_at(cx, &m1, (w, h), 2, sigma, whole));
    let ab = cx.gpu.buffer(2 * n);
    map(cx, "xguided_ab", n, &[eps.to_bits()], [Some(&b0), Some(&b1), None], &ab);
    gaussian_at(cx, &ab, (w, h), 2, sigma, whole)
}

/// Cross guided filter (`masks::guided_cross`) of `p` steered by `guide`, with `p` moved towards it by `mix` (Refine Edges):
/// both the rows `cut` of a `w × h` frame. Its rows farther than [`bands::guided_reach`] from a cut's edge inside the
/// frame are the whole frame's, bit for bit.
#[allow(clippy::too_many_arguments)]
fn guided_cross(cx: &mut Cx<'_>, guide: &Buf, p: &Buf, (w, h): (usize, usize), cut: Cut, sigma: f32, eps: f32, mix: f32) -> Buf {
    let n = w * cut.rows;
    let ab = guided_ab(cx, guide, p, (w, cut.rows), ((w, h), cut.y0), sigma, eps);
    let q = cx.gpu.buffer(n);
    map(cx, "xguided_apply", n, &[1, mix.to_bits()], [Some(guide), Some(&ab), Some(p)], &q);
    q
}

/// 3-channel colour guided filter (`masks::guided_color`) of `p` steered by the perceptual guide of
/// linear RGB `lin`, with `p` moved towards it by `mix` (Refine Edges): `lin` is the whole frame's
/// linear RGB, `p` is the rows `cut` of the `w × h` frame. Its rows farther than
/// [`bands::guided_reach`] from a cut's edge inside the frame are the whole frame's, bit for bit.
fn guided_color(cx: &mut Cx<'_>, lin: &Buf, p: &Buf, (w, h): (usize, usize), cut: Cut, (sigma, eps, mix): (f32, f32, f32)) -> Buf {
    let n = w * cut.rows;
    let whole = ((w, h), cut.y0);
    let lin_cut;
    let src_lin = if cut == Cut::whole(h) {
        lin
    } else {
        lin_cut = cx.slice(lin, 3 * cut.y0 * w, 3 * n);
        &lin_cut
    };
    let (gi, ip) = (cx.gpu.buffer(3 * n), cx.gpu.buffer(3 * n));
    cx.run("cguided_pre", &[n as u32, 0], &[Some(src_lin), Some(p), None, None, None, Some(&gi), Some(&ip)], groups1(n));
    let mi = gaussian_at(cx, &gi, (w, cut.rows), 3, sigma, whole);
    let mip = gaussian_at(cx, &ip, (w, cut.rows), 3, sigma, whole);
    drop(ip);
    let mp = gaussian_at(cx, p, (w, cut.rows), 1, sigma, whole);
    let (ii_d, ii_o) = (cx.gpu.buffer(3 * n), cx.gpu.buffer(3 * n));
    cx.run("cguided_pre", &[n as u32, 1], &[Some(&gi), None, None, None, None, Some(&ii_d), Some(&ii_o)], groups1(n));
    let mii_d = gaussian_at(cx, &ii_d, (w, cut.rows), 3, sigma, whole);
    drop(ii_d);
    let mii_o = gaussian_at(cx, &ii_o, (w, cut.rows), 3, sigma, whole);
    drop(ii_o);
    // (b and Refine Edges' reach, interleaved: `masks::refine_reach`)
    let (a, b) = (cx.gpu.buffer(3 * n), cx.gpu.buffer(2 * n));
    cx.run("cguided_ab", &[n as u32, eps.to_bits()], &[Some(&mi), Some(&mp), Some(&mip), Some(&mii_d), Some(&mii_o), Some(&a), Some(&b)], groups1(n));
    drop((mi, mp, mip, mii_d, mii_o));
    let ma = gaussian_at(cx, &a, (w, cut.rows), 3, sigma, whole);
    drop(a);
    let mb = gaussian_at(cx, &b, (w, cut.rows), 2, sigma, whole);
    drop(b);
    let near = gaussian_at(cx, p, (w, cut.rows), 1, lightcraft_pipeline::masks::refine_band(sigma), whole);
    let q = cx.gpu.buffer(n);
    let unused = cx.gpu.buffer(1);
    cx.run(
        "cguided_apply",
        &[n as u32, mix.to_bits()],
        &[Some(&gi), Some(p), Some(&ma), Some(&mb), Some(&near), Some(&q), Some(&unused)],
        groups1(n),
    );
    q
}

/// How far the `shape` kernel's grid positions may be from the CPU's (long-edge units): a few `f32` roundings of
/// values up to about 2.
const GRID_F32: f64 = 5e-7;

/// Finish a gradient's `shape` parameters `p` (kinds 0 and 1, filled up to their own): without a warp (`grid` `None`)
/// its positions are the affine's; through one they come from the position grid, its points in `aux`. `false` when
/// the grid's positions in `f32` are not close enough for `ramp` (a very sharp gradient): the CPU evaluates it.
fn gradient(p: &mut Vec<u32>, aux: &mut Vec<f32>, grid: Option<&PosGrid>, ramp: &Ramp) -> bool {
    // (P[18] says whether there is a grid; P[19..25] find a pixel's cell in it)
    p.resize(18, 0);
    let Some(g) = grid else {
        p.extend([0; 7]);
        return true;
    };
    if !g.fits(ramp, GRID_F32) {
        return false;
    }
    let (pts, table) = g.gpu_table();
    p.push(1);
    p.extend(table);
    *aux = pts;
    true
}

/// The alphas a render of frame `geo` kept, and after them the ones of earlier windows and scales in `old` (most recent
/// first) up to [`lightcraft_pipeline::masks::KEPT_ALPHAS`] and [`lightcraft_pipeline::masks::KEPT_ALPHA_BYTES`]: a pan
/// back or a zoom to a scale seen before finds its masks (issue #175). Of this frame only the alphas the render used are
/// looked up again (an edited mask's earlier alpha goes); this render's are kept whatever their size, and count against
/// the bytes.
fn with_earlier(used: Vec<Kept>, old: Vec<Kept>, geo: u64) -> Vec<Kept> {
    let mut bytes = used.iter().map(|k| k.buf.len * 4).fold(0usize, usize::saturating_add);
    let mut kept = used;
    for k in old {
        if kept.len() >= lightcraft_pipeline::masks::KEPT_ALPHAS {
            break;
        }
        if k.geo == geo || kept.iter().any(|q| q.key == k.key) {
            continue;
        }
        let cost = k.buf.len * 4;
        if bytes.saturating_add(cost) > lightcraft_pipeline::masks::KEPT_ALPHA_BYTES {
            continue;
        }
        bytes += cost;
        kept.push(k);
    }
    kept
}

/// Refine Edges' sigma (px) at setting `refine` (0..100) on a `w × h` frame.
pub(crate) fn refine_sigma(frame: &Frame, (w, h): (usize, usize), refine: f64) -> f32 {
    lightcraft_pipeline::masks::refine_sigma(frame, w, h, refine)
}

/// `log_l`'s rows `cut` of a `w × h` frame: the plane itself for the whole frame, else cut into `slot` once.
fn guide_rows<'b>(cx: &mut Cx<'_>, log_l: &'b Buf, (w, h): (usize, usize), cut: Cut, slot: &'b mut Option<Buf>) -> &'b Buf {
    if cut == Cut::whole(h) {
        return log_l;
    }
    slot.get_or_insert_with(|| cx.slice(log_l, cut.y0 * w, w * cut.rows))
}

/// The alpha of a shape the CPU evaluated over the whole frame (`v`), its rows `cut` uploaded; turned around when
/// `inverted`.
fn upload_cut(cx: &mut Cx<'_>, mut v: lightcraft_raster::Plane, inverted: bool, cut: Cut) -> Buf {
    if inverted {
        v.data.iter_mut().for_each(|x| *x = 1.0 - *x);
    }
    cx.gpu.upload(cut.of(&v.data, v.width))
}

/// Where [`evaluate`] puts a mask's alpha: plane `at` of `dst` (planes of the rows `cut` of the frame), with `comp` for
/// one part at a time (a plane of the cut's size).
struct Target<'b> {
    cut: Cut,
    dst: &'b Buf,
    at: usize,
    comp: &'b Buf,
}

/// Evaluate mask `m` (`lightcraft_pipeline::masks::evaluate_one`) over the rows `to.cut` of the frame into its target:
/// its parts combined, then Refine Edges (before its invert and Amount, which the finish stage applies). Parts with no
/// kernel are evaluated on the CPU over the whole frame ([`on_cpu`]), and their rows `cut` uploaded. `keep`: a brush part
/// stamped here may be kept in `held` for the next render (one with a store). What its alpha costs to make again, and
/// where it may be non-zero.
fn evaluate(
    cx: &mut Cx<'_>,
    img: &Images<'_>,
    plan: &Plan<'_>,
    host: &mut Host,
    (held, keep): (&mut Inner, bool),
    m: &lightcraft_develop::Mask,
    to: Target<'_>,
) -> Reach {
    let Target { cut, dst, at, comp } = to;
    use lightcraft_develop::{MaskOp, MaskShape};
    let (lin, prep) = (img.lin, img.prep);
    let (w, h) = (plan.w, plan.h);
    let n = w * cut.rows;
    let ev = plan.settings.light.exposure as f32;
    let keys = plan.alpha_keys();
    let long = plan.frame.ow.max(plan.frame.oh);
    let [a, b, c, d, e, f] = plan.frame.out_to_norm(w, h).0;
    let (kx, ky) = (plan.frame.ow / long, plan.frame.oh / long);
    let aff = [a * kx, b * ky, c * kx, d * ky, e * kx, f * ky].map(|v| (v as f32).to_bits());
    // the edge-aware filters' guide, cut to the rows when first needed
    let mut guide_cut: Option<Buf> = None;
    // its coordinates on the photo before the warp (`masks::evaluate_one`): through a lens or perspective warp
    // the gradients read their positions from the frame's position grid (`masks::grid`)
    let mframe = plan.frame.for_mask(m.on_photo);
    let frame = &*mframe;
    let gradients = m.components.iter().any(|c| matches!(c.shape, MaskShape::Linear { .. } | MaskShape::Radial { .. }));
    let grid = gradients.then(|| lightcraft_pipeline::masks::grid::pos_grid(frame, w, h)).flatten();
    let mut first = true;
    let mut reach = Reach::Cheap;
    for part in &m.components {
        // Invert Mask turns the base part around (see `lightcraft_pipeline::masks::evaluate_one`)
        let inverted = part.invert != (first && m.invert);
        let op = match part.op {
            _ if first => 0u32,
            MaskOp::Add => 1,
            MaskOp::Subtract => 2,
            MaskOp::Intersect => 3,
        };
        let base = first;
        first = false;
        let mut p = vec![w as u32, cut.rows as u32, 0, inverted as u32];
        p.extend_from_slice(&aff);
        let f32s = |v: &[f64]| v.iter().map(|x| (*x as f32).to_bits()).collect::<Vec<u32>>();
        let mut aux: Vec<f32> = Vec::new();
        let mut depth_buf: Option<Arc<Buf>> = None;
        let mut own: Option<Buf> = None;
        let mut stamped: Option<Rows> = None;
        let mut smooth: Option<f32> = None;
        let kind = match &part.shape {
            MaskShape::Linear { start, end } => {
                let (a, b) = (frame.norm_to_long(*start), frame.norm_to_long(*end));
                let d = b - a;
                p.extend(f32s(&[a.x, a.y, d.x, d.y, d.dot(d).max(1e-12)]));
                gradient(&mut p, &mut aux, grid.as_deref(), &Ramp::linear(a, d)).then_some(0)
            }
            MaskShape::Radial { center, rx, ry, angle, feather, invert } => {
                let c = frame.norm_to_long(*center);
                let (sn, co) = (-angle.to_radians()).sin_cos();
                p.extend(f32s(&[c.x, c.y, co, sn, rx.max(1e-6), ry.max(1e-6), (*feather / 100.0).clamp(0.0, 1.0)]));
                p.push(*invert as u32);
                gradient(&mut p, &mut aux, grid.as_deref(), &Ramp::radial(c, *rx, *ry, *angle, *feather / 100.0)).then_some(1)
            }
            MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
                p.extend(f32s(&[*lo, *hi, lo_feather.max(1e-3), hi_feather.max(1e-3)]));
                p.push(ev.to_bits());
                Some(2)
            }
            MaskShape::ColorRange { samples, refine, tuning } => {
                use lightcraft_pipeline::masks::color_range;
                if let Some(t) = tuning {
                    let keys = color_range::match_keys(samples, *refine, *t);
                    p.extend([0u32, ev.exp2().to_bits(), keys.len() as u32, 1u32]);
                    aux.extend(keys.iter().flatten());
                    smooth = (!keys.is_empty()).then(|| color_range::smooth_sigma(frame, w, h));
                } else {
                    let tol = color_range::color_range_tolerance(*refine);
                    // (as the CPU: at most `MAX_COLOR_RANGE_SAMPLES`, cost is pixels x samples; no sample, nothing selected)
                    let keys = color_range::keys(samples);
                    p.extend([tol.to_bits(), ev.exp2().to_bits(), keys.len() as u32, 0u32]);
                    aux.extend(keys.iter().flatten());
                    // then smoothed along the photo's edges, as on the CPU (`color_range::fill`)
                    smooth = (!keys.is_empty()).then(|| color_range::smooth_sigma(frame, w, h));
                }
                Some(3)
            }
            MaskShape::DepthRange { .. } => {
                let dframe = plan.frame.for_mask(true);
                if dframe.mask_warp().is_none() && plan.depth.as_ref().is_none_or(|d| cx.gpu.fits(d.field.depth_values().len())) {
                    let [a, b, c, d, e, f] = dframe.out_to_norm(w, h).0;
                    let norm_aff = [a, b, c, d, e, f].map(|v| (v as f32).to_bits());
                    p[4..10].copy_from_slice(&norm_aff);
                    let (lo, hi, lf, hf) = part.shape.depth_range_params().unwrap_or((0.0, 1.0, 0.0, 0.0));
                    p.extend(f32s(&[lo, hi, lf, hf]));
                    if let Some(depth) = &plan.depth {
                        let field = &depth.field;
                        p.push(field.near.to_bits());
                        p.push(field.far.to_bits());
                        p.push(field.width as u32);
                        p.push(field.height as u32);
                        let buf = match &held.depth {
                            Some((k, b)) if *k == depth.key => b.clone(),
                            _ => {
                                let b = Arc::new(cx.gpu.upload(field.depth_values()));
                                if keep {
                                    held.depth = Some((depth.key, b.clone()));
                                }
                                b
                            }
                        };
                        depth_buf = Some(buf);
                    } else {
                        p.extend([0u32, 0u32, 0u32, 0u32]);
                    }
                    Some(4)
                } else {
                    None
                }
            }
            MaskShape::Brush { strokes } => {
                // (None: the device can't hold the dabs, and the CPU rasterizes the part)
                let env = BrushEnv { lin, log_l: &prep.log_l, frame, w, h, cut, keys };
                own = if strokes.iter().any(|s| s.auto_mask) {
                    Some(auto_brush_part(cx, host, &env, strokes, inverted, &mut held.cpu_brushes))
                } else {
                    brush_part(cx, &env, strokes, inverted, &mut held.brushes, keep).map(|(plane, rows)| {
                        stamped = (!inverted).then_some(rows);
                        plane
                    })
                };
                None
            }
            _ => None,
        };
        // a shape with no kernel that reads no pixel of the image (the source has a matte for it) needs no read-back
        let unread = kind.is_none()
            && own.is_none()
            && !lightcraft_pipeline::masks::uses_guide(&part.shape)
            && !matches!(part.shape, MaskShape::DepthRange { .. } | MaskShape::Linear { .. } | MaskShape::Radial { .. });
        let free =
            unread.then(|| lightcraft_pipeline::masks::shape_alpha_without_guide(&part.shape, frame, w, h, ev, plan.mattes.as_deref())).flatten();
        let plane = match kind {
            _ if own.is_some() => own,
            _ if free.is_some() => free.map(|v| upload_cut(cx, v, inverted, cut)),
            Some(k) => {
                p[2] = k;
                // (the kernel reads the frame's pixels and writes the cut's: P[25] is the cut's first row)
                p.resize(25, 0);
                p.push(cut.y0 as u32);
                let uploaded_aux = (!aux.is_empty()).then(|| cx.gpu.upload(&aux));
                let aux_ref = depth_buf.as_deref().or(uploaded_aux.as_ref());
                cx.run("shape", &p, &[Some(lin), Some(&prep.log_l), aux_ref, Some(comp), Some(dst)], groups2(w, cut.rows, [16, 16]));
                // (the filter turns with an inverted part: smoothing `1 - c` gives `1 -` the smoothed `c`)
                smooth.map(|sigma| {
                    let g = guide_rows(cx, &prep.log_l, (w, h), cut, &mut guide_cut);
                    guided_cross(cx, g, comp, (w, h), cut, sigma, lightcraft_pipeline::masks::color_range::SMOOTH_EPS, 1.0)
                })
            }
            None if lightcraft_pipeline::masks::uses_guide(&part.shape) => {
                // a stored selection, on the CPU: it follows the resampled photo's edges (made once per frame and kept), and
                // reads nothing of the edited photo (issue #175)
                if held.guide.as_ref().is_none_or(|(geo, g)| *geo != plan.geo || (g.width, g.height) != (w, h)) {
                    let img = cx.read_rgb(img.sampled, w, h);
                    held.guide = Some((plan.geo, Arc::new(lightcraft_pipeline::masks::guide_plane(&img))));
                }
                let guide = held.guide.as_ref().map(|(_, g)| g.clone());
                let (img, l) = (Rgb32f::new(0, 0), lightcraft_raster::Plane::new(0, 0));
                let v = lightcraft_pipeline::masks::shape_alpha_guided(
                    &part.shape,
                    frame,
                    w,
                    h,
                    (&img, &l, guide.as_deref()),
                    ev,
                    plan.mattes.as_deref(),
                );
                Some(upload_cut(cx, v, inverted, cut))
            }
            None if matches!(part.shape, MaskShape::Linear { .. } | MaskShape::Radial { .. }) => {
                // a gradient too sharp for the grid's positions in `f32` (`gradient`): on the CPU, which reads no
                // pixel of the image for it
                let (img, l) = (Rgb32f::new(0, 0), lightcraft_raster::Plane::new(0, 0));
                let v = lightcraft_pipeline::masks::shape_alpha(&part.shape, frame, w, h, &img, &l, ev, plan.mattes.as_deref());
                Some(upload_cut(cx, v, inverted, cut))
            }
            None => {
                // no kernel: evaluate on the CPU
                let img = host.lin.get_or_insert_with(|| Arc::new(cx.read_rgb(lin, w, h))).clone();
                let l = host.log_l.get_or_insert_with(|| Arc::new(cx.read_plane(&prep.log_l, w, h))).clone();
                let v = lightcraft_pipeline::masks::shape_alpha_with_depth(
                    &part.shape,
                    frame,
                    w,
                    h,
                    &img,
                    &l,
                    ev,
                    plan.mattes.as_deref(),
                    plan.depth.as_ref().map(|d| d.field.as_ref()),
                );
                Some(upload_cut(cx, v, inverted, cut))
            }
        };
        // (gradients and luminance ranges are one `shape` pass; a colour range is smoothed)
        let part_reach = match (stamped, kind) {
            (Some(rows), _) => Reach::Rows(rows),
            (None, Some(0..=2)) if plane.is_none() => Reach::Cheap,
            _ => Reach::Whole,
        };
        reach = if base { part_reach } else { reach.join(part_reach, part.op) };
        let cbuf = plane.as_ref().unwrap_or(comp);
        let k = [n as u32, 0, at as u32, op];
        cx.run("combine", &k, &[None, None, None, Some(cbuf), Some(dst)], groups1(n));
    }
    if m.refine > 0.0 {
        // (the guided filter spreads the alpha)
        reach = Reach::Whole;
        // Refine Edges (`masks::evaluate_one`): 3-channel colour guided filter over the combined
        // alpha, before the mask's invert and amount
        let plane = cx.slice(dst, at * n, n);
        let sigma = refine_sigma(frame, (w, h), m.refine);
        let mix = lightcraft_pipeline::masks::refine_mix(m.refine);
        let refined = guided_color(cx, lin, &plane, (w, h), cut, (sigma, lightcraft_pipeline::masks::REFINE_EPS, mix));
        cx.copy_into(&refined, dst, at * n);
    }
    reach
}

/// The adjustment terms of the masks `list` and Relight's `relit`, in the order of their planes.
pub(crate) fn terms(plan: &Plan<'_>, list: &[&lightcraft_develop::Mask], relit: &[lightcraft_pipeline::masks::Evaluated]) -> Vec<[f32; MASK_TERMS]> {
    list.iter()
        .map(|m| {
            let r = plan.recolor.iter().find(|(id, _)| *id == m.id).map(|(_, r)| r);
            effect_terms_with(&m.adjust, (m.adjust.amount / 100.0) as f32, r)
        })
        .chain(relit.iter().map(|e| effect_terms_with(&e.adjust, e.amount, None)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lightcraft_develop::{BrushStroke, DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    use lightcraft_pipeline::{RenderRequest, SourceInfo, StageCache};
    use lightcraft_raster::Rgb32f;

    thread_local! {
        /// Relight planes this thread took up from the host.
        pub(super) static UPLOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Issue #376: dragging a light under water takes up only the light's own planes again, and the render is the same
    /// as one that takes up everything.
    #[test]
    fn a_drag_under_water_takes_up_only_the_lights_planes_again() {
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let src: Arc<Rgb32f> = Arc::new(lightcraft_scenes::demo_library()[0].render(480, 320));
        let (fw, fh) = (120, 80);
        let lz = (0..fw * fh).map(|i| 0.6 * ((i % fw) as f32 / fw as f32)).collect();
        let field = Arc::new(lightcraft_relight::Field::from_parts(fw, fh, lz, vec![-2.0; fw * fh]).unwrap());
        let relight = Some(lightcraft_pipeline::relight::Input { field, key: 376 });
        let info = SourceInfo { raw: true, relight, ..Default::default() };
        let mut s = DevelopSettings::default();
        for (id, v) in [("relight.amount", 80.0), ("relight.x", 0.3), ("relight.water", 70.0), ("relight.waterTint", 40.0)] {
            assert!(lightcraft_develop::relight::set(&mut s, id, v), "{id}");
        }
        let (req, cache) = (RenderRequest::fit(480, 480), StageCache::default());
        let uploads = |s: &DevelopSettings| {
            let before = UPLOADS.with(std::cell::Cell::get);
            let image = crate::render(&src, &info, s, &req, Some(&cache)).expect("gpu").image;
            (UPLOADS.with(std::cell::Cell::get) - before, image)
        };
        let (first, _) = uploads(&s);
        assert!(lightcraft_develop::relight::set(&mut s, "relight.x", 0.7));
        let (moved, image) = uploads(&s);
        // (the light's own are at most six: brighter, darker and four colours; the water's are more)
        assert!(moved <= 6 && first >= moved + 4, "{first} planes at first, {moved} after the light moved");
        let fresh = crate::render(&src, &info, &s, &req, None).expect("gpu").image;
        assert_eq!(image.data, fresh.data, "a render with kept planes differs");
    }

    /// A render keeps only the alphas that cost more than one pass to make again (issue #413): no gradient's, and a
    /// brush's (and its brush part) as the rows its stroke reaches, so a view of many masks holds a fraction of a plane
    /// each. A slider tick afterwards reuses the brush's rows and draws what a render that keeps nothing draws.
    #[test]
    fn a_render_keeps_only_costly_alphas_cut_to_their_rows() {
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let src = Arc::new(lightcraft_scenes::demo_library()[0].render(480, 320));
        let stroke = BrushStroke { points: vec![Point::new(0.2, 0.3), Point::new(0.6, 0.35)].into(), size: 0.05, ..Default::default() };
        let shapes = [
            MaskShape::Radial { center: Point::new(0.5, 0.45), rx: 0.3, ry: 0.2, angle: 0.0, feather: 50.0, invert: false },
            MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(0.0, 0.5) },
            MaskShape::Brush { strokes: vec![stroke] },
        ];
        let masks = (1..=3u32)
            .zip(shapes)
            .map(|(id, shape)| Mask {
                id,
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
                adjust: LocalAdjustments { exposure: 0.5, ..Default::default() },
                ..Default::default()
            })
            .collect();
        let mut s = DevelopSettings { masks, ..Default::default() };
        let (info, req, cache) = (SourceInfo { raw: true, ..Default::default() }, RenderRequest::fit(480, 480), StageCache::default());
        for tick in 0..2 {
            let kept = crate::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
            let stages = cache.peek_extension::<crate::GpuStages>().expect("stages");
            let held = stages.alphas().lock();
            assert_eq!(held.slots.len(), 1, "tick {tick}: the brush's alpha only");
            let k = &held.slots[0];
            assert!(k.buf.len > 0 && k.buf.len < k.plane / 2, "tick {tick}: the brush's rows, not its plane");
            assert!(held.brushes.iter().all(|p| p.plane.len == k.buf.len), "tick {tick}: the brush part cut to the same rows");
            drop(held);
            let fresh = crate::render(&src, &info, &s, &req, None).expect("gpu");
            assert!(kept.image.data == fresh.image.data, "tick {tick}: the kept rows draw what the whole plane draws");
            s.masks[0].adjust.exposure += 0.25;
        }
    }

    /// GPU and CPU render a Depth Range mask identically (including feather, invert and Refine Edges).
    #[test]
    fn depth_range_gpu_matches_cpu_with_feather_invert_and_refine() {
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let src = Arc::new(lightcraft_scenes::demo_library()[0].render(320, 214));
        let (fw, fh) = (160usize, 107usize);
        let lz: Vec<f32> = (0..fw * fh).map(|i| (i % fw) as f32 / (fw - 1) as f32).collect();
        let field = Arc::new(lightcraft_relight::Field::from_parts(fw, fh, lz, vec![0.0; fw * fh]).unwrap());
        let info = SourceInfo { raw: true, relight: Some(lightcraft_pipeline::relight::Input { field, key: 777 }), ..Default::default() };
        let req = RenderRequest::fit(320, 320);

        for (invert, refine) in [(false, 0.0), (true, 40.0)] {
            let s = DevelopSettings {
                masks: vec![Mask {
                    id: 1,
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::depth_range(0.2, 0.6, 0.1, 0.15),
                    }],
                    invert,
                    refine,
                    adjust: LocalAdjustments { exposure: 1.2, saturation: -40.0, ..Default::default() },
                    ..Default::default()
                }],
                ..Default::default()
            };
            let cpu = lightcraft_pipeline::render(&src, &info, &s, &req).image;
            let gpu = crate::render(&src, &info, &s, &req, None).expect("gpu").image;
            assert_eq!((cpu.width, cpu.height), (gpu.width, gpu.height));
            let max_diff = cpu.data.iter().zip(&gpu.data).flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c]))).max().unwrap_or(0);
            assert!(max_diff <= 2, "invert={invert} refine={refine}: max channel diff {max_diff}");
        }
    }
}
