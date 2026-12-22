//! Mask evaluation: each mask becomes an alpha plane at output resolution.
//!
//! Shapes are defined in normalized oriented-image coordinates; sizes are in "long-edge units".
//! Components combine with Add (max), Subtract (a·(1−c)) and Intersect (a·c).
//!
//! AI shapes (Sky, Subject, Background, People) use the segmentation [`Mattes`] the source carries
//! (DNG semantic masks, e.g. iPhone ProRAW's) when it has a matching one, else a heuristic.

use lightcraft_develop::{BrushStroke, LocalAdjustments, Mask, MaskOp, MaskShape, SegMask};
use lightcraft_geom::{Orientation, Point};
use lightcraft_raster::{Image, Plane, Rgb32f};
use std::sync::Arc;

use crate::for_rows;
use crate::geometry::Frame;

mod alpha;
mod auto_edge;
mod brush;
pub mod color_range;
pub mod grid;
mod key;
mod people;
mod planes;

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

/// What an embedded segmentation matte selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatteKind {
    Sky,
    /// A whole person (all people in the photo).
    Person,
    Skin,
    Hair,
    Teeth,
    Glasses,
}

impl MatteKind {
    /// A stable code for serialization (e.g. a smart preview's stored mattes); never renumber.
    pub fn code(self) -> u8 {
        match self {
            MatteKind::Sky => 0,
            MatteKind::Person => 1,
            MatteKind::Skin => 2,
            MatteKind::Hair => 3,
            MatteKind::Teeth => 4,
            MatteKind::Glasses => 5,
        }
    }

    /// [`MatteKind::code`]'s inverse (`None` for a code this build doesn't know).
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(MatteKind::Sky),
            1 => Some(MatteKind::Person),
            2 => Some(MatteKind::Skin),
            3 => Some(MatteKind::Hair),
            4 => Some(MatteKind::Teeth),
            5 => Some(MatteKind::Glasses),
            _ => None,
        }
    }
}

/// Segmentation mattes that came with the source: 0..255 alpha planes, each covering the whole
/// (EXIF-oriented) source image at its own resolution. Several mattes of one kind (e.g. one per
/// person) are combined with max.
#[derive(Clone, Default, PartialEq)]
pub struct Mattes {
    mattes: Vec<(MatteKind, Image<u8>)>,
}

impl std::fmt::Debug for Mattes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.mattes.iter().map(|(k, m)| (k, m.width, m.height))).finish()
    }
}

impl Mattes {
    /// Add a matte (empty ones are ignored).
    pub fn push(&mut self, kind: MatteKind, matte: Image<u8>) {
        if matte.width > 0 && matte.height > 0 && matte.data.len() == matte.width * matte.height {
            self.mattes.push((kind, matte));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.mattes.is_empty()
    }

    /// Memory held (bytes).
    pub fn bytes(&self) -> usize {
        self.mattes.iter().map(|(_, m)| m.data.len()).sum()
    }

    /// The stored mattes, in insertion order (kind and plane), e.g. for storing them with a
    /// photo's proxy source.
    pub fn iter(&self) -> impl Iterator<Item = (MatteKind, &Image<u8>)> {
        self.mattes.iter().map(|(k, m)| (*k, m))
    }

    fn of(&self, kinds: &[MatteKind]) -> Vec<&Image<u8>> {
        self.mattes.iter().filter(|(k, _)| kinds.contains(k)).map(|(_, m)| m).collect()
    }

    /// Whether a mask of the photo's Subject comes from these mattes (a person, or a person's
    /// parts) rather than from the saliency heuristic.
    pub fn selects_subject(&self) -> bool {
        !self.for_shape(&MaskShape::subject()).is_empty()
    }

    /// The mattes a shape uses instead of its heuristic (empty: none fits).
    fn for_shape(&self, shape: &MaskShape) -> Vec<&Image<u8>> {
        use MatteKind::*;
        // the whole person: a person matte, else the union of the parts
        let person = || {
            let p = self.of(&[Person]);
            if p.is_empty() { self.of(&[Skin, Hair, Teeth, Glasses]) } else { p }
        };
        match shape {
            MaskShape::Sky { .. } => self.of(&[Sky]),
            // Background is the person matte turned around ([`shape_alpha`])
            MaskShape::Subject { .. } | MaskShape::Background { .. } => person(),
            // (fork, `fork/select-people.md`: a part the people parser drew keeps its own selection)
            MaskShape::People { seg, detail, .. } if seg.is_some() || !detail.is_empty() => Vec::new(),
            MaskShape::People { parts, .. } => {
                let wanted: Vec<MatteKind> = parts
                    .iter()
                    .filter_map(|p| {
                        let p = p.to_ascii_lowercase();
                        [("skin", Skin), ("hair", Hair), ("teeth", Teeth), ("glasses", Glasses)]
                            .into_iter()
                            .find(|(n, _)| p.contains(n))
                            .map(|(_, k)| k)
                    })
                    .collect();
                let whole =
                    parts.is_empty() || parts.iter().any(|p| matches!(p.to_ascii_lowercase().as_str(), "person" | "entire person" | "entireperson"));
                // parts without a matte (lips, clothes, …) keep the heuristic
                if whole { person() } else { self.of(&wanted) }
            }
            _ => Vec::new(),
        }
    }
}

pub struct Evaluated {
    /// The mask's id ([`Mask::id`]).
    pub id: u32,
    /// Where the mask selects, without its Amount, held for its non-zero bounds. Shared with the
    /// [`AlphaCache`] that keeps it for the next render.
    pub alpha: Arc<MaskAlpha>,
    /// The mask's Amount as a factor (1 = 100 %): it scales the mask's effect terms in the finish
    /// stage and its overlay, not its alpha, so the Amount slider never changes the alpha.
    pub amount: f32,
    pub adjust: LocalAdjustments,
}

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

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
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

/// How many masks a render evaluates: all of them (fork). Official builds leave every mask past a 2 GiB budget of
/// full-size alpha planes out of the render (about 16 masks on a 33 MP export). The fork's alphas hold only the rows a
/// mask covers and its exports draw band by band (`fork/mask-bands.md`), so no photo loses a mask in the preview, the
/// zoom or the export. The limit stays a parameter where the official code passes one.
pub(crate) fn cap_for(_w: usize, _h: usize) -> usize {
    usize::MAX
}

/// [`cap_for`] a `w` × `h` render of `frame`.
pub fn max_masks(_frame: &Frame, w: usize, h: usize) -> usize {
    cap_for(w, h)
}

/// The masks a render draws ([`Mask::renders`]), in order.
pub fn evaluated<'a>(masks: &'a [Mask], frame: &Frame, w: usize, h: usize) -> impl Iterator<Item = &'a Mask> + use<'a> {
    evaluated_up_to(masks, max_masks(frame, w, h))
}

/// The first `limit` masks a render draws ([`Mask::renders`]).
pub(crate) fn evaluated_up_to(masks: &[Mask], limit: usize) -> impl Iterator<Item = &Mask> {
    masks.iter().filter(|m| m.renders()).take(limit)
}

/// The visible masks with components, evaluated in order (`mattes`: the source's, see [`Mattes`]).
#[allow(clippy::too_many_arguments)]
pub fn evaluate(masks: &[Mask], frame: &Frame, w: usize, h: usize, img: &Rgb32f, log_l: &Plane, ev: f32, mattes: Option<&Mattes>) -> Vec<Evaluated> {
    masks
        .iter()
        .filter(|m| m.renders())
        .map(|m| Evaluated {
            id: m.id,
            alpha: Arc::new(evaluate_alpha(m, frame, w, h, img, log_l, ev, mattes, None)),
            amount: amount_of(m),
            adjust: m.adjust,
        })
        .collect()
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
fn amount_of(m: &Mask) -> f32 {
    (m.adjust.amount / 100.0) as f32
}

/// The alpha plane of mask `m` (whether visible or not): its components combined and scaled by its
/// amount. Invert Mask turns the base (first) part around, so every later Add, Subtract and
/// Intersect works on the inverted mask and does what its name says to what is on screen.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_one(m: &Mask, frame: &Frame, w: usize, h: usize, img: &Rgb32f, log_l: &Plane, ev: f32, mattes: Option<&Mattes>) -> Plane {
    evaluate_one_with_depth(m, frame, w, h, img, log_l, ev, mattes, None)
}

/// [`evaluate_one`] without the image, or `None` when the mask reads it ([`mask_needs_image`]): a renderer that holds
/// the image elsewhere (the GPU) need not read it back for a gradient or a plain brush.
pub fn evaluate_one_without_guide(m: &Mask, frame: &Frame, w: usize, h: usize, ev: f32, mattes: Option<&Mattes>) -> Option<Plane> {
    evaluate_one_with(m, frame, w, h, None, ev, mattes)
}

/// [`evaluate_one`] with an optional image and its log luminance (`guide`); `None` when the mask needs them.
pub(crate) fn evaluate_one_with(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    guide: Option<(&Rgb32f, &Plane)>,
    ev: f32,
    mattes: Option<&Mattes>,
) -> Option<Plane> {
    if let Some((img, log_l)) = guide {
        return Some(evaluate_one(m, frame, w, h, img, log_l, ev, mattes));
    }
    // (a mask that reads no image gets a black one: its pages are never touched)
    (!mask_needs_image(m, frame, w, mattes)).then(|| evaluate_one(m, frame, w, h, &Rgb32f::new(w, h), &Plane::new(w, h), ev, mattes))
}

/// Whether `m` reads the image in a `w` pixels wide render of `frame`: Refine Edges, or a part that does
/// ([`shape_needs_image`]).
pub(crate) fn mask_needs_image(m: &Mask, frame: &Frame, w: usize, mattes: Option<&Mattes>) -> bool {
    let frame = &*frame.for_mask(m.on_photo);
    m.refine > 0.0 || m.components.iter().any(|c| shape_needs_image(&c.shape, frame, w, mattes))
}

/// Whether [`shape_alpha`] reads the image for `shape`: what it checks, without evaluating anything.
pub(crate) fn shape_needs_image(shape: &MaskShape, frame: &Frame, w: usize, mattes: Option<&Mattes>) -> bool {
    if mattes.is_some_and(|m| !m.for_shape(shape).is_empty()) {
        return false;
    }
    match shape {
        MaskShape::Linear { .. } | MaskShape::Radial { .. } | MaskShape::DepthRange { .. } | MaskShape::Landscape { .. } => false,
        MaskShape::Brush { strokes } => strokes.iter().any(|s| s.auto_mask),
        MaskShape::LuminanceRange { .. } | MaskShape::ColorRange { .. } => true,
        MaskShape::Object { seg, detail, .. }
        | MaskShape::Prompt { seg, detail, .. }
        | MaskShape::Subject { seg, detail, .. }
        | MaskShape::Sky { seg, detail, .. }
        | MaskShape::Background { seg, detail, .. }
        | MaskShape::People { seg, detail, .. }
            if seg.is_some() || !detail.is_empty() =>
        {
            // `sample_seg` follows the photo's edges where a grid cell is at least a pixel
            let coarse = seg.as_ref().and_then(SegGrid::new);
            let patches = detail.iter().take(lightcraft_develop::segmask::MAX_DETAIL).filter_map(SegGrid::new);
            let cell = coarse.iter().map(|g| g.cell_px(frame, w)).chain(patches.map(|g| g.cell_px(frame, w))).fold(0.0, f64::max);
            people::is_people(seg.as_ref(), detail) || (cell >= 1.0 && !edge_drawn(seg.as_ref(), detail, false))
        }
        MaskShape::Object { hint, boxes, .. } if hint.is_empty() && boxes.is_empty() => false,
        MaskShape::Prompt { .. } => false,
        // the classical heuristics
        MaskShape::Subject { .. } | MaskShape::Sky { .. } | MaskShape::Background { .. } | MaskShape::Object { .. } | MaskShape::People { .. } => {
            true
        }
    }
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

/// `f` of each output pixel centre's mask position in long-edge units, for a gradient following `ramp`. Through a
/// warp the positions come from the frame's [`grid::PosGrid`], close enough that its alpha moves by at most
/// [`grid::ALPHA_TOL`].
fn for_each_pos(frame: &Frame, w: usize, h: usize, out: &mut Plane, ramp: &grid::Ramp, f: impl Fn(Point) -> f32 + Sync + Send) {
    if let Some(g) = grid::pos_grid(frame, w, h) {
        return g.fill(out, ramp, f);
    }
    let m = frame.out_to_mask(w, h);
    let (ow, oh, l) = (frame.ow, frame.oh, frame.ow.max(frame.oh));
    for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            *v = f(Point::new(n.x * ow / l, n.y * oh / l));
        }
    });
}

/// The alpha plane of one component shape. AI shapes use the source's matching `mattes`, if any;
/// else a stored segmentation; else a classical heuristic.
#[allow(clippy::too_many_arguments)]
pub fn shape_alpha(shape: &MaskShape, frame: &Frame, w: usize, h: usize, img: &Rgb32f, log_l: &Plane, ev: f32, mattes: Option<&Mattes>) -> Plane {
    shape_alpha_in(shape, frame, w, h, (img, log_l, None), ev, mattes, None, None)
}

/// [`shape_alpha`] without the image, or `None` when the shape reads it ([`shape_needs_image`]).
pub fn shape_alpha_without_guide(shape: &MaskShape, frame: &Frame, w: usize, h: usize, ev: f32, mattes: Option<&Mattes>) -> Option<Plane> {
    shape_alpha_with(shape, frame, w, h, None, ev, mattes)
}

/// [`shape_alpha`] with an optional image and its log luminance (`guide`); `None` when the shape needs them.
pub(crate) fn shape_alpha_with(
    shape: &MaskShape,
    frame: &Frame,
    w: usize,
    h: usize,
    guide: Option<(&Rgb32f, &Plane)>,
    ev: f32,
    mattes: Option<&Mattes>,
) -> Option<Plane> {
    if let Some((img, log_l)) = guide {
        return Some(shape_alpha(shape, frame, w, h, img, log_l, ev, mattes));
    }
    (!shape_needs_image(shape, frame, w, mattes)).then(|| shape_alpha(shape, frame, w, h, &Rgb32f::new(w, h), &Plane::new(w, h), ev, mattes))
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

/// [`shape_alpha`] keeping and reusing the planes of brush parts in `brush`.
#[allow(clippy::too_many_arguments)]
fn shape_alpha_in(
    shape: &MaskShape,
    frame: &Frame,
    w: usize,
    h: usize,
    (img, log_l, guide): (&Rgb32f, &Plane, Option<&Plane>),
    ev: f32,
    mattes: Option<&Mattes>,
    depth: Option<&lightcraft_relight::Field>,
    brush: Option<&mut BrushCtx<'_>>,
) -> Plane {
    let fitting = mattes.map(|m| m.for_shape(shape)).unwrap_or_default();
    if !fitting.is_empty() {
        let mut out = matte_alpha(&fitting, frame, w, h);
        if matches!(shape, MaskShape::Background { .. }) {
            out.data.iter_mut().for_each(|v| *v = 1.0 - *v);
        }
        return out;
    }
    let mut out = Plane::new(w, h);
    let to_long = |p: Point| frame.norm_to_long(p);
    // `img`/`log_l` are before exposure: range masks select on the exposed values.
    let gain = ev.exp2();
    match shape {
        MaskShape::Linear { start, end } => {
            let (a, b) = (to_long(*start), to_long(*end));
            let d = b - a;
            let len2 = d.dot(d).max(1e-12);
            for_each_pos(frame, w, h, &mut out, &grid::Ramp::linear(a, d), |p| {
                let t = ((p - a).dot(d) / len2) as f32;
                1.0 - smooth(0.0, 1.0, t)
            });
        }
        MaskShape::Radial { center, rx, ry, angle, feather, invert } => {
            let c = to_long(*center);
            let (s, co) = (-angle.to_radians()).sin_cos();
            let f = (*feather / 100.0).clamp(0.0, 1.0) as f32;
            let (rx, ry) = (rx.max(1e-6), ry.max(1e-6));
            let inv = *invert;
            for_each_pos(frame, w, h, &mut out, &grid::Ramp::radial(c, rx, ry, *angle, *feather / 100.0), |p| {
                let d = p - c;
                let (x, y) = (d.x * co - d.y * s, d.x * s + d.y * co);
                let r = ((x / rx).powi(2) + (y / ry).powi(2)).sqrt() as f32;
                let a = radial_falloff(r, f);
                if inv { 1.0 - a } else { a }
            });
        }
        MaskShape::Brush { strokes } => out = brush::rasterize(strokes, frame, w, h, img, log_l, brush),
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            let (lo, hi, lf, hf) = (*lo as f32, *hi as f32, (*lo_feather as f32).max(1e-3), (*hi_feather as f32).max(1e-3));
            for (v, l) in out.data.iter_mut().zip(&log_l.data) {
                // map log luminance to a 0..1 perceptual scale (−8..+4 EV)
                let y = ((l + ev + 8.0) / 12.0).clamp(0.0, 1.0);
                *v = smooth(lo - lf, lo, y) * (1.0 - smooth(hi, hi + hf, y));
            }
        }
        MaskShape::ColorRange { samples, refine, tuning } => color_range::fill(&mut out, img, log_l, samples, (*refine, *tuning), gain, frame),
        MaskShape::Object { seg, detail, edge, .. }
        | MaskShape::Prompt { seg, detail, edge, .. }
        | MaskShape::Subject { seg, detail, edge }
        | MaskShape::Sky { seg, detail, edge }
        | MaskShape::Background { seg, detail, edge }
        | MaskShape::People { seg, detail, edge, .. }
            if seg.is_some() || !detail.is_empty() =>
        {
            // Edge: below 0 a steeper transition (up to 8× the logits), above 0 feathered (up to
            // 2 % of the long edge, so previews and exports match)
            let e = (*edge / 100.0).clamp(-1.0, 1.0) as f32;
            let gain = if e < 0.0 { 1.0 - 7.0 * e } else { 1.0 };
            // (the edges of the resampled photo: no later edit moves them, `uses_guide`)
            let guide = guide.filter(|g| (g.width, g.height) == (w, h)).unwrap_or(log_l);
            sample_seg(seg.as_ref(), detail, gain, frame, w, h, guide, &mut out);
            // (issue #281: a Describe limited to a part of the photo selects nothing outside it)
            if let Some(r) = shape.region() {
                clip_to(&mut out, frame, w, h, r);
            }
            if e > 0.0 {
                smooth_plane(&mut out, e * 0.02 * frame_px(frame, w));
            }
        }
        MaskShape::Sky { .. } => {
            // Classical sky heuristic until the segmenter lands (M12): bright, smooth, blue-ish or
            // unsaturated, and connected to the top of the frame.
            let m = frame.out_to_mask(w, h);
            for (i, v) in out.data.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                let c = img.data[i].map(|v| v * gain);
                let l = log_l.data[i] + ev;
                let blue = (c[2] - c[0]).max(0.0) / (c[2] + 1e-4);
                let top = 1.0 - smooth(0.25, 0.7, n.y as f32);
                *v = top * smooth(-3.5, -1.0, l) * (0.4 + 0.6 * smooth(0.0, 0.3, blue).max(smooth(0.0, 1.5, l)));
            }
            smooth_plane(&mut out, 0.01 * frame_px(frame, w));
        }
        // not computed yet (no clicks, or a build without the model): nothing selected
        MaskShape::Object { hint, boxes, .. } if hint.is_empty() && boxes.is_empty() => {}
        MaskShape::Prompt { .. } => {}
        MaskShape::Subject { .. } | MaskShape::Object { .. } | MaskShape::People { .. } => {
            // Saliency heuristic: centre-weighted local contrast (replaced by the segmenter in M12).
            let m = frame.out_to_mask(w, h);
            let blur = lightcraft_raster::blur::gaussian(log_l, 0.03 * frame_px(frame, w));
            for (i, v) in out.data.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                let d = (((n.x - 0.5) / 0.35).powi(2) + ((n.y - 0.55) / 0.4).powi(2)).sqrt() as f32;
                let contrast = (log_l.data[i] - blur.data[i]).abs();
                *v = (1.0 - smooth(0.6, 1.0, d)) * (0.5 + 0.5 * smooth(0.05, 0.6, contrast));
            }
            smooth_plane(&mut out, 0.015 * frame_px(frame, w));
        }
        MaskShape::Background { .. } => {
            // (no matte fits here: `for_shape` would have returned one above)
            let mut s = shape_alpha(&MaskShape::subject(), frame, w, h, img, log_l, ev, None);
            s.data.iter_mut().for_each(|v| *v = 1.0 - *v);
            out = s;
        }
        MaskShape::DepthRange { .. } => {
            if let Some(field) = depth
                && let Some((lo, hi, lf, hf)) = shape.depth_range_params()
            {
                let (lo, hi, lf, hf) = (lo as f32, hi as f32, lf as f32, hf as f32);
                // depth lives on the photo before lens corrections and transform, like Relight
                let m = frame.for_mask(true).out_to_mask(w, h);
                for_rows(&mut out.data, w, |y, row| {
                    for (x, v) in row.iter_mut().enumerate() {
                        let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                        let d = field.norm_depth_at(n.x as f32, n.y as f32);
                        *v = depth_range_weight(d, lo, hi, lf, hf);
                    }
                });
            }
        }
        MaskShape::Landscape { .. } => {}
    }
    out
}

/// A decoded [`SegMask`]: its logits and the normalized rectangle they cover.
pub struct SegGrid {
    logits: Vec<f32>,
    side: usize,
    r: [f64; 4],
    /// Drawn from the photo itself (a refined edge, [`REFINED`]): every cell is as reliable as the next, the
    /// outermost ring included.
    exact: bool,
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

impl SegGrid {
    pub fn new(seg: &SegMask) -> Option<SegGrid> {
        let exact = seg.model.as_deref().is_some_and(|m| m.ends_with(REFINED));
        Some(SegGrid { logits: seg.logits()?, side: seg.side as usize, r: seg.bounds()?, exact })
    }

    pub fn contains(&self, n: Point) -> bool {
        n.x >= self.r[0] && n.x <= self.r[2] && n.y >= self.r[1] && n.y <= self.r[3]
    }

    /// The bilinearly sampled logit at normalized image point `n` (cell centres at
    /// `(i + 0.5) / side` of the rectangle).
    pub fn logit(&self, n: Point) -> f32 {
        self.bilinear(n, |l| l)
    }

    /// The bilinearly sampled coverage at normalized image point `n`: each cell's coverage, not its logit, interpolated.
    /// A grid drawn from the photo ([`REFINED`]) keeps each cell's mean coverage, so this reads between two cells'
    /// coverages, as the photo's edge was.
    pub fn coverage(&self, n: Point) -> f32 {
        self.bilinear(n, |l| 1.0 / (1.0 + (-l).exp()))
    }

    /// The cells' values `f` of their logits, sampled bilinearly at `n`.
    fn bilinear(&self, n: Point, f: impl Fn(f32) -> f32) -> f32 {
        let side = self.side;
        let at = |x: usize, y: usize| f(self.logits.get(y.min(side - 1) * side + x.min(side - 1)).copied().unwrap_or(-16.0));
        let u = (n.x - self.r[0]) / (self.r[2] - self.r[0]);
        let v = (n.y - self.r[1]) / (self.r[3] - self.r[1]);
        let (fx, fy) = ((u * side as f64 - 0.5) as f32, (v * side as f64 - 0.5) as f32);
        // (the outermost ring of cells is the model's least reliable: on a real photo its top row read -1.5 on
        // average under a sky the row below read +2, a 2-8 px strip along the top edge. A grid is sampled
        // from its second ring inwards, so the edge cells continue what lies next to them)
        let (lo, hi) = if side >= 4 && !self.exact { (1.0, (side - 2) as f32) } else { (0.0, (side - 1) as f32) };
        let (fx, fy) = (fx.clamp(lo, hi), fy.clamp(lo, hi));
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let top = at(x0, y0) * (1.0 - tx) + at(x0 + 1, y0) * tx;
        let bot = at(x0, y0 + 1) * (1.0 - tx) + at(x0 + 1, y0 + 1) * tx;
        top * (1.0 - ty) + bot * ty
    }

    /// Output pixels per grid cell (the longer side of a cell: the grid is square over a
    /// rectangle).
    fn cell_px(&self, frame: &Frame, w: usize) -> f64 {
        let px = frame.px_per_long(w) / frame.ow.max(frame.oh).max(1e-9);
        ((self.r[2] - self.r[0]) * frame.ow).max((self.r[3] - self.r[1]) * frame.oh) * px / self.side.max(1) as f64
    }
}

/// [`sample_seg`]'s window, in grid cells (Gaussian sigma): the width of the band bilinear
/// enlargement leaves uncertain, about a cell on either side of the contour.
const SEG_WINDOW: f64 = 1.5;
/// [`sample_seg`]'s guided-filter regularization (EV² of log luminance): an edge of ~0.1 EV
/// contrast counts half.
const SEG_EPS: f32 = 0.01;

/// Stored model segmentations at each output pixel: the zoomed-in `detail` passes inside
/// their rectangles (the highest of them where they overlap), the whole-photo `seg`
/// elsewhere; the logit (times `gain`: > 1 is a harder edge) through a sigmoid. Damaged
/// data selects nothing.
///
/// Issue #3272: a model's grid is much coarser than an export (a 288² grid has ~20 px cells on
/// 24 MP), and its bilinear contour passes up to a cell from the photo's edge, so the mask spilled
/// onto the background (a bright outline under a raised Exposure). Where the grid is coarser than
/// the output, the logits are guided-filtered by the photo's log luminance ([`guided_cross_fast`]; a
/// window of [`SEG_WINDOW`] cells, so previews and exports draw the same edge): near the contour
/// the logit follows the photo's tones and its edge lands on the photo's. Filtering logits, not
/// coverage, makes the confident side win (a strip at 0.3 between 1 and 0 goes to 0, not 0.1),
/// and leaves a linear ramp of logits, where the photo has no edge, as it was. Pixels whose
/// window is all inside or all outside (|mean logit| ≥ 7, times `gain`) keep their sample exactly,
/// as do those where the photo has no edge to follow. Refine Edges
/// then works on the combined mask ([`evaluate_one`]) and finds these edges already in place.
#[allow(clippy::too_many_arguments)]
fn sample_seg(seg: Option<&SegMask>, detail: &[SegMask], gain: f32, frame: &Frame, w: usize, h: usize, log_l: &Plane, out: &mut Plane) {
    let coarse = seg.and_then(SegGrid::new);
    // (capped: a hostile document can hold many)
    let patches: Vec<SegGrid> = detail.iter().take(lightcraft_develop::segmask::MAX_DETAIL).filter_map(SegGrid::new).collect();
    if coarse.is_none() && patches.is_empty() {
        return;
    }
    if coarse.iter().chain(&patches).all(|g| g.exact) {
        sample_coverage(coarse.as_ref(), &patches, gain, frame, w, h, out);
    } else {
        let m = frame.out_to_mask(w, h);
        for_rows(&mut out.data, w, |y, row| {
            for (x, v) in row.iter_mut().enumerate() {
                let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                let fine = patches.iter().filter(|p| p.contains(n)).map(|p| p.logit(n)).reduce(f32::max);
                *v = fine.or_else(|| coarse.as_ref().map(|c| c.logit(n))).unwrap_or(-16.0) * gain;
            }
        });
    }
    // (fork, `fork/select-people.md`: a Select People part's pixels are each filtered with the window of the grid that
    // gave their logit, so a small face's finer grid keeps its edge)
    if people::is_people(seg, detail) {
        people::filter(coarse.as_ref(), seg, &patches, detail, gain, frame, w, log_l, out);
        out.map_in_place(|l| 1.0 / (1.0 + (-l).exp()));
        return;
    }
    // (the coarsest grid sets the window: it leaves the widest uncertain band)
    let cell = coarse.iter().chain(&patches).map(|g| g.cell_px(frame, w)).fold(0.0, f64::max);
    // (fork, `fork/hair-edges.md`: a grid whose edge BiRefNet-matting drew already follows the photo's strands; filtered
    // only where its cells are wider than a pixel, an export would draw another outline than a preview)
    // (and `+vision`, an edge Apple Vision drew: `fork/apple-vision-masks.md`)
    // (and `+refined`, an edge refined on the photo with its finer grids: issue #240)
    if cell >= 1.0 && !edge_drawn(seg, detail, false) {
        guided_cross_fast(log_l, out, (SEG_WINDOW * cell) as f32, SEG_EPS, |mean| 1.0 - smooth(3.0 * gain, 7.0 * gain, mean.abs()));
    }
    out.map_in_place(|l| 1.0 / (1.0 + (-l).exp()));
}

/// [`sample_seg`] for grids drawn from the photo ([`SegGrid::exact`]): their coverage, interpolated as coverage
/// ([`SegGrid::coverage`]), as logits (times `gain`). Where a pixel spans more than a cell (a fitted view of a fine
/// grid) it takes the mean coverage of up to 4 × 4 points over it, so each pixel reads the share of it the grid
/// covers.
fn sample_coverage(coarse: Option<&SegGrid>, patches: &[SegGrid], gain: f32, frame: &Frame, w: usize, h: usize, out: &mut Plane) {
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
fn clip_to(out: &mut Plane, frame: &Frame, w: usize, h: usize, r: [f64; 4]) {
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

fn frame_px(frame: &Frame, w: usize) -> f32 {
    frame.px_per_long(w) as f32
}

fn smooth_plane(p: &mut Plane, sigma: f32) {
    *p = lightcraft_raster::blur::gaussian(p, sigma.max(0.5));
}

/// The union (max) of `mattes` (0..255, over the EXIF-oriented source) at output resolution,
/// sampled like the image: user orientation, lens / perspective warp, crop and flips; area-averaged
/// first when the output is much smaller than the matte, bilinear otherwise.
fn matte_alpha(mattes: &[&Image<u8>], frame: &Frame, w: usize, h: usize) -> Plane {
    let mut out = Plane::new(w, h);
    let o2t = frame.out_to_oriented(w, h);
    let ppl = frame.px_per_long(w).max(1e-9);
    for m in mattes {
        let oriented =
            if frame.orient == Orientation::Normal { std::borrow::Cow::Borrowed(*m) } else { std::borrow::Cow::Owned(m.oriented(frame.orient)) };
        // matte px per output px
        let k = oriented.width as f64 / frame.ow * frame.ow.max(frame.oh) / ppl;
        let base = box_down(&oriented, if k >= 2.0 { (k.floor() as usize).min(64) } else { 1 });
        let (sx, sy) = ((base.width as f64 / frame.ow) as f32, (base.height as f64 / frame.oh) as f32);
        for_rows(&mut out.data, w, |y, row| {
            for (x, v) in row.iter_mut().enumerate() {
                let s = match &frame.warp {
                    Some(wp) => {
                        let Some((_, s)) = wp.frame(&o2t, x, y) else {
                            continue;
                        };
                        s
                    }
                    None => o2t.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5)),
                };
                *v = v.max(bilinear(&base, s.x as f32 * sx, s.y as f32 * sy) / 255.0);
            }
        });
    }
    out
}

/// `m` area-averaged by `f × f` (0..255 values kept); `f == 1` converts only.
fn box_down(m: &Image<u8>, f: usize) -> Plane {
    let f = f.max(1);
    let (bw, bh) = (m.width.div_ceil(f).max(1), m.height.div_ceil(f).max(1));
    let mut out = Plane::new(bw, bh);
    for_rows(&mut out.data, bw, |by, row| {
        let rows = by * f..((by + 1) * f).min(m.height);
        for (bx, v) in row.iter_mut().enumerate() {
            let cols = bx * f..((bx + 1) * f).min(m.width);
            let (mut sum, mut n) = (0u32, 0u32);
            for y in rows.clone() {
                for x in cols.clone() {
                    sum += m.data.get(y * m.width + x).copied().unwrap_or(0) as u32;
                    n += 1;
                }
            }
            *v = sum as f32 / n.max(1) as f32;
        }
    });
    out
}

/// Bilinear sample at continuous pixel coordinates (pixel centres at +0.5), edges extended.
fn bilinear(p: &Plane, x: f32, y: f32) -> f32 {
    // (held a pixel outside, which reads the same edge: an infinite coordinate reads the edge
    // instead of a NaN weight and a neighbour index past isize::MAX)
    let (fx, fy) = (x.clamp(-1.0, p.width as f32 + 1.0) - 0.5, y.clamp(-1.0, p.height as f32 + 1.0) - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let a = p.get_clamped(x0, y0) + (p.get_clamped(x0 + 1, y0) - p.get_clamped(x0, y0)) * tx;
    let b = p.get_clamped(x0, y0 + 1) + (p.get_clamped(x0 + 1, y0 + 1) - p.get_clamped(x0, y0 + 1)) * tx;
    a + (b - a) * ty
}

/// A brush stroke resolved to output pixels: dab centres (spacing r/4 along the path), radius,
/// hard-core radius, flow and density (0..1), and whether it erases.
pub struct BrushDabs {
    pub dabs: Vec<Point>,
    pub r: f64,
    pub hard: f64,
    pub flow: f32,
    pub density: f32,
    pub erase: bool,
    /// Auto Mask: paint only pixels like the surface under the stroke (`auto_edge`).
    pub auto: bool,
    /// Pen pressure (0..1) of each dab, parallel to `dabs`; empty when the stroke has no pressure data (full pressure).
    pub pressure: Vec<f32>,
    /// What each dab adds under process V15 ([`travel_flow`], pressure applied), parallel to `dabs`;
    /// empty before V15, where every dab adds the stroke's flow.
    pub flows: Vec<f32>,
    /// The stroke's edge is feathered as one dab's is (process V16, [`stroke_feather`]). An Auto Mask
    /// stroke too (fork; official builds leave those on V15's accumulation): its dabs' colour weights go into the edge
    /// (the falloff times the weight), so the stroke still stops at the photo's edges while Feather softens its outer
    /// edge where colours match.
    pub feather_by_stroke: bool,
}

impl BrushDabs {
    /// Radius, hard core and flow of dab `i`, pen pressure applied ([`pressure_radius`], [`pressure_flow`]);
    /// under process V15 the flow is what the dab adds for the distance it travelled ([`travel_flow`]).
    pub fn dab(&self, i: usize) -> (f64, f64, f32) {
        let (r, hard, flow) = self.pressed(i);
        (r, hard, self.flows.get(i).copied().unwrap_or(flow))
    }

    /// [`Self::dab`] with the stroke's flow for every dab, as before process V15.
    fn pressed(&self, i: usize) -> (f64, f64, f32) {
        match self.pressure.get(i) {
            Some(&p) => {
                let r = pressure_radius(self.r, p);
                (r, if self.r > 0.0 { self.hard * r / self.r } else { self.hard }, pressure_flow(self.flow, p))
            }
            None => (self.r, self.hard, self.flow),
        }
    }

    /// Give every dab what it adds for the distance it travelled ([`travel_flow`], process V15).
    fn flow_by_travel(mut self) -> BrushDabs {
        let flows = (0..self.dabs.len())
            .map(|i| {
                let (r, _, flow) = self.pressed(i);
                // the first dab counts one radius: a click paints its flow, as before
                let dist = match (i.checked_sub(1).and_then(|j| self.dabs.get(j)), self.dabs.get(i)) {
                    (Some(a), Some(b)) => a.dist(*b),
                    _ => r,
                };
                travel_flow(flow, dist, r)
            })
            .collect();
        self.flows = flows;
        self
    }
}

/// Whether a brush stroke's edge is feathered as one dab's is (process V16 on): its coverage is
/// [`stroke_coverage`] of its Flow build-up and its dabs' highest falloff, not every dab's falloff
/// accumulated ([`accumulate`]), which piles the soft edges of overlapping dabs up into a hard one.
pub fn stroke_feather(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.process.process() >= lightcraft_develop::Process::V16
}

/// One dab's paint at a pixel of a stroke under [`stroke_feather`]: the Flow build-up `build` grows
/// by the dab's `flow` wherever the dab reaches, and the edge `edge` keeps the highest falloff
/// `falloff`. A dab with no Flow (at pen pressure 0) paints nothing and shapes nothing. For an Auto
/// Mask stroke `falloff` is the dab's falloff times its colour weight at the pixel, so a pixel unlike
/// every dab's reference keeps no edge and takes no paint, however much Flow built up there.
#[inline]
pub fn feather_dab(build: &mut f32, edge: &mut f32, falloff: f32, flow: f32) {
    if flow.is_nan() || flow <= 0.0 {
        return;
    }
    *build = accumulate(*build, 1.0, flow, 1.0);
    *edge = edge.max(falloff);
}

/// A stroke's coverage under [`stroke_feather`] from its Flow build-up and its edge
/// ([`feather_dab`]), up to its density. At Flow 100 the build-up is full wherever a dab reaches,
/// so a stroke's edge falls off over the feather exactly as one dab's does; below it, the build-up
/// is [`travel_flow`]'s, as under V15, shaped by the same edge.
#[inline]
pub fn stroke_coverage(build: f32, edge: f32, density: f32) -> f32 {
    (build * edge).min(density)
}

/// Whether brush Flow is the coverage a stroke adds per brush radius it travels (process V15 on), as
/// in Lightroom, rather than what every dab adds whatever the spacing of the dabs.
pub fn flow_per_radius(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.process.process() >= lightcraft_develop::Process::V15
}

/// What one dab adds to a stroke's coverage when Flow is coverage per brush radius travelled
/// (process V15): `1 − (1 − flow)^(dist / r)` for a dab `dist` past the previous one, brush radius
/// `r`. A stroke then covers a point it passes over for a length `L` by `1 − (1 − flow)^(L / r)`
/// however densely its dabs lie: a straight stroke's centre (`L` = 2 r) by 44 % at Flow 25, 75 % at
/// Flow 50 and fully at 100, as Lightroom Classic's strokes measure on a grey card (storytold/lightcraft#4045).
pub fn travel_flow(flow: f32, dist: f64, r: f64) -> f32 {
    if flow.is_nan() || flow <= 0.0 {
        return 0.0;
    }
    if flow >= 1.0 {
        return 1.0;
    }
    // (a degenerate radius or distance counts one radius; a long jump at most saturates)
    let t = if r > 0.0 && dist.is_finite() { (dist / r).clamp(0.0, 64.0) } else { 1.0 };
    1.0 - (1.0 - flow).powf(t as f32)
}

/// The radius of a dab of a brush of radius `r` (pixels) painted at pen pressure `p` (0..1): from a tenth of the
/// brush at the lightest touch to the full brush at full pressure, never below half a pixel.
#[inline]
pub fn pressure_radius(r: f64, p: f32) -> f64 {
    let p = if p.is_nan() { 1.0 } else { f64::from(p.clamp(0.0, 1.0)) };
    (r * (0.1 + 0.9 * p)).max(0.5).min(r.max(0.5))
}

/// The flow (0..1) of a dab painted at pen pressure `p` (0..1): proportional to the pressure.
#[inline]
pub fn pressure_flow(flow: f32, p: f32) -> f32 {
    let p = if p.is_nan() { 1.0 } else { p.clamp(0.0, 1.0) };
    flow * p
}

/// Pressures for the `added` dabs [`push_dabs`] just laid from a sample at pressure `from` to one at `to`: evenly
/// interpolated, the last one at `to`, as the dabs themselves are placed.
pub fn push_pressures(pressure: &mut Vec<f32>, added: usize, from: f32, to: f32) {
    for k in 1..=added {
        pressure.push(from + (to - from) * k as f32 / added as f32);
    }
}

/// Output pixels a brush sample must move from the last dab to count as movement: below this the
/// pointer is held still (the same screen position mapped again, up to float rounding).
const STATIONARY_PX: f64 = 1e-6;

/// Most dabs one stroke holds (32 MiB of centres). A segment is capped on its own, but a stroke of
/// many hostile segments (an agent, a crafted XMP or catalog) would otherwise add up without
/// bound; past this the rest of the stroke lays nothing (#1520).
pub const MAX_STROKE_DABS: usize = 2_000_000;

/// The dabs of stroke `s` in a `w × h` output.
pub fn brush_dabs(s: &BrushStroke, frame: &Frame, w: usize, h: usize) -> BrushDabs {
    brush_dabs_within(s, frame, w, h, MAX_STROKE_DABS)
}

/// [`brush_dabs`] stopping at `max` dabs instead of [`MAX_STROKE_DABS`].
///
/// For a caller that discards a stroke past a threshold of its own: it builds to that threshold
/// rather than to the stroke budget and throws the difference away. The GPU path rejects a brush
/// mask past 4096 dabs in total and the Auto Mask spot window past 200,000, both far below the
/// two million a single stroke may otherwise construct first (#1520).
///
/// Ask for one more than the threshold to tell "at it" from "past it": a result shorter than
/// `max` is the whole stroke.
pub fn brush_dabs_within(s: &BrushStroke, frame: &Frame, w: usize, h: usize, max: usize) -> BrushDabs {
    let to_out = frame.mask_to_out(w, h);
    let ppl = frame.px_per_long(w);
    let r = (s.size * ppl).max(0.5);
    let hard = r * (1.0 - (s.feather / 100.0).clamp(0.0, 1.0));
    // Densify the path so dabs overlap (spacing r/4). Coverage builds up by passes, not by how
    // long the button is held: a sample where the pointer hasn't moved (a stationary hold records
    // one per frame) lays no dab, so waiting in place adds nothing (#518).
    let mut dabs: Vec<Point> = Vec::new();
    let mut pressure: Vec<f32> = Vec::new();
    let with_pressure = !s.pressure.is_empty();
    let mut prev = None;
    let mut prev_p = 1.0;
    let mut emitted = 0usize;
    for (i, p) in s.points.iter().enumerate() {
        if emitted >= max {
            break;
        }
        // (a point the warp can't place lays no dab, rather than one at its unwarped place)
        let Some(q) = to_out(*p) else { continue };
        let before = dabs.len();
        if push_dabs_within(&mut dabs, &mut emitted, prev, q, r, max) {
            let pq = s.pressure_at(i);
            if with_pressure {
                // the first dab of the stroke has nothing to interpolate from
                let from = if prev.is_some() { prev_p } else { pq };
                push_pressures(&mut pressure, dabs.len() - before, from, pq);
            }
            prev = Some(q);
            prev_p = pq;
        }
    }
    let bd = BrushDabs {
        dabs,
        r,
        hard,
        flow: (s.flow / 100.0).clamp(0.0, 1.0) as f32,
        density: (s.density / 100.0).clamp(0.0, 1.0) as f32,
        erase: s.erase,
        auto: s.auto_mask,
        pressure,
        flows: Vec::new(),
        feather_by_stroke: frame.brush_stroke_feather,
    };
    if frame.brush_flow_per_radius { bd.flow_by_travel() } else { bd }
}

/// Distance between consecutive dabs of a brush of radius `r` (pixels): a quarter of the radius,
/// so neighbouring dabs overlap and a stroke reads as continuous however fast it was painted.
#[inline]
pub fn dab_spacing(r: f64) -> f64 {
    (r / 4.0).max(0.5)
}

/// Append the dabs of one path segment, from the previous sample `prev` (already stamped) to `q`,
/// for a brush of radius `r`: evenly spaced at most [`dab_spacing`] apart, ending on `q`. The
/// committed stroke ([`brush_dabs`]) and the live one the UI draws while the button is held place
/// their dabs with this, so they cover the same pixels (issue #517). A sample where the pointer
/// hasn't moved (a stationary hold records one per frame) or that is not a finite point lays
/// nothing, so holding the brush still adds no coverage (#518). Returns whether `q` was stamped;
/// callers move `prev` on only then. A stroke holding [`MAX_STROKE_DABS`] takes no more.
pub fn push_dabs(dabs: &mut Vec<Point>, prev: Option<Point>, q: Point, r: f64) -> bool {
    let mut emitted = dabs.len();
    push_dabs_counted(dabs, &mut emitted, prev, q, r)
}

/// Append one segment using a persistent count of all dabs emitted for this stroke, including
/// dabs no longer held in `dabs`. Incremental callers retain `emitted` when clearing their buffer;
/// it advances only by the number actually appended. Acceptance and spacing match [`push_dabs`].
pub fn push_dabs_counted(dabs: &mut Vec<Point>, emitted: &mut usize, prev: Option<Point>, q: Point, r: f64) -> bool {
    push_dabs_within(dabs, emitted, prev, q, r, MAX_STROKE_DABS)
}

/// [`push_dabs_counted`] against a caller's own budget rather than [`MAX_STROKE_DABS`].
///
/// A caller that will not look at more than `max` dabs should build no more than `max`: a length
/// check after the vector exists bounds nothing, it only throws away what was already paid for
/// (#1520).
pub fn push_dabs_within(dabs: &mut Vec<Point>, emitted: &mut usize, prev: Option<Point>, q: Point, r: f64, max: usize) -> bool {
    let room = max.min(MAX_STROKE_DABS).saturating_sub(*emitted);
    if room == 0 || !(q.x.is_finite() && q.y.is_finite()) {
        return false;
    }
    let before = dabs.len();
    if let Some(prev) = prev {
        let dist = prev.dist(q);
        if dist.is_nan() || dist <= STATIONARY_PX {
            return false;
        }
        let n = (dist / dab_spacing(r)).ceil();
        // a hostile or degenerate segment (huge) gets no in-between dabs rather than a huge
        // allocation: 1 M dabs is far more than any on-screen stroke needs
        let n = if n.is_finite() && n <= 1_000_000.0 { n.max(0.0) as usize } else { 0 };
        // the in-between dabs and `q` together fit what is left of the stroke's budget
        let n = n.min(room);
        for k in 1..n {
            dabs.push(prev.lerp(q, k as f64 / n as f64));
        }
    }
    dabs.push(q);
    *emitted += dabs.len() - before;
    true
}

/// How much one dab paints at distance `dd` from its centre: 1 inside the hard core `hard`,
/// smoothly falling to 0 at the radius `r`.
#[inline]
pub fn dab_alpha(dd: f64, r: f64, hard: f64) -> f32 {
    if dd > r {
        0.0
    } else if dd <= hard {
        1.0
    } else {
        1.0 - smooth(hard as f32, r as f32, dd as f32)
    }
}

/// A stroke's coverage `v` after another dab paints `a` there: flow accumulates up to density.
#[inline]
pub fn accumulate(v: f32, a: f32, flow: f32, density: f32) -> f32 {
    (v + a * flow * (1.0 - v)).min(density)
}

/// Auto Mask tolerances: a pixel takes a dab's paint fully up to half of these from the dab's
/// reference, none beyond them (log2 luminance, chromaticity `rgb / Y`; see `auto_edge`).
pub const AUTO_TOL_EV: f32 = 0.5;
pub const AUTO_TOL_CHROMA: f32 = 0.25;

/// Chromaticity `rgb / Y` (as colour noise reduction uses it).
#[inline]
pub fn chromaticity(c: [f32; 3]) -> [f32; 3] {
    let y = lightcraft_color::luminance_2020(c).max(1e-6);
    [c[0] / y, c[1] / y, c[2] / y]
}

/// The output pixel a dab at `d` samples its reference colour from. The position is taken at f32
/// precision: a dab on a pixel boundary must not fall on either side of it
/// by an f64 rounding error, which depends on where the window of a zoomed view starts.
#[inline]
pub fn dab_pixel(d: Point, w: usize, h: usize) -> usize {
    let x = ((d.x as f32).floor().max(0.0) as usize).min(w - 1);
    let y = ((d.y as f32).floor().max(0.0) as usize).min(h - 1);
    y * w + x
}

/// A guided filter's linear model at each pixel (`q = a · guide + b`, coefficients averaged over
/// the windows that hold the pixel), the window mean of the filtered plane and, when asked for,
/// how much of an edge the guide has there (`var / (var + eps)`, averaged like the coefficients:
/// 0 where the guide is flat and the model is only a blur).
struct Guided {
    a: Plane,
    b: Plane,
    mean: Plane,
    edge: Option<Plane>,
}

/// The guided filter (He, Sun and Tang) of `p` steered by `guide`, both the same size: Gaussian
/// windows of `sigma` px, `eps` the regularization (in guide units squared).
fn guided_coeffs(guide: &Plane, p: &Plane, sigma: f32, eps: f32, with_edge: bool) -> Guided {
    use lightcraft_raster::blur::gaussian;
    let mi = gaussian(guide, sigma);
    let mp = gaussian(p, sigma);
    let cip = gaussian(&guide.zip_map(p, |a, b| a * b), sigma);
    let cii = gaussian(&guide.map(|a| a * a), sigma);
    let mut a = Plane::new(p.width, p.height);
    let mut b = Plane::new(p.width, p.height);
    let mut edge = Plane::new(if with_edge { p.width } else { 0 }, if with_edge { p.height } else { 0 });
    for i in 0..p.data.len() {
        let var = (cii.data[i] - mi.data[i] * mi.data[i]).max(0.0);
        let k = (cip.data[i] - mi.data[i] * mp.data[i]) / (var + eps);
        a.data[i] = k;
        b.data[i] = mp.data[i] - k * mi.data[i];
        if let Some(e) = edge.data.get_mut(i) {
            *e = var / (var + eps);
        }
    }
    Guided { a: gaussian(&a, sigma), b: gaussian(&b, sigma), mean: mp, edge: with_edge.then(|| gaussian(&edge, sigma)) }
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

/// Guided filter of `p` steered by `guide` (He et al.), clamped to 0..1: `p`'s edges snap to the
/// guide's.
pub fn guided_cross(guide: &Plane, p: &Plane, sigma: f32, eps: f32) -> Plane {
    let g = guided_coeffs(guide, p, sigma, eps, false);
    let mut q = Plane::new(p.width, p.height);
    for i in 0..q.data.len() {
        q.data[i] = (g.a.data[i] * guide.data[i] + g.b.data[i]).clamp(0.0, 1.0);
    }
    q
}

/// [`guided_cross`] in its subsampled form (He and Sun, "Fast Guided Filter", 2015, as
/// [`crate::local::guided_fast`] is of the self-guided filter, at its step), in place and
/// unclamped, for a `p` that is smooth at the window's scale (a mask enlarged from a model's grid):
/// the linear model is fitted on both planes box-reduced to about 3 px of window, sampled
/// bilinearly and applied to the full-resolution guide, which is where the edge comes from. A
/// pixel moves to the filtered value by `weight` of its window mean of `p` times how much of an
/// edge the guide has there (0 keeps it exactly: where the photo is flat the filter could only
/// blur `p`). Extra memory: the reduced planes only (the coefficients are sampled per pixel, not
/// enlarged into planes).
fn guided_cross_fast(guide: &Plane, p: &mut Plane, sigma: f32, eps: f32, weight: impl Fn(f32) -> f32 + Sync + Send) {
    use lightcraft_raster::resample::{Filter, resize};
    let (w, h) = (p.width, p.height);
    if guide.width != w || guide.height != h || w == 0 || h == 0 || !sigma.is_finite() {
        return;
    }
    // (a window past the whole frame fits one model to it all)
    let sigma = sigma.clamp(0.5, w.max(h) as f32);
    let s = crate::local::guided_fast_step(sigma);
    let (lw, lh) = (w.div_ceil(s).max(1), h.div_ceil(s).max(1));
    let g = guided_coeffs(&resize(guide, lw, lh, Filter::Box), &resize(p, lw, lh, Filter::Box), sigma / s as f32, eps, true);
    let Some(edge) = &g.edge else {
        return;
    };
    // (the reduced planes span the same frame: their pixel per full pixel)
    let (kx, ky) = (lw as f32 / w as f32, lh as f32 / h as f32);
    for_rows(&mut p.data, w, |y, row| {
        let fy = (y as f32 + 0.5) * ky;
        for (x, (v, i)) in row.iter_mut().zip(guide.row(y)).enumerate() {
            let fx = (x as f32 + 0.5) * kx;
            let k = weight(bilinear(&g.mean, fx, fy));
            // (no edge in the photo: nothing to follow, keep the sample)
            let k = if k > 0.0 { k * smooth(0.05, 1.0, bilinear(edge, fx, fy)) } else { 0.0 };
            if k > 0.0 {
                let q = bilinear(&g.a, fx, fy) * i + bilinear(&g.b, fx, fy);
                *v += (q - *v) * k;
            }
        }
    });
}

/// Whether the strokes of one brush mask hold more dabs than the mask's shared budget ([`MAX_STROKE_DABS`]), so that
/// rasterizing it would leave later strokes (an erase among them) unapplied. Callers that can fail check this and
/// report an error rather than render a wrong mask.
pub fn brush_over_budget(strokes: &[BrushStroke], frame: &Frame, w: usize, h: usize) -> bool {
    let mut room = MAX_STROKE_DABS;
    for s in strokes {
        if s.points.is_empty() {
            continue;
        }
        if room == 0 {
            return true;
        }
        let n = brush_dabs_within(s, frame, w, h, room).dabs.len();
        if n >= room {
            // the budget is exactly filled, or the stroke was cut off at it: one more dab says which (a stroke
            // already at its own cap [`MAX_STROKE_DABS`] is cut off, whatever it would have held)
            if room >= MAX_STROKE_DABS || brush_dabs_within(s, frame, w, h, room + 1).dabs.len() > room {
                return true;
            }
        }
        room -= n;
    }
    false
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_cache;
#[cfg(test)]
mod tests_color_range;
#[cfg(test)]
mod tests_edges;
#[cfg(test)]
mod tests_grid;
#[cfg(test)]
mod tests_matting;
#[cfg(test)]
mod tests_people;
#[cfg(test)]
mod tests_vision_edges;
