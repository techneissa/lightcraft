//! Masking and Remove (spot) commands on the active photo.

use lightcraft_develop::{
    BrushStroke, LocalAdjustments, MAX_COLOR_RANGE_SAMPLES, MAX_RED_EYES, Mask, MaskComponent, MaskOp, MaskShape, ObjectBox, RedEye, Spot, SpotFill,
    SpotMode,
};
use lightcraft_geom::Point;
use serde_json::{Value, json};

use super::lama::{check_fill, describe, fill_param};
use super::{CommandSpec, bad, bool_or, cmd, f64_or, has_active, ok, point, str_param};
use crate::segment::{Click, MAX_BOXES, MAX_CLICKS, NewPart};
use crate::{Result, Session};

/// How many colours `mask.sampleColor` keeps in a colour range (clicks and boxes together; ⇧ adds until then).
const PICKED_COLORS: usize = 5;
/// How many colours one box dragged with the eyedropper may add.
const BOX_COLORS: usize = 4;

/// Caps a colour-range shape's sample list at [`MAX_COLOR_RANGE_SAMPLES`] (render cost is pixels x samples),
/// and sanitizes a depth-range shape's bounds and feathers to `0..=1` with `lo <= hi`.
fn sanitize_shape(shape: &mut MaskShape) {
    if let MaskShape::ColorRange { samples, .. } = shape {
        samples.truncate(MAX_COLOR_RANGE_SAMPLES);
    } else if let Some((lo, hi, lf, hf)) = shape.depth_range_params() {
        *shape = MaskShape::depth_range(lo, hi, lf, hf);
    }
}

/// Sample the photo's normalized depth (`0` near .. `1` far) at a single normalized image point `at`,
/// using the median of a tiny 3×3 neighbourhood around the mapped point (`None` if outside `[0, 1]²`).
fn sample_depth_point(field: &lightcraft_relight::Field, at: Point, map_pt: &impl Fn(Point) -> Point) -> Option<f64> {
    if !(at.x.is_finite() && at.y.is_finite() && (0.0..=1.0).contains(&at.x) && (0.0..=1.0).contains(&at.y)) {
        return None;
    }
    let q = map_pt(at);
    if !(q.x.is_finite() && q.y.is_finite() && (0.0..=1.0).contains(&q.x) && (0.0..=1.0).contains(&q.y)) {
        return None;
    }
    let (dx, dy) = (1.0 / field.width.max(1) as f64, 1.0 / field.height.max(1) as f64);
    let mut vals = Vec::with_capacity(9);
    for oy in -1..=1 {
        for ox in -1..=1 {
            let u = (q.x + f64::from(ox) * dx).clamp(0.0, 1.0) as f32;
            let v = (q.y + f64::from(oy) * dy).clamp(0.0, 1.0) as f32;
            let d = field.norm_depth_at(u, v);
            if d.is_finite() {
                vals.push(d);
            }
        }
    }
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(f32::total_cmp);
    Some(f64::from(vals[vals.len() / 2]))
}

/// Sample the photo's normalized depth span `(lo, hi)` over a normalized image rectangle `(a, b)`,
/// using the 5th and 95th percentiles across a 24×24 grid inside the clipped rectangle (`None` if outside).
fn sample_depth_box(field: &lightcraft_relight::Field, a: Point, b: Point, map_pt: &impl Fn(Point) -> Point) -> Option<(f64, f64)> {
    if !(a.x.is_finite() && a.y.is_finite() && b.x.is_finite() && b.y.is_finite()) {
        return None;
    }
    let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
    let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
    if x1 < 0.0 || x0 > 1.0 || y1 < 0.0 || y0 > 1.0 {
        return None;
    }
    let (x0, x1) = (x0.clamp(0.0, 1.0), x1.clamp(0.0, 1.0));
    let (y0, y1) = (y0.clamp(0.0, 1.0), y1.clamp(0.0, 1.0));
    const N: usize = 24;
    let mut vals = Vec::with_capacity(N * N);
    for iy in 0..N {
        let ty = if N > 1 { iy as f64 / (N - 1) as f64 } else { 0.5 };
        let y = y0 + (y1 - y0) * ty;
        for ix in 0..N {
            let tx = if N > 1 { ix as f64 / (N - 1) as f64 } else { 0.5 };
            let x = x0 + (x1 - x0) * tx;
            let q = map_pt(Point::new(x, y));
            if q.x.is_finite() && q.y.is_finite() && (0.0..=1.0).contains(&q.x) && (0.0..=1.0).contains(&q.y) {
                let d = field.norm_depth_at(q.x as f32, q.y as f32);
                if d.is_finite() {
                    vals.push(d);
                }
            }
        }
    }
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(f32::total_cmp);
    let (lo_i, hi_i) = if vals.len() >= 10 {
        (((vals.len() - 1) as f64 * 0.05).round() as usize, ((vals.len() - 1) as f64 * 0.95).round() as usize)
    } else {
        (0, vals.len() - 1)
    };
    Some((f64::from(vals[lo_i]), f64::from(vals[hi_i])))
}

fn shape_from(kind: &str, p: &Value, c: &str) -> Result<MaskShape> {
    Ok(match kind {
        "brush" => MaskShape::Brush { strokes: vec![] },
        "linear" => {
            MaskShape::Linear { start: point(p, "start").unwrap_or(Point::new(0.5, 0.25)), end: point(p, "end").unwrap_or(Point::new(0.5, 0.6)) }
        }
        "radial" => MaskShape::Radial {
            center: point(p, "center").unwrap_or(Point::new(0.5, 0.5)),
            rx: f64_or(p, "rx", 0.22),
            ry: f64_or(p, "ry", 0.16),
            angle: f64_or(p, "angle", 0.0),
            feather: f64_or(p, "feather", 50.0),
            invert: bool_or(p, "invert", false),
        },
        "sky" => MaskShape::Sky { seg: seg_param(p), detail: vec![], edge: 0.0 },
        "subject" => MaskShape::Subject { seg: seg_param(p), detail: vec![], edge: 0.0 },
        "background" => MaskShape::Background { seg: seg_param(p), detail: vec![], edge: 0.0 },
        "luminanceRange" => MaskShape::LuminanceRange {
            lo: f64_or(p, "lo", 0.6),
            hi: f64_or(p, "hi", 1.0),
            lo_feather: f64_or(p, "loFeather", 0.1),
            hi_feather: f64_or(p, "hiFeather", 0.1),
        },
        "depthRange" => {
            let lo = f64_or(p, "lo", 0.0);
            let hi = f64_or(p, "hi", 0.5);
            let feather = f64_or(p, "feather", 0.1);
            let lf = p.get("loFeather").or_else(|| p.get("lo_feather")).and_then(Value::as_f64).unwrap_or(feather);
            let hf = p.get("hiFeather").or_else(|| p.get("hi_feather")).and_then(Value::as_f64).unwrap_or(feather);
            MaskShape::depth_range(lo, hi, lf, hf)
        }
        "colorRange" => {
            let samples: Vec<[f64; 3]> = p
                .get("samples")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|s| Some([s.get(0)?.as_f64()?, s.get(1)?.as_f64()?, s.get(2)?.as_f64()?]))
                        .take(MAX_COLOR_RANGE_SAMPLES)
                        .collect()
                })
                .unwrap_or_default();
            let refine = p.get("range").and_then(Value::as_f64).unwrap_or_else(|| f64_or(p, "refine", 50.0));
            let tuning = lightcraft_develop::ColorRangeTuning {
                hue_range: f64_or(p, "hueRange", 50.0),
                sat_range: f64_or(p, "satRange", 50.0),
                lum_range: f64_or(p, "lumRange", 50.0),
                softness: f64_or(p, "softness", 50.0),
            }
            .sanitized();
            MaskShape::ColorRange { samples, refine, tuning: Some(tuning) }
        }
        "object" => MaskShape::Object {
            hint: points(p, "points"),
            exclude: points(p, "exclude"),
            boxes: boxes_param(p, c)?,
            seg: seg_param(p),
            detail: vec![],
            edge: 0.0,
        },
        "prompt" => MaskShape::Prompt {
            text: str_param(p, "text").unwrap_or_default().trim().to_string(),
            seg: seg_param(p),
            detail: vec![],
            edge: 0.0,
            region: region_param(p, c)?,
        },
        other => {
            return Err(bad(
                c,
                format!(
                    "unknown mask kind `{other}` (brush|linear|radial|sky|subject|background|luminanceRange|depthRange|colorRange|object|prompt)"
                ),
            ));
        }
    })
}

/// The result key telling the caller a new Sky, Subject or Background is the rough estimate, made without a model
/// (`legacySky` / `legacySubject`), so it can say so once: the panel marks the part itself
/// ([`Session::is_rough_ai_mask`]).
fn legacy_key(s: &Session, shape: &MaskShape) -> Option<&'static str> {
    if !s.is_rough_ai_mask(shape) {
        return None;
    }
    Some(if matches!(shape, MaskShape::Sky { .. }) { "legacySky" } else { "legacySubject" })
}

fn with_legacy(mut out: Value, key: Option<&str>) -> Value {
    if let (Some(key), Some(o)) = (key, out.as_object_mut()) {
        o.insert(key.into(), json!(true));
    }
    out
}

/// `[[x, y], …]` normalized points under `key`.
fn points(p: &Value, key: &str) -> Vec<Point> {
    p.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect())
        .unwrap_or_default()
}

const BOX_SHAPE: &str = "a box must be {x0, y0, x1, y1, exclude?}, normalized 0..1, with an inside";

/// An Object box `{x0, y0, x1, y1, exclude?}` (normalized, corners in any order; issue #490); `exclude` from `exclude`
/// when the value has none. `None` when malformed or without an inside.
fn box_param(v: &Value, exclude: bool) -> Option<ObjectBox> {
    let n = |k: &str| v.get(k).and_then(Value::as_f64);
    let exclude = v.get("exclude").and_then(Value::as_bool).unwrap_or(exclude);
    ObjectBox::around([Point::new(n("x0")?, n("y0")?), Point::new(n("x1")?, n("y1")?)], exclude)
}

/// An Object's boxes (`boxes: [{x0, y0, x1, y1, exclude?}, …]`); a malformed one is an error.
fn boxes_param(p: &Value, c: &str) -> Result<Vec<ObjectBox>> {
    let Some(a) = p.get("boxes").filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let a = a.as_array().ok_or_else(|| bad(c, BOX_SHAPE))?;
    a.iter().map(|v| box_param(v, false).and_then(|b| b.clipped()).ok_or_else(|| bad(c, BOX_SHAPE))).collect()
}

/// The part of the photo a Describe looks in (`region: [x0, y0, x1, y1]`, normalized; issue #281), cleaned by
/// [`lightcraft_develop::prompt_region`]: `None` when absent, or when it is (nearly) the whole photo. Malformed is an
/// error.
fn region_param(p: &Value, c: &str) -> Result<Option<[f64; 4]>> {
    let Some(v) = p.get("region").filter(|v| !v.is_null()) else { return Ok(None) };
    let r: [f64; 4] = serde_json::from_value(v.clone()).map_err(|_| bad(c, "`region` must be [x0, y0, x1, y1], normalized 0..1"))?;
    if !r.iter().all(|v| v.is_finite()) {
        return Err(bad(c, "`region` must be [x0, y0, x1, y1], normalized 0..1"));
    }
    Ok(lightcraft_develop::prompt_region(r))
}

/// A segmentation passed in (`seg`: a stored or replayed AI mask; the model isn't needed).
fn seg_param(p: &Value) -> Option<lightcraft_develop::SegMask> {
    p.get("seg").and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// What a new AI shape still needs once it is added.
enum Later {
    Nothing,
    /// Background mode: these Object clicks and boxes are segmented on the worker.
    Clicks(Vec<Point>, Vec<Point>, Vec<ObjectBox>),
    /// Background mode: the Describe selection (in that part of the photo) is computed first; the mask is added when
    /// found.
    Text(String, Option<[f64; 4]>),
    /// Background mode: the Subject, Sky or Background selection is computed first; the mask (or
    /// part) is added when found, as for Describe, so no rough mask shows while SAM 3 runs.
    Concept(super::concepts::Concept),
    /// Background mode: Depth Range started finding the photo's depth; report its status in the result.
    Depth,
}

/// Compute the segmentation of a new AI shape (Object with clicks, Prompt) — or, in background
/// mode, say what to queue. An Object without clicks stays empty until the photo is clicked
/// (the photo is analyzed meanwhile); a Prompt that matches nothing is an error. Shapes given
/// with their `seg` need no model.
fn resolve_ai(s: &mut Session, shape: &mut MaskShape, c: &str) -> Result<Later> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let background = s.segmenter.background;
    match shape {
        MaskShape::Object { seg: Some(_), .. }
        | MaskShape::Prompt { seg: Some(_), .. }
        | MaskShape::Subject { seg: Some(_), .. }
        | MaskShape::Sky { seg: Some(_), .. }
        | MaskShape::Background { seg: Some(_), .. } => {}
        MaskShape::Object { hint, exclude, boxes, .. } if (!hint.is_empty() || !boxes.is_empty()) && background => {
            // refused here, not when the worker later fails at the model's limit after "pending"
            crate::segment::check_object_prompt(&clicks_of(hint, exclude), boxes).map_err(ai_err)?;
            s.segmenter.require_model()?;
            return Ok(Later::Clicks(std::mem::take(hint), std::mem::take(exclude), std::mem::take(boxes)));
        }
        MaskShape::Object { hint, exclude, boxes, seg, .. } if !hint.is_empty() || !boxes.is_empty() => {
            *seg = Some(segment(s, |s| s.segment_object_prompt(id, &clicks_of(hint, exclude), boxes))?);
        }
        MaskShape::Object { .. } => {
            // the clicks come later: refuse an Object mask that could never be computed (no
            // model) rather than leave an empty one; in the app, analyze the photo meanwhile
            s.segmenter.require_model()?;
            if background {
                segment(s, |s| s.segment_prepare(id))?;
            }
        }
        MaskShape::Prompt { text, region, .. } if background => {
            s.segmenter.require_model()?;
            if text.trim().is_empty() {
                return Err(ai_err("describe what to select"));
            }
            return Ok(Later::Text(text.clone(), *region));
        }
        MaskShape::Prompt { text, seg, region, .. } => {
            use crate::segment::describe_messages;
            if text.trim().is_empty() {
                return Err(ai_err("describe what to select"));
            }
            let found = segment(s, |s| s.segment_text_in(id, text, *region).map_err(|e| describe_messages::failed(text, &e)))?;
            *seg = Some(found.ok_or_else(|| ai_err(describe_messages::not_found(text, region.is_some())))?);
        }
        MaskShape::Subject { seg: None, .. } | MaskShape::Sky { seg: None, .. } | MaskShape::Background { seg: None, .. }
            if super::concepts::wanted(s, id, shape) =>
        {
            let Some(c) = super::concepts::of(shape) else { return Ok(Later::Nothing) };
            if background {
                return Ok(Later::Concept(c));
            }
            let found = s.segment_concept(id, &c).map_err(ai_err)?;
            super::concepts::store(shape, found, &c)?;
        }
        MaskShape::DepthRange { .. } => {
            if background {
                s.relight_prepare(id);
                return Ok(Later::Depth);
            }
            if s.relight_made(id).is_none() {
                s.relight_find_now(id).map_err(ai_err)?;
            }
        }
        _ => {}
    }
    Ok(Later::Nothing)
}

/// Queue what a new AI component (component `comp` of mask `mask`) still needs.
fn queue_later(s: &mut Session, later: Later, mask: u32, comp: usize, mut out: Value) -> Result<Value> {
    out["id"] = json!(mask);
    match later {
        Later::Nothing | Later::Text(..) | Later::Concept(_) => {}
        Later::Clicks(hint, exclude, boxes) => {
            let id = s.active().ok_or_else(|| ai_err("no active photo"))?;
            segment(s, |s| s.segment_clicks_later(id, mask, comp, hint, exclude, boxes))?;
            out["pending"] = json!(true);
        }
        Later::Depth => {
            if let Some(id) = s.active() {
                out["depth"] = s.relight_status(id);
            }
        }
    }
    Ok(out)
}

/// AI mask failures are shown as they are (not as "invalid parameters").
fn ai_err(msg: impl Into<String>) -> crate::EngineError {
    crate::EngineError::Other(msg.into())
}

/// A segmentation call: the model is checked first, so a missing one is [`crate::EngineError::ModelMissing`]
/// (the segmenter's own errors are text).
pub(super) fn segment<T>(s: &mut Session, f: impl FnOnce(&mut Session) -> std::result::Result<T, String>) -> Result<T> {
    s.segmenter.require_model()?;
    f(s).map_err(ai_err)
}

pub(crate) fn clicks_of(include: &[Point], exclude: &[Point]) -> Vec<Click> {
    include.iter().map(|p| Click { at: *p, include: true }).chain(exclude.iter().map(|p| Click { at: *p, include: false })).collect()
}

pub(super) fn masks_edit(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut Vec<Mask>, &mut Option<u32>) -> Result<()>) -> Result<Value> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    let mut active = s.active_mask;
    // the Lens Blur focus follows its mask: a deleted one stops being the focus, so a new mask
    // that gets its id (the next id is the highest + 1) doesn't turn into it
    let focus = d.lens_blur.focus_mask.filter(|f| d.masks.iter().any(|m| m.id == *f));
    f(&mut d.masks, &mut active)?;
    d.lens_blur.focus_mask = focus.filter(|f| d.masks.iter().any(|m| m.id == *f));
    let empty = d.masks.is_empty();
    s.set_develop(id, d, label)?;
    if active != s.active_mask {
        s.active_component = None;
    }
    s.active_mask = active;
    s.reconcile_segmenter();
    if empty && matches!(c, "mask.delete" | "mask.deleteAll" | "mask.component") {
        s.segmenter.cancel_all();
    }
    // (a deleted mask's Find Subject request must not fill a later mask that takes its id)
    s.forget_stale_subject_requests();
    Ok(json!({"activeMask": active}))
}

/// Most pieces a tapered ⇧-click segment is cut into.
const MAX_TAPER_STEPS: usize = 64;

/// The strokes a ⇧-click adds: `to` drawn on from point `from`, the last point of stroke `last` (a straight segment
/// to `to`'s first point, then the rest of `to`). When the brush's size, feather or flow changed since `last`, the
/// segment is cut into pieces whose values step from `last`'s to `to`'s, so the line tapers; strokes combine by their
/// maximum, so the pieces join without building up.
fn connected_strokes(from: Point, last: &BrushStroke, to: BrushStroke) -> Vec<BrushStroke> {
    let Some(&first) = to.points.first() else { return vec![to] };
    let same = |a: f64, b: f64| (a - b).abs() <= 1e-9;
    // pen pressure along the line: the last dab's at its start, the click's at its end (none when neither has any)
    let pressured = !last.pressure.is_empty() || !to.pressure.is_empty();
    let (p_from, p_to) = (last.pressure_at(0), to.pressure_at(0));
    if same(last.size, to.size) && same(last.feather, to.feather) && same(last.flow, to.flow) {
        let mut points = Vec::with_capacity(to.points.len() + 1);
        points.push(from);
        points.extend(to.points.iter().copied());
        let pressure = if pressured { std::iter::once(p_from).chain((0..to.points.len()).map(|i| to.pressure_at(i))).collect() } else { Vec::new() };
        return vec![BrushStroke { points: points.into(), pressure: pressure.into(), ..to }];
    }
    // about 5% of size, or 2 points of feather or flow, per piece
    let ratio = if last.size > 0.0 && to.size > 0.0 { (to.size / last.size).ln().abs() / 1.05f64.ln() } else { 0.0 };
    let needed = [ratio, (to.feather - last.feather).abs() / 2.0, (to.flow - last.flow).abs() / 2.0]
        .into_iter()
        .filter(|v| v.is_finite())
        .fold(1.0f64, f64::max);
    let steps = (needed.ceil() as usize).clamp(1, MAX_TAPER_STEPS);
    let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let at = |t: f64| Point::new(lerp(from.x, first.x, t), lerp(from.y, first.y, t));
    let mut out: Vec<BrushStroke> = (0..steps)
        .map(|i| {
            let (t0, t1) = (i as f64 / steps as f64, (i + 1) as f64 / steps as f64);
            let p = |t: f64| (f64::from(p_from) + (f64::from(p_to) - f64::from(p_from)) * t) as f32;
            BrushStroke {
                points: vec![at(t0), at(t1)].into(),
                size: lerp(last.size, to.size, t1),
                feather: lerp(last.feather, to.feather, t1),
                flow: lerp(last.flow, to.flow, t1),
                pressure: if pressured { vec![p(t0), p(t1)].into() } else { std::sync::Arc::default() },
                ..to.clone()
            }
        })
        .collect();
    if to.points.len() > 1 {
        out.push(to);
    }
    out
}

pub(super) fn parse_mask_id(v: &Value, c: &str) -> Result<u32> {
    v.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| bad(c, "`id` must be a non-negative integer that fits in u32"))
}

/// Omitted or null targets keep the command's default; malformed explicit targets never do.
fn optional_mask_id(p: &Value, c: &str) -> Result<Option<u32>> {
    p.get("id").filter(|v| !v.is_null()).map(|v| parse_mask_id(v, c)).transpose()
}

pub(super) fn mask_id(p: &Value, active: Option<u32>, c: &str) -> Result<u32> {
    optional_mask_id(p, c)?.or(active).ok_or_else(|| bad(c, "no mask selected (give `id`)"))
}

pub(super) fn optional_index(p: &Value, key: &str, c: &str) -> Result<Option<usize>> {
    p.get(key)
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| bad(c, format!("`{key}` must be a non-negative integer that fits in usize")))
        })
        .transpose()
}

pub(super) fn find(masks: &mut [Mask], id: u32, c: &str) -> Result<usize> {
    masks.iter().position(|m| m.id == id).ok_or_else(|| bad(c, format!("no mask {id}")))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mask.add",
            "Create New Mask",
            [],
            None,
            "{kind: brush|linear|radial|sky|subject|background|luminanceRange|depthRange|colorRange|object|prompt, ...shape params (start/end, center/rx/ry/angle/feather, lo/hi/loFeather/hiFeather…; object: points/exclude [[x,y],…], boxes [{x0,y0,x1,y1,exclude?},…] (the object inside each box; exclude: taken away); prompt: text, region? [x0,y0,x1,y1] normalized, looked in only; object/prompt: seg? a stored segmentation, no model needed), name?, interaction?: number} — object/prompt need the SAM 3 model; sky, subject and background use the selection model when it is there, otherwise the rough estimate, and the result says so (legacySky: true, legacySubject: true); depthRange needs photo depth or the depth model; in the app a prompt returns {pending} and the mask appears when found",
            has_active,
            |s, p| {
                let kind = str_param(p, "kind").unwrap_or("radial").to_string();
                let mut shape = shape_from(&kind, p, "mask.add")?;
                let shape_kind = shape.clone();
                let later = resolve_ai(s, &mut shape, "mask.add")?;
                s.segmenter.attach_refined(&mut shape);
                let legacy = legacy_key(s, &shape);
                let name = str_param(p, "name").map(str::to_string);
                if let Later::Text(text, region) = &later {
                    let id = s.active().ok_or_else(|| bad("mask.add", "no active photo"))?;
                    let part = NewPart { mask: None, op: "add".into(), name, invert: false };
                    segment(s, |s| s.segment_text_later(id, part, text, *region))?;
                    return Ok(json!({"pending": true}));
                }
                if let Later::Concept(concept) = &later {
                    let id = s.active().ok_or_else(|| bad("mask.add", "no active photo"))?;
                    let part = NewPart { mask: None, op: "add".into(), name, invert: false };
                    s.segment_concept_later(id, part, concept).map_err(ai_err)?;
                    return Ok(json!({"pending": true}));
                }
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                // the effect last applied to a mask of this kind
                let tool = match &shape {
                    MaskShape::Prompt { text, .. } if text == "sky" => "sky",
                    _ => &kind,
                };
                let adjust = super::mask_effects::new_mask_adjust(s, tool);
                let out = masks_edit(s, "mask.add", "Add Mask", |masks, active| {
                    masks.push(Mask {
                        id: next,
                        name: name.unwrap_or_else(|| super::mask_names::next(masks, &kind)),
                        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
                        adjust,
                        decontaminate: super::decontaminate::default_for(&kind, &shape_kind),
                        ..Default::default()
                    });
                    *active = Some(next);
                    Ok(())
                })?;
                queue_later(s, later, next, 0, out).map(|out| with_legacy(out, legacy))
            }
        ),
        cmd!(
            "mask.addComponent",
            "Add/Subtract/Intersect Mask",
            [],
            None,
            "{id?: maskId, op: add|subtract|intersect, kind, ...shape params, interaction?: number}",
            has_active,
            |s, p| {
                let kind = str_param(p, "kind").unwrap_or("brush").to_string();
                let op: MaskOp =
                    serde_json::from_value(p.get("op").cloned().unwrap_or(json!("add"))).map_err(|e| bad("mask.addComponent", e.to_string()))?;
                let active = s.active_mask;
                let mid = mask_id(p, active, "mask.addComponent")?;
                let id = s.active().ok_or_else(|| bad("mask.addComponent", "no active photo"))?;
                if !s.develop_of(id).is_some_and(|d| d.masks.iter().any(|m| m.id == mid)) {
                    return Err(bad("mask.addComponent", format!("no mask {mid}")));
                }
                let mut shape = shape_from(&kind, p, "mask.addComponent")?;
                let later = resolve_ai(s, &mut shape, "mask.addComponent")?;
                s.segmenter.attach_refined(&mut shape);
                let legacy = legacy_key(s, &shape);
                if let Later::Text(text, region) = &later {
                    let op = p.get("op").and_then(Value::as_str).unwrap_or("add");
                    let part = NewPart { mask: Some(mid), op: op.into(), name: None, invert: bool_or(p, "invert", false) };
                    segment(s, |s| s.segment_text_later(id, part, text, *region))?;
                    return Ok(json!({"pending": true}));
                }
                if let Later::Concept(concept) = &later {
                    let op = p.get("op").and_then(Value::as_str).unwrap_or("add");
                    let part = NewPart { mask: Some(mid), op: op.into(), name: None, invert: bool_or(p, "invert", false) };
                    s.segment_concept_later(id, part, concept).map_err(ai_err)?;
                    return Ok(json!({"pending": true}));
                }
                let mut comp = 0;
                let out = masks_edit(s, "mask.addComponent", "Edit Mask", |masks, _| {
                    let i = find(masks, mid, "mask.addComponent")?;
                    masks[i].components.push(MaskComponent { name: None, op, invert: bool_or(p, "invert", false), shape });
                    comp = masks[i].components.len() - 1;
                    Ok(())
                })?;
                queue_later(s, later, mid, comp, out).map(|out| with_legacy(out, legacy))
            }
        ),
        cmd!(
            "mask.brushStroke",
            "Brush Stroke",
            [],
            None,
            "{id?: maskId, points: [[x,y],…] normalized, size?: fraction of long edge (0.03), feather?, flow?, density?, erase?: bool, autoMask?: bool, component?: index of the brush part to paint into (default: the selected part when it is a brush part, else the mask's last), pressure?: [p,…] pen pressure 0..1 per point (scales each dab's size and flow; omitted: full), connect?: bool — start from the last point of the mask's last stroke (⇧-click), size / feather / flow tapering from that stroke's to these, continue?: bool — the stroke being painted, sent again as it grows: it replaces the mask's last stroke, so its effect shows while painting, interaction?: number} → {activeMask, connected}",
            has_active,
            |s, p| {
                let pts: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad("mask.brushStroke", "missing points"))?
                    .iter()
                    .filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?)))
                    .collect();
                let pts_len = pts.len();
                let d = BrushStroke::default();
                let stroke = BrushStroke {
                    points: pts.into(),
                    size: f64_or(p, "size", d.size),
                    feather: f64_or(p, "feather", d.feather),
                    flow: f64_or(p, "flow", d.flow),
                    density: f64_or(p, "density", d.density),
                    erase: bool_or(p, "erase", false),
                    auto_mask: bool_or(p, "autoMask", false),
                    pressure: pressure_list(p.get("pressure"), pts_len)?.into(),
                };
                let connect = bool_or(p, "connect", false);
                let again = bool_or(p, "continue", false);
                let mut connected = false;
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                let want = optional_mask_id(p, "mask.brushStroke")?.or(s.active_mask);
                let selected = s.active_component;
                let adjust = super::mask_effects::new_mask_adjust(s, "brush");
                let mut painted: Option<(u32, usize)> = None;
                let mut out = masks_edit(s, "mask.brushStroke", "Brush", |masks, active| {
                    let i = match want.and_then(|m| masks.iter().position(|x| x.id == m)) {
                        Some(i) => i,
                        None => {
                            masks.push(Mask { id: next, name: super::mask_names::next(masks, "brush"), adjust, ..Default::default() });
                            *active = Some(next);
                            masks.len() - 1
                        }
                    };
                    let m = &mut masks[i];
                    // the part to paint into: the one asked for, else the selected one, else the last brush part
                    let target = super::mask_parts::brush_target(m, p, selected, "mask.brushStroke")?;
                    painted = Some((m.id, target.unwrap_or(m.components.len())));
                    if let Some(MaskComponent { shape: MaskShape::Brush { strokes }, .. }) = target.and_then(|k| m.components.get_mut(k)) {
                        // the previous stroke's end and its brush values (not its points)
                        let anchor = strokes.last().filter(|_| connect).and_then(|l| {
                            Some((
                                *l.points.last()?,
                                BrushStroke {
                                    points: std::sync::Arc::default(),
                                    size: l.size,
                                    feather: l.feather,
                                    flow: l.flow,
                                    // the pressure the last dab was painted with, when the stroke recorded any
                                    pressure: if l.pressure.is_empty() {
                                        std::sync::Arc::default()
                                    } else {
                                        vec![l.pressure_at(l.points.len().saturating_sub(1))].into()
                                    },
                                    ..BrushStroke::default()
                                },
                            ))
                        });
                        match anchor {
                            Some((from, last)) => {
                                strokes.extend(connected_strokes(from, &last, stroke));
                                connected = true;
                            }
                            // the stroke being painted, sent again as it grew: it replaces itself
                            None => match strokes.last_mut() {
                                Some(last) if again => *last = stroke,
                                _ => strokes.push(stroke),
                            },
                        }
                    } else {
                        m.components.push(MaskComponent {
                            name: None,
                            op: MaskOp::Add,
                            invert: false,
                            shape: MaskShape::Brush { strokes: vec![stroke] },
                        });
                    }
                    Ok(())
                })?;
                // painting selects the part it paints into
                s.active_component = painted;
                if let Some(o) = out.as_object_mut() {
                    o.insert("connected".into(), json!(connected));
                }
                Ok(out)
            }
        ),
        cmd!(
            "mask.update",
            "Update Mask Shape",
            [],
            None,
            "{id?, component?: index (0), shape: MaskShape JSON, interaction?: number}",
            has_active,
            |s, p| {
                let mut shape: MaskShape =
                    serde_json::from_value(p.get("shape").cloned().unwrap_or_default()).map_err(|e| bad("mask.update", e.to_string()))?;
                sanitize_shape(&mut shape);
                let comp = optional_index(p, "component", "mask.update")?.unwrap_or(0);
                let mid = mask_id(p, s.active_mask, "mask.update")?;
                // a Subject, Sky or Background without its selection asks SAM 3 here too (as `mask.add` does), so a
                // part set over MCP or the CLI is not left as the rough mask; in the app (background mode) it stays
                // rough: a result that arrives later adds a part, it can't replace this one
                if matches!(shape, MaskShape::Subject { seg: None, .. } | MaskShape::Sky { seg: None, .. } | MaskShape::Background { seg: None, .. })
                    && !s.segmenter.background
                {
                    resolve_ai(s, &mut shape, "mask.update")?;
                    s.segmenter.attach_refined(&mut shape);
                }
                masks_edit(s, "mask.update", "Edit Mask", |masks, _| {
                    let i = find(masks, mid, "mask.update")?;
                    let c = masks[i].components.get_mut(comp).ok_or_else(|| bad("mask.update", "no such component"))?;
                    c.shape = shape;
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.sampleColor",
            "Sample Mask Color",
            [],
            None,
            "{x, y: normalized image point, x2?, y2?: the opposite corner of a box to sample a range of colours from, add?: bool (⇧: add to the samples, max 5 colours), id?, component?} — the colour range of the selected mask (its first colour-range component) samples the colour there (a click: its small neighbourhood's median; a box: up to 4 colours covering it) → {samples}",
            has_active,
            |s, p| {
                let c = "mask.sampleColor";
                let mid = mask_id(p, s.active_mask, c)?;
                let comp = optional_index(p, "component", c)?;
                let (x, y) = (super::f64_req(p, "x", c)?, super::f64_req(p, "y", c)?);
                let add = p.get("add").and_then(Value::as_bool).unwrap_or(false);
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let src = s.source_now(id, crate::media::SourceLevel::Thumb).map_err(|e| bad(c, e))?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let req = lightcraft_pipeline::RenderRequest::fit(384, 384);
                let at = lightcraft_geom::Point::new(x, y);
                let corner = match (p.get("x2").and_then(Value::as_f64), p.get("y2").and_then(Value::as_f64)) {
                    (Some(x2), Some(y2)) => Some(lightcraft_geom::Point::new(x2, y2)),
                    (None, None) => None,
                    _ => return Err(bad(c, "a box needs both x2 and y2")),
                };
                let labs = match corner {
                    Some(b) => lightcraft_pipeline::color_range_box(&src, &info, &d, &req, (at, b), BOX_COLORS)
                        .ok_or_else(|| bad(c, "the box is outside the photo"))?,
                    None => vec![
                        lightcraft_pipeline::color_range_sample(&src, &info, &d, &req, at).ok_or_else(|| bad(c, "the point is outside the photo"))?,
                    ],
                };
                let mut out = Vec::new();
                masks_edit(s, c, "Color Range", |masks, _| {
                    let i = find(masks, mid, c)?;
                    let k = comp
                        .or_else(|| masks[i].components.iter().position(|x| matches!(x.shape, MaskShape::ColorRange { .. })))
                        .ok_or_else(|| bad(c, "the mask has no colour range"))?;
                    let Some(MaskShape::ColorRange { samples, .. }) = masks[i].components.get_mut(k).map(|x| &mut x.shape) else {
                        return Err(bad(c, "not a colour range component"));
                    };
                    if !add {
                        samples.clear();
                    }
                    let room = PICKED_COLORS.saturating_sub(samples.len());
                    samples.extend(labs.into_iter().take(room));
                    out = samples.clone();
                    Ok(())
                })?;
                Ok(json!({"samples": out}))
            }
        ),
        cmd!(
            "mask.sampleDepth",
            "Sample Mask Depth",
            [],
            None,
            "{x, y: normalized image point, x2?, y2?: opposite corner of a box to sample its depth span, id?, component?} — the depth range of the selected mask (its first depth-range component) samples the photo's depth there (a click centres the range on that depth; a box sets the range to the box's depth span) → {lo, hi, loFeather, hiFeather, sampled}",
            has_active,
            |s, p| {
                let c = "mask.sampleDepth";
                let mid = mask_id(p, s.active_mask, c)?;
                let comp = optional_index(p, "component", c)?;
                let (x, y) = (super::f64_req(p, "x", c)?, super::f64_req(p, "y", c)?);
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let corner = match (p.get("x2").and_then(Value::as_f64), p.get("y2").and_then(Value::as_f64)) {
                    (Some(x2), Some(y2)) => Some(Point::new(x2, y2)),
                    (None, None) => None,
                    _ => return Err(bad(c, "a box needs both x2 and y2")),
                };
                let made = match s.relight_made(id) {
                    Some(m) => m,
                    None if s.segmenter.background => {
                        s.relight_prepare(id);
                        let st = s.relight_status(id);
                        let msg = if st["finding"].as_bool() == Some(true) {
                            "still finding this photo's depth — try again once it is ready".to_string()
                        } else if let Some(e) = st["error"].as_str() {
                            format!("depth is not available: {e}")
                        } else {
                            "depth is not available for this photo yet".to_string()
                        };
                        return Err(ai_err(msg));
                    }
                    None => s.relight_find_now(id).map_err(ai_err)?,
                };
                let d = s.develop_of(id).unwrap_or_default();
                let frame = s.mask_frame(id, &d);
                let map_pt = |pt: Point| match &frame {
                    Some(f) => f.for_mask(true).norm_to_mask(pt),
                    None => pt,
                };
                let field = &made.input.field;
                let at = Point::new(x, y);
                let sampled_box = match corner {
                    Some(b) => {
                        let (slo, shi) = sample_depth_box(field, at, b, &map_pt).ok_or_else(|| bad(c, "the box is outside the photo"))?;
                        (Some((slo, shi)), None)
                    }
                    None => {
                        let val = sample_depth_point(field, at, &map_pt).ok_or_else(|| bad(c, "the point is outside the photo"))?;
                        (None, Some(val))
                    }
                };
                let mut result = (0.0, 1.0, 0.0, 0.0);
                masks_edit(s, c, "Depth Range", |masks, _| {
                    let i = find(masks, mid, c)?;
                    let k = comp
                        .or_else(|| masks[i].components.iter().position(|x| matches!(x.shape, MaskShape::DepthRange { .. })))
                        .ok_or_else(|| bad(c, "the mask has no depth range"))?;
                    let Some((cur_lo, cur_hi, lf, hf)) = masks[i].components.get(k).and_then(|x| x.shape.depth_range_params()) else {
                        return Err(bad(c, "not a depth range component"));
                    };
                    let (mut nlo, mut nhi) = match sampled_box {
                        (Some((slo, shi)), None) => (slo.clamp(0.0, 1.0), shi.clamp(0.0, 1.0)),
                        (None, Some(center)) => {
                            let half = ((cur_hi - cur_lo) * 0.5).clamp(0.04, 0.20);
                            ((center - half).clamp(0.0, 1.0), (center + half).clamp(0.0, 1.0))
                        }
                        _ => (cur_lo, cur_hi),
                    };
                    if nhi - nlo < 0.02 {
                        let mid = 0.5 * (nlo + nhi);
                        nlo = (mid - 0.01).clamp(0.0, 0.98);
                        nhi = (nlo + 0.02).min(1.0);
                    }
                    masks[i].components[k].shape = MaskShape::depth_range(nlo, nhi, lf, hf);
                    result = (nlo, nhi, lf, hf);
                    Ok(())
                })?;
                let sampled_json = match sampled_box {
                    (Some((slo, shi)), None) => json!([slo, shi]),
                    (None, Some(val)) => json!(val),
                    _ => Value::Null,
                };
                Ok(json!({
                    "lo": result.0,
                    "hi": result.1,
                    "loFeather": result.2,
                    "hiFeather": result.3,
                    "sampled": sampled_json,
                }))
            }
        ),
        cmd!(
            "mask.objectPoint",
            "Add Object Click",
            [],
            None,
            "{x, y: normalized image point | box: {x0, y0, x1, y1} normalized (the object inside it, issue #490), exclude?: bool (⌥-click or ⌥-drag: leave this part or object out), id?: maskId} — a click or a box on the selected mask's Object selection (its last Object component); SAM 3 re-segments the object → {include, exclude, boxes}",
            has_active,
            |s, p| {
                let c = "mask.objectPoint";
                let exclude = bool_or(p, "exclude", false);
                // a click, or a box drawn around an object
                let (mut at, mut drawn) = match p.get("box").filter(|v| !v.is_null()) {
                    Some(v) => {
                        let b = box_param(v, exclude).ok_or_else(|| bad(c, BOX_SHAPE))?;
                        (None, Some(b.clipped().ok_or_else(|| bad(c, "the box is outside the photo"))?))
                    }
                    None => {
                        let at = Point::new(super::f64_req(p, "x", c)?, super::f64_req(p, "y", c)?);
                        if !(0.0..=1.0).contains(&at.x) || !(0.0..=1.0).contains(&at.y) {
                            return Err(bad(c, "the point is outside the photo"));
                        }
                        (Some(at), None)
                    }
                };
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mid = mask_id(p, s.active_mask, c)?;
                // an old mask (on the corrected frame, as the click then is) goes onto the photo
                // first, and the click with it: the model works on the photo before lens
                // corrections, Upright and Transform, and reads every click there
                if let Some(cur) = s.develop_of(id).filter(|d| d.masks.iter().any(|m| m.id == mid && !m.on_photo)) {
                    if let Some(f) = s.mask_frame(id, &cur) {
                        let to_photo = |q: Point| f.for_mask(true).norm_to_mask(q);
                        // a click on the corrected frame's blank space is off the photo, not on
                        // its edge (a hair past it, from rounding, is on the edge)
                        const EDGE: f64 = 1e-6;
                        if let Some(q) = at {
                            let n = to_photo(q);
                            let on = |v: f64| v.is_finite() && (-EDGE..=1.0 + EDGE).contains(&v);
                            if !(on(n.x) && on(n.y)) {
                                return Err(bad(c, "the point is outside the photo"));
                            }
                            at = Some(Point::new(n.x.clamp(0.0, 1.0), n.y.clamp(0.0, 1.0)));
                        }
                        // a box on a turned or cropped frame: the box on the photo around all of it
                        if let Some(b) = drawn {
                            drawn =
                                Some(lightcraft_pipeline::mask_space::map_box(b, &to_photo).ok_or_else(|| bad(c, "the box is outside the photo"))?);
                        }
                    }
                    let mut on = (*cur).clone();
                    s.attach_masks(id, &cur, &mut on);
                    s.apply_silent(lightcraft_catalog::Op::SetDevelop {
                        id,
                        settings: std::sync::Arc::new(on),
                        label: "Masks".into(),
                        edited: None,
                    })?;
                }
                let d = s.develop_of(id).unwrap_or_default();
                let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| bad(c, format!("no mask {mid}")))?;
                let k = m
                    .components
                    .iter()
                    .rposition(|x| matches!(x.shape, MaskShape::Object { .. }))
                    .ok_or_else(|| bad(c, "the mask has no Object selection (add one first)"))?;
                let Some(MaskShape::Object { hint, exclude: ex, boxes, edge, .. }) = m.components.get(k).map(|x| &x.shape) else {
                    return Err(bad(c, "not an Object component"));
                };
                let (mut hint, mut ex, mut boxes, edge) = (hint.clone(), ex.clone(), boxes.clone(), *edge);
                // clicks still on their way to the model count too
                if let Some(pending) = s.segmenter.pending_clicks_at(id, mid, k) {
                    (hint, ex, boxes) = (pending.hint.clone(), pending.exclude.clone(), pending.boxes.clone());
                }
                match (at, drawn) {
                    (Some(at), _) => {
                        if hint.len() + ex.len() >= MAX_CLICKS {
                            return Err(ai_err(format!("an Object selection takes at most {MAX_CLICKS} clicks; start a new one")));
                        }
                        if exclude { ex.push(at) } else { hint.push(at) }
                    }
                    (None, Some(b)) => {
                        if boxes.len() >= MAX_BOXES {
                            return Err(ai_err(format!("an Object selection takes at most {MAX_BOXES} boxes; start a new one")));
                        }
                        boxes.push(b);
                    }
                    (None, None) => return Err(bad(c, "give x and y, or a box")),
                }
                let adds = !hint.is_empty() || boxes.iter().any(|b| !b.exclude);
                if s.segmenter.background && adds {
                    let out = json!({"include": hint.len(), "exclude": ex.len(), "boxes": boxes.len(), "pending": true});
                    segment(s, |s| s.segment_clicks_later(id, mid, k, hint, ex, boxes))?;
                    return Ok(out);
                }
                let seg = if adds { Some(segment(s, |s| s.segment_object_prompt(id, &clicks_of(&hint, &ex), &boxes))?) } else { None };
                let out = json!({"include": hint.len(), "exclude": ex.len(), "boxes": boxes.len()});
                masks_edit(s, c, "Object Mask", |masks, _| {
                    let i = find(masks, mid, c)?;
                    if let Some(comp) = masks[i].components.get_mut(k) {
                        comp.shape = MaskShape::Object { hint, exclude: ex, boxes, seg, detail: vec![], edge };
                    }
                    Ok(())
                })?;
                Ok(out)
            }
        ),
        cmd!(
            "mask.refineDetail",
            "Refine AI Mask Detail",
            [],
            None,
            "{id?: maskId, component?} — a zoomed-in SAM 3 pass over an Object/Describe selection (default: the mask's last one): the photo around it is analyzed again at a higher resolution, in the background; the mask updates when it's done → {started}",
            has_active,
            |s, p| {
                let c = "mask.refineDetail";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mid = mask_id(p, s.active_mask, c)?;
                let d = s.develop_of(id).unwrap_or_default();
                let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| bad(c, format!("no mask {mid}")))?;
                let k = match optional_index(p, "component", c)? {
                    Some(k) => k,
                    None => m
                        .components
                        .iter()
                        .rposition(|x| {
                            matches!(x.shape, MaskShape::Object { .. } | MaskShape::Prompt { .. } | MaskShape::Subject { .. } | MaskShape::Sky { .. })
                        })
                        .ok_or_else(|| bad(c, "the mask has no AI selection"))?,
                };
                let started = segment(s, |s| s.segment_detail(id, mid, k))?;
                Ok(json!({"started": started}))
            }
        ),
        cmd!(
            query "segment.prepare",
            "Prepare AI Masks",
            [],
            None,
            "{} — load SAM 3 and analyze the active photo in the background, so Object clicks are instant → {busy}",
            has_active,
            |s, _| {
                let c = "segment.prepare";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                segment(s, |s| s.segment_prepare(id))?;
                Ok(json!({"busy": s.segmenter.busy()}))
            }
        ),
        cmd!(
            query "segment.model.status",
            "AI Mask Model Status",
            [],
            None,
            "{} — whether this build has AI masks, whether the SAM 3 model is installed (and where), loaded, busy, where it runs and how long the last photo took, and the download's progress → {available, installed, dir, loaded, busy, analyzing, runOn (auto | cpu: segment.settings), backend: {device (what runs the backbone: a GPU's name, Metal GPU or CPU; null until loaded), runtime (wgpu|candle), heads (CPU|Metal GPU, and which of the parts after the backbone the GPU accelerator runs, e.g. `CPU; the necks on the GPU`), fallback (why the backbone is not on the GPU), encodeMs (last backbone run), analyzeMs (last photo's analysis before the first click)}, sizeBytes, license, licenseUrl, mirrors, download: {running, done, total, file, error, finished}}",
            super::always,
            |s, _| {
                let g = &s.segmenter;
                Ok(json!({
                    "available": crate::segment::Segmenter::AVAILABLE,
                    "installed": g.installed(),
                    "dir": g.dir.as_ref().map(|d| d.display().to_string()),
                    "remote": g.remote_endpoint(),
                    "loaded": g.loaded(),
                    "busy": g.busy(),
                    "analyzing": g.analyzing(),
                    "runOn": g.run_on().name(),
                    "backend": g.backend(),
                    "sizeBytes": crate::segment::MODEL_BYTES,
                    "license": crate::segment::LICENSE_NAME,
                    "licenseUrl": crate::segment::LICENSE_URL,
                    "mirrors": g.mirrors().len(),
                    "download": g.download_status(),
                }))
            }
        ),
        cmd!(
            query "segment.settings",
            "AI Mask Settings",
            [],
            None,
            "{runOn?: auto | cpu, engine?: coreml | graphicsCard} → {runOn, engine} — where SAM 3 runs (Settings → Performance → AI masks). `engine` (also Photo → AI Tools → AI Masks Run On) is the one tried first on a Mac: `coreml` (the default) Core ML when its conversion is installed, else the graphics card; `graphicsCard` candle on the graphics card, Core ML when that fails; choosing the engine the SAM 3 row of `models.runtime` rules out puts that row back to automatic. `runOn`: `auto` (the default) the GPU when there is one (Metal on macOS; elsewhere the parts LightCraft's wgpu kernels run, while GPU rendering is allowed, and the rest on the CPU: `segment.model.status` → `backend` says which), `cpu` all of it on the CPU on every platform (for a GPU that can't run it). Local inference only: a remote worker (`LIGHTCRAFT_SAM3_REMOTE`) runs on its Mac's Metal device either way. Kept with the app's settings; a loaded model moves at its next request",
            super::always,
            |s, p| {
                let c = "segment.settings";
                // both are checked before either is kept
                let run_on = p.get("runOn").map(|v| v.as_str().and_then(crate::segment::RunOn::parse).ok_or_else(|| bad(c, "`runOn` must be auto or cpu"))).transpose()?;
                let engine = p.get("engine").map(|v| v.as_str().and_then(crate::segment::Engine::parse).ok_or_else(|| bad(c, "`engine` must be coreml or graphicsCard"))).transpose()?;
                if let Some(run_on) = run_on {
                    s.segmenter.set_run_on(run_on).map_err(ai_err)?;
                }
                if let Some(engine) = engine {
                    s.set_sam3_engine(engine).map_err(ai_err)?;
                }
                Ok(json!({"runOn": s.segmenter.run_on().name(), "engine": s.sam3_engine().name()}))
            }
        ),
        cmd!(
            query "segment.model.download",
            "Download AI Mask Model",
            [],
            None,
            "{acknowledged: true} — download the SAM 3 model (about 3.4 GB, Meta's SAM License, not LightCraft's) in the background, from the configured mirrors; only after the user agreed to it. Watch segment.model.status; segment.model.cancel stops it (it resumes later) → {started, installed, downloading}",
            super::always,
            |s, p| {
                let c = "segment.model.download";
                if p.get("acknowledged").and_then(Value::as_bool) != Some(true) {
                    return Err(bad(
                        c,
                        format!(
                            "the SAM 3 model is a {:.1} GB download under Meta's {} ({}): pass `acknowledged: true` once the user has agreed to download it",
                            crate::segment::MODEL_BYTES as f64 / 1e9,
                            crate::segment::LICENSE_NAME,
                            crate::segment::LICENSE_URL
                        ),
                    ));
                }
                let started = s.segmenter.start_download(&s.activity).map_err(ai_err)?;
                Ok(json!({"started": started, "installed": s.segmenter.installed(), "downloading": s.segmenter.download_status().running}))
            }
        ),
        cmd!(
            query "segment.model.cancel",
            "Cancel AI Mask Model Download",
            [],
            None,
            "{} — stop the SAM 3 download (what has arrived is kept, and a new download resumes from it) → {cancelled}",
            super::always,
            |s, _| Ok(json!({"cancelled": s.segmenter.cancel_download()}))
        ),
        cmd!(
            "mask.refine",
            "Refine Mask Edges",
            [],
            None,
            "{id?, value: 0..100, interaction?: number} — the mask's edges snap to the photo's (guided filter; rendered on the CPU)",
            has_active,
            |s, p| {
                let v = f64_or(p, "value", 0.0).clamp(0.0, 100.0);
                let mid = mask_id(p, s.active_mask, "mask.refine")?;
                masks_edit(s, "mask.refine", "Refine Edges", |masks, _| {
                    let i = find(masks, mid, "mask.refine")?;
                    masks[i].refine = v;
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.adjust",
            "Set Mask Adjustments",
            [],
            None,
            "{id?, values: {exposure, contrast, highlights, shadows, whites, blacks, temp, tint, texture, clarity, dehaze, hue, saturation, sharpness, noise, moire, defringe, lens_blur, lens_blur_off, lens_blur_outside, lens_blur_boost, lens_blur_transition, color_hue, color_sat, recolor, recolor_r, recolor_g, recolor_b, recolor_range, recolor_from_r, recolor_from_g, recolor_from_b, grading: {shadows?, midtones?, highlights?, global?: {hue?, sat?, lum?}, blending?, balance?}, grading_off, amount}, interaction?: number} (recolor 0..100 with its colour as sRGB 0..1 channels, Range −100..100, Colour to Replace as sRGB 0..1 (black = automatic); `mask.recolor` takes hex colours)",
            has_active,
            |s, p| {
                let vals = p.get("values").cloned().ok_or_else(|| bad("mask.adjust", "missing values"))?;
                let mid = mask_id(p, s.active_mask, "mask.adjust")?;
                masks_edit(s, "mask.adjust", "Mask Adjustment", |masks, _| {
                    let i = find(masks, mid, "mask.adjust")?;
                    let mut v = serde_json::to_value(masks[i].adjust).unwrap_or_default();
                    lightcraft_develop::presets::deep_merge(&mut v, &vals);
                    let a: LocalAdjustments = serde_json::from_value(v).map_err(|e| bad("mask.adjust", e.to_string()))?;
                    masks[i].adjust = clamp_local(a);
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.select",
            "Select Mask",
            [],
            None,
            "{id|null, component?: index} — selects a mask, and with `component` one of its parts (null or omitted: no part)",
            has_active,
            |s, p| super::mask_parts::select(s, p)
        ),
        cmd!(
            "mask.next",
            "Next Mask",
            [],
            Some("."),
            "{} — selects the mask after the selected one in the list (the first after the last, or with none selected)",
            has_active,
            |s, _| { super::mask_parts::step(s, "mask.next", true) }
        ),
        cmd!(
            "mask.previous",
            "Previous Mask",
            [],
            Some(","),
            "{} — selects the mask before the selected one in the list (the last before the first, or with none selected)",
            has_active,
            |s, _| { super::mask_parts::step(s, "mask.previous", false) }
        ),
        cmd!("mask.delete", "Delete Mask", [], None, "{id?}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.delete")?;
            masks_edit(s, "mask.delete", "Delete Mask", |masks, active| {
                let i = find(masks, mid, "mask.delete")?;
                masks.remove(i);
                // deleting another mask (by id) keeps the selection
                if *active == Some(mid) {
                    *active = masks.last().map(|m| m.id);
                }
                Ok(())
            })
        }),
        cmd!("mask.deleteAll", "Delete All Masks", [], None, "{}", has_active, |s, _| {
            masks_edit(s, "mask.deleteAll", "Delete All Masks", |masks, active| {
                masks.clear();
                *active = None;
                Ok(())
            })
        }),
        cmd!("mask.rename", "Rename Mask", [], None, "{id?, name}", has_active, |s, p| {
            let raw = str_param(p, "name").ok_or_else(|| bad("mask.rename", "missing name"))?;
            if raw.trim().chars().count() > lightcraft_develop::mask_presets::MAX_NAME {
                return Err(bad("mask.rename", format!("a name is at most {} characters", lightcraft_develop::mask_presets::MAX_NAME)));
            }
            let mid = mask_id(p, s.active_mask, "mask.rename")?;
            masks_edit(s, "mask.rename", "Rename Mask", |masks, _| {
                let i = find(masks, mid, "mask.rename")?;
                let others = masks.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, m)| m.name.as_str());
                masks[i].name = crate::names::check_name(raw, others).map_err(|e| bad("mask.rename", e.to_string()))?;
                Ok(())
            })
        }),
        cmd!("mask.invert", "Invert Mask", [], None, "{id?}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.invert")?;
            masks_edit(s, "mask.invert", "Invert Mask", |masks, _| {
                let i = find(masks, mid, "mask.invert")?;
                // the later parts turn with it, so the whole mask selects the opposite (issue #72)
                super::mask_invert::invert(&mut masks[i]);
                Ok(())
            })
        }),
        cmd!("mask.visible", "Show/Hide Mask", [], None, "{id?, visible?: bool}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.visible")?;
            masks_edit(s, "mask.visible", "Toggle Mask", |masks, _| {
                let i = find(masks, mid, "mask.visible")?;
                masks[i].visible = bool_or(p, "visible", !masks[i].visible);
                Ok(())
            })
        }),
        cmd!(
            "mask.duplicate",
            "Duplicate Mask",
            [],
            None,
            "{id?, invert?: bool (Duplicate and Invert)} — the copy goes right after the original and is selected",
            has_active,
            |s, p| {
                let mid = mask_id(p, s.active_mask, "mask.duplicate")?;
                let invert = bool_or(p, "invert", false);
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                let label = if invert { "Duplicate and Invert Mask" } else { "Duplicate Mask" };
                masks_edit(s, "mask.duplicate", label, |masks, active| {
                    let i = find(masks, mid, "mask.duplicate")?;
                    let mut m = masks[i].clone();
                    m.id = next;
                    m.name = format!("{} copy", m.name);
                    if invert {
                        super::mask_invert::invert(&mut m);
                    }
                    masks.insert(i + 1, m);
                    *active = Some(next);
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.component",
            "Edit Mask Component",
            [],
            None,
            "{id?, component: index | components: [index…], action: invert|duplicate|delete|rename|op|toMask, name? (rename, one part; empty clears), op?: add|subtract|intersect, invert?: bool (duplicate: Duplicate and Invert)} — parts of a mask, all in one undo step; deleting the last one deletes the mask; duplicate puts the copies, in order, after the last chosen part and answers their indexes as `components`; toMask makes a new mask of the chosen parts (same effects as their mask)",
            has_active,
            |s, p| super::mask_multi::component(s, p)
        ),
        cmd!("mask.move", "Move Mask", [], None, "{id?, to?: index (0 = top), delta?: ±n} — reorder the masks list", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.move")?;
            let mut masks = s.active().and_then(|id| s.develop_of(id)).map(|d| d.masks.clone()).unwrap_or_default();
            let i = find(&mut masks, mid, "mask.move")?;
            let to = match (p.get("to").and_then(Value::as_i64), p.get("delta").and_then(Value::as_i64)) {
                (Some(t), _) => t,
                // (an agent's delta can be anything: saturate rather than overflow)
                (None, Some(d)) => (i as i64).saturating_add(d),
                (None, None) => return Err(bad("mask.move", "give `to` (index) or `delta`")),
            }
            .clamp(0, masks.len() as i64 - 1) as usize;
            if to == i {
                return Ok(json!({"activeMask": s.active_mask}));
            }
            masks_edit(s, "mask.move", "Reorder Masks", |masks, _| {
                let i = find(masks, mid, "mask.move")?;
                let m = masks.remove(i);
                masks.insert(to, m);
                Ok(())
            })
        }),
        // ---- Remove tool (spots)
        cmd!(
            "spot.findDust",
            "Find Dust Spots",
            [],
            None,
            "{sensitivity?: 0..100 (50), add?: bool (true)} — find sensor-dust spots (small soft dark spots on smooth areas) and add a heal spot on each (one undo step) → {spots: [{x, y, size}], added}",
            has_active,
            |s, p| {
                let c = "spot.findDust";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                // the uncropped photo, so positions are the spots' own coordinates
                let mut job = s.render_job(id, 1600, 1600, false, false).ok_or_else(|| bad(c, "no photo"))?;
                // (the photo's own pixels, never a smart preview's)
                s.original_job(&mut job);
                let img = job.run().rendered.map_err(|e| bad(c, e))?.image;
                let found = lightcraft_pipeline::dust::detect(&img, f64_or(p, "sensitivity", 50.0) as f32);
                let out: Vec<Value> = found.iter().map(|d| json!({"x": d.x, "y": d.y, "size": d.radius})).collect();
                if !p.get("add").and_then(Value::as_bool).unwrap_or(true) || found.is_empty() {
                    return Ok(json!({"spots": out, "added": 0}));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let base = Spot::default();
                for d in &found {
                    let mut spot = Spot {
                        mode: SpotMode::Heal,
                        points: vec![Point::new(d.x, d.y)],
                        size: d.radius.clamp(SPOT_SIZE.0, SPOT_SIZE.1),
                        feather: base.feather,
                        opacity: 100.0,
                        source_offset: None,
                        ..Default::default()
                    };
                    spot.source_offset = pick_source(s, id, &dd, &spot, None);
                    dd.spots.push(spot);
                }
                s.set_develop(id, dd, "Find Dust Spots")?;
                Ok(json!({"spots": out, "added": found.len()}))
            }
        ),
        cmd!(
            "spot.findBlemishes",
            "Find Blemishes",
            [],
            None,
            "{sensitivity?: 0..100 (50), add?: bool (true), maxPerFace?: 1..20 (6)} — find small blemishes (darker or redder round spots on skin) on the faces of the active photo and add a heal spot on each (one undo step); needs the YuNet face detector (`faces.models.download {id: \"yunet-2023mar\"}`). Faces narrower than 160 px at 1600 px, and faces with more than 12 candidates (stubble, freckles, pores), get none → {faces, spots: [{x, y, size, face}], added}",
            has_active,
            |s, p| {
                let c = "spot.findBlemishes";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let detector = super::face_detect::detector(s).map_err(|e| e.into_error(c))?;
                // the uncropped photo, so positions are the spots' own coordinates
                let mut job = s.render_job(id, 1600, 1600, false, false).ok_or_else(|| bad(c, "no photo"))?;
                s.original_job(&mut job);
                let img = job.run().rendered.map_err(|e| bad(c, e))?.image;
                let rgb: Vec<u8> = img.data.iter().flat_map(|px| [px[0], px[1], px[2]]).collect();
                let faces =
                    detector.detect(&rgb, img.width, img.height, &lightcraft_faces::yunet::Options::default()).map_err(|e| bad(c, e.to_string()))?;
                let boxes: Vec<lightcraft_pipeline::blemish::FaceBox> = faces
                    .iter()
                    .map(|f| lightcraft_pipeline::blemish::FaceBox {
                        x0: f64::from(f.x0),
                        y0: f64::from(f.y0),
                        x1: f64::from(f.x1),
                        y1: f64::from(f.y1),
                        landmarks: f.landmarks.map(|(x, y)| (f64::from(x), f64::from(y))),
                    })
                    .collect();
                let max_per_face = (f64_or(p, "maxPerFace", 6.0) as usize).clamp(1, 20);
                let mut found = lightcraft_pipeline::blemish::detect(&img, &boxes, f64_or(p, "sensitivity", 50.0) as f32);
                let mut per_face = std::collections::BTreeMap::new();
                found.retain(|b| {
                    let n = per_face.entry(b.face).or_insert(0usize);
                    *n += 1;
                    *n <= max_per_face
                });
                let out: Vec<Value> = found.iter().map(|b| json!({"x": b.x, "y": b.y, "size": b.radius, "face": b.face})).collect();
                if !p.get("add").and_then(Value::as_bool).unwrap_or(true) || found.is_empty() {
                    return Ok(json!({"faces": boxes.len(), "spots": out, "added": 0}));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let base = Spot::default();
                for b in &found {
                    let mut spot = Spot {
                        mode: SpotMode::Heal,
                        points: vec![Point::new(b.x, b.y)],
                        size: b.radius.clamp(SPOT_SIZE.0, SPOT_SIZE.1),
                        feather: base.feather,
                        opacity: 100.0,
                        source_offset: None,
                        ..Default::default()
                    };
                    spot.source_offset = pick_source(s, id, &dd, &spot, None);
                    dd.spots.push(spot);
                }
                s.set_develop(id, dd, "Find Blemishes")?;
                Ok(json!({"faces": boxes.len(), "spots": out, "added": found.len()}))
            }
        ),
        cmd!(
            "spot.add",
            "Add Remove Spot",
            [],
            None,
            "{mode?: remove|heal|clone|fill (content-aware), points: [[x,y],…], size?: fraction of long edge, feather?, opacity?, source?: [dx,dy] (default: the best match nearby), fill?: classic|lama (default classic; for remove and fill spots; LaMa needs its model, else the spot shows the Classic fill), lasso?: bool (default true: a Remove or Content-Aware stroke without `source` that ends within two brush radii of its start and encloses at least three brush discs of area beyond its own width becomes a shape covering the inside of the loop as well, with no source; refused when the loop covers most of the photo), background?: true (in the window: the best match is found on a worker and the spot is added with it a moment later, as its own undo step; returns {pending: true}; elsewhere the search runs at once)} — selects the new spot; returns {index, sourceResolved?} (sourceResolved, for a spot that copies from a source: false when it was saved without a fixed source offset), or {pending: true} while earlier spots wait for their source",
            has_active,
            |s, p| {
                let mode: SpotMode =
                    serde_json::from_value(p.get("mode").cloned().unwrap_or(json!("remove"))).map_err(|e| bad("spot.add", e.to_string()))?;
                let pts: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect())
                    .unwrap_or_default();
                if pts.is_empty() {
                    return Err(bad("spot.add", "missing points"));
                }
                let d = Spot::default();
                let fill = fill_param("spot.add", p, mode)?;
                let size = f64_or(p, "size", d.size).clamp(SPOT_SIZE.0, SPOT_SIZE.1);
                let id = s.active().ok_or_else(|| bad("spot.add", "no active photo"))?;
                let mut spot = Spot {
                    mode,
                    points: thin_spot_points(&pts, size, super::develop::crop_dims(s, id)),
                    size,
                    feather: f64_or(p, "feather", d.feather).clamp(0.0, 100.0),
                    opacity: f64_or(p, "opacity", d.opacity).clamp(0.0, 100.0),
                    source_offset: point(p, "source"),
                    fill,
                    ..Default::default()
                };
                let dd = (*s.develop_of(id).unwrap_or_default()).clone();
                // a stroke that comes back to its start covers its inside too (`spot_area::lasso`), unless it names its
                // source (then it is a stroke that copies from there) or `lasso` is false
                let lasso = bool_or(p, "lasso", true) && spot.source_offset.is_none() && super::spot_area::lasso(s, id, &dd, &mut spot)?;
                let search = spot.source_offset.is_none() && spot.mode != SpotMode::Fill;
                if super::spot_area::sourceless(&spot) {
                    // LaMa rebuilds a Remove spot from its surroundings: it reads no source and shows no pin
                    spot.source_offset = None;
                } else if search && bool_or(p, "background", false) && s.spots_in_background() {
                    // on a worker: the window never waits on the search; the spot comes with its source (`spot_source`)
                    s.add_spot_when_found(id, dd, spot);
                    let mut out = json!({"pending": true});
                    describe(s, fill, &mut out);
                    return Ok(out);
                } else if search {
                    // resolve the automatic source now: it gets a pin and stays put at every size
                    spot.source_offset = pick_source(s, id, &dd, &spot, None);
                }
                // (whether a spot that copies from a source has a fixed one)
                let resolved = (mode != SpotMode::Fill && !super::spot_area::sourceless(&spot)).then_some(spot.source_offset.is_some());
                // (behind spots still waiting for their source, it waits its turn: they keep the order they were asked in)
                let mut out = match s.add_spot_in_turn(id, spot)? {
                    Some(i) => json!({"index": i}),
                    None => json!({"pending": true}),
                };
                if let (Some(resolved), Some(_)) = (resolved, out.get("index")) {
                    out["sourceResolved"] = json!(resolved);
                }
                if lasso {
                    out["lasso"] = json!(true);
                }
                describe(s, fill, &mut out);
                Ok(out)
            }
        ),
        cmd!("spot.select", "Select Spot", [], None, "{index|null}", has_active, |s, p| {
            let n = spots_len(s);
            s.active_spot = match optional_index(p, "index", "spot.select")? {
                Some(i) if i < n => Some(i),
                Some(_) => return Err(bad("spot.select", "no such spot")),
                None => None,
            };
            Ok(json!({"activeSpot": s.active_spot}))
        }),
        cmd!(
            "spot.update",
            "Edit Spot",
            [],
            None,
            "{index? (the selected spot), move?: [dx,dy] (the target, normalized), source?: [dx,dy] (offset from the target), moveSource?: [dx,dy], size?, feather?, opacity?, mode?, fill?: classic|lama}",
            has_active,
            |s, p| {
                let c = "spot.update";
                let i = spot_index(s, p, c)?;
                let mode: Option<SpotMode> = match p.get("mode") {
                    Some(m) => Some(serde_json::from_value(m.clone()).map_err(|e| bad(c, e.to_string()))?),
                    None => None,
                };
                let fill: Option<SpotFill> = match p.get("fill").filter(|v| !v.is_null()) {
                    Some(v) => Some(v.as_str().and_then(SpotFill::from_name).ok_or_else(|| bad(c, "`fill` must be \"classic\" or \"lama\""))?),
                    None => None,
                };
                // (shaped spots, LaMa's missing source, the source a Classic Remove spot gets back: `spot_area`)
                let source = super::spot_area::update_source(s, c, i, p, mode, fill)?;
                spots_edit(s, c, "Edit Spot", |spots| {
                    let sp = &mut spots[i];
                    if let Some(f) = fill {
                        check_fill(c, f, mode.unwrap_or(sp.mode))?;
                        sp.fill = f;
                    }
                    if let Some(d) = point(p, "move") {
                        sp.points.iter_mut().for_each(|q| *q = Point::new(q.x + d.x, q.y + d.y));
                        if let Some(a) = &mut sp.area {
                            a.shift(d.x, d.y);
                        }
                        // the source moves along (its offset is relative to the target)
                    }
                    if let Some(o) = point(p, "source") {
                        sp.source_offset = Some(o);
                    }
                    if let Some(d) = point(p, "moveSource") {
                        let o = sp.source_offset.unwrap_or(Point::new(0.0, 0.0));
                        sp.source_offset = Some(Point::new(o.x + d.x, o.y + d.y));
                    }
                    if let Some(v) = p.get("size").and_then(Value::as_f64) {
                        sp.size = v.clamp(SPOT_SIZE.0, SPOT_SIZE.1);
                    }
                    if let Some(v) = p.get("feather").and_then(Value::as_f64) {
                        sp.feather = v.clamp(0.0, 100.0);
                    }
                    if let Some(v) = p.get("opacity").and_then(Value::as_f64) {
                        sp.opacity = v.clamp(0.0, 100.0);
                    }
                    if let Some(m) = mode {
                        sp.mode = m;
                        // Heal and Clone copy a source and have no LaMa fill: a spot changed to one is Classic again
                        if !matches!(m, SpotMode::Remove | SpotMode::Fill) {
                            sp.fill = SpotFill::Classic;
                        }
                    }
                    if let Some(o) = source {
                        sp.source_offset = o;
                    }
                    Ok(())
                })?;
                Ok(json!({"index": i}))
            }
        ),
        cmd!(
            "spot.refreshSource",
            "Refresh Source",
            [],
            None,
            "{index? (the selected spot)} — picks the next-best source away from the current one",
            has_active,
            |s, p| {
                let c = "spot.refreshSource";
                let i = spot_index(s, p, c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let spot = dd.spots[i].clone();
                if super::spot_area::sourceless(&spot) || spot.mode == SpotMode::Fill {
                    return Err(bad(c, "this spot has no source: it is rebuilt from its surroundings"));
                }
                let next = pick_source(s, id, &dd, &spot, spot.source_offset).ok_or_else(|| bad(c, "no other source fits in the photo"))?;
                spots_edit(s, c, "Refresh Source", |spots| {
                    spots[i].source_offset = Some(next);
                    Ok(())
                })?;
                Ok(json!({"index": i, "source": [next.x, next.y]}))
            }
        ),
        cmd!("spot.delete", "Delete Spot", [], None, "{index? (the selected spot)}", has_active, |s, p| {
            let c = "spot.delete";
            let i = spot_index(s, p, c)?;
            spots_edit(s, c, "Delete Spot", |spots| {
                spots.remove(i);
                Ok(())
            })?;
            s.active_spot = match s.active_spot {
                Some(a) if a == i => None,
                Some(a) if a > i => Some(a - 1),
                a => a,
            };
            ok()
        }),
        // ---- Red eye / pet eye
        cmd!(
            "redeye.add",
            "Add Red Eye Correction",
            [],
            None,
            "{center: [x,y] normalized, rx, ry: radii as fractions of the long edge, pet?: bool, pupilSize?: 0..100, darken?: 0..100} — the pupil inside is found automatically; returns {index}",
            has_active,
            |s, p| {
                let c = "redeye.add";
                let center = point(p, "center").ok_or_else(|| bad(c, "missing center"))?;
                let d = RedEye::default();
                let eye = RedEye {
                    center,
                    rx: f64_or(p, "rx", d.rx).clamp(1e-4, 0.5),
                    ry: f64_or(p, "ry", d.ry).clamp(1e-4, 0.5),
                    pupil_size: f64_or(p, "pupilSize", d.pupil_size).clamp(0.0, 100.0),
                    darken: f64_or(p, "darken", d.darken).clamp(0.0, 100.0),
                    pet: bool_or(p, "pet", false),
                    catchlight: None,
                };
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                if s.develop_of(id).is_some_and(|d| d.red_eye.len() >= MAX_RED_EYES) {
                    return Err(bad(c, format!("at most {MAX_RED_EYES} red eye corrections")));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                dd.red_eye.push(eye);
                let n = dd.red_eye.len();
                s.set_develop(id, dd, if eye.pet { "Pet Eye" } else { "Red Eye" })?;
                Ok(json!({"index": n - 1}))
            }
        ),
        cmd!(
            "redeye.catchlight",
            "Pet Eye Catchlight",
            [],
            None,
            "{index, on?: bool (default true), offset?: [dx, dy] from the pupil centre in pupil radii (default [-0.35, -0.35])}",
            has_active,
            |s, p| {
                let c = "redeye.catchlight";
                let i = super::index_req(p, "index", c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let eye = dd.red_eye.get_mut(i).ok_or_else(|| bad(c, "no such eye"))?;
                if !eye.pet {
                    return Err(bad(c, "catchlights are for pet eyes"));
                }
                let off = point(p, "offset").or(eye.catchlight).unwrap_or(Point::new(-0.35, -0.35));
                eye.catchlight = bool_or(p, "on", true).then(|| Point::new(off.x.clamp(-1.0, 1.0), off.y.clamp(-1.0, 1.0)));
                s.set_develop(id, dd, "Catchlight")?;
                ok()
            }
        ),
        cmd!(
            "redeye.update",
            "Edit Red Eye Correction",
            [],
            None,
            "{index, center?: [x,y] on the photo (0..1), rx?, ry?: radii above 0 as fractions of the long edge (at most 0.5)} — moves or resizes one correction; anything else is an error",
            has_active,
            |s, p| {
                let c = "redeye.update";
                let i = super::index_req(p, "index", c)?;
                // each given key must be valid: a wrong type, a non-finite or non-positive radius, or a centre off the
                // photo is an error, never ignored or quietly corrected
                let center = match p.get("center") {
                    None => None,
                    Some(v) => {
                        let xy = v.as_array().filter(|a| a.len() == 2).and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?)));
                        let (x, y) = xy.ok_or_else(|| bad(c, "`center` must be [x, y] numbers"))?;
                        if !((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)) {
                            return Err(bad(c, "`center` must be on the photo (0 to 1)"));
                        }
                        Some(Point::new(x, y))
                    }
                };
                let radius = |key: &str| -> Result<Option<f64>> {
                    let Some(v) = p.get(key) else { return Ok(None) };
                    match v.as_f64() {
                        Some(r) if r.is_finite() && r > 0.0 => Ok(Some(r.min(0.5))),
                        _ => Err(bad(c, format!("`{key}` must be a number above 0"))),
                    }
                };
                let (rx, ry) = (radius("rx")?, radius("ry")?);
                if center.is_none() && rx.is_none() && ry.is_none() {
                    return Err(bad(c, "give `center`, `rx` or `ry`"));
                }
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let eye = dd.red_eye.get_mut(i).ok_or_else(|| bad(c, "no such eye"))?;
                eye.center = center.unwrap_or(eye.center);
                eye.rx = rx.unwrap_or(eye.rx);
                eye.ry = ry.unwrap_or(eye.ry);
                s.set_develop(id, dd, "Edit Red Eye")?;
                Ok(json!({"index": i}))
            }
        ),
        cmd!("redeye.delete", "Delete Red Eye Correction", [], None, "{index}", has_active, |s, p| {
            let c = "redeye.delete";
            let i = super::index_req(p, "index", c)?;
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
            if i >= dd.red_eye.len() {
                return Err(bad(c, "no such eye"));
            }
            dd.red_eye.remove(i);
            s.set_develop(id, dd, "Delete Red Eye")?;
            ok()
        }),
    ]
}

/// Spot radius limits (fraction of the long edge).
pub const SPOT_SIZE: (f64, f64) = (0.001, 0.25);

fn spots_len(s: &Session) -> usize {
    s.active().and_then(|id| s.develop_of(id)).map(|d| d.spots.len()).unwrap_or(0)
}

/// `index` from the params, else the selected spot.
pub(super) fn spot_index(s: &Session, p: &Value, c: &str) -> Result<usize> {
    let i = optional_index(p, "index", c)?.or(s.active_spot).ok_or_else(|| bad(c, "no spot selected (give `index`)"))?;
    if i >= spots_len(s) {
        return Err(bad(c, "no such spot"));
    }
    Ok(i)
}

pub(super) fn spots_edit(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut Vec<Spot>) -> Result<()>) -> Result<()> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    f(&mut d.spots)?;
    s.set_develop(id, d, label)?;
    s.reconcile_segmenter();
    Ok(())
}

/// A brushed spot's points as stored: consecutive near-duplicates dropped and the stroke thinned to one point
/// every `size / 4` (long-edge units, like the mask brush's dabs), the first and the last point kept. `dims` is
/// the oriented photo's width and height: points are normalized per axis, so a distance counts in long-edge
/// units (issue #2359). A caller that records a point per frame (the app's brush, an agent replaying a pointer)
/// then stores a handful of points instead of dozens that all draw and render the same disc.
fn thin_spot_points(pts: &[Point], size: f64, (w, h): (f64, f64)) -> Vec<Point> {
    let long = w.max(h).max(1e-9);
    let (kx, ky) = (w / long, h / long);
    let dist = |a: Point, b: Point| ((b.x - a.x) * kx).hypot((b.y - a.y) * ky);
    let spacing = size / 4.0;
    let mut out: Vec<Point> = Vec::with_capacity(pts.len().min(64));
    for &q in pts {
        // `> 0.0` as well: with a zero size an exact repeat would otherwise count as a step
        if out.last().is_none_or(|&last| dist(last, q) > 0.0 && dist(last, q) >= spacing) {
            out.push(q);
        }
    }
    // the stroke reaches where it ended: a last point closer than the spacing takes the place of the one
    // before it (so a hold at the end doesn't leave a bump), unless it is at that one already
    if let Some(&end) = pts.last()
        && let Some(&last) = out.last()
        && dist(last, end) > 0.0
    {
        match out.len() {
            1 if dist(last, end) < spacing / 2.0 => {}
            1 => out.push(end),
            n => out[n - 1] = end,
        }
    }
    out
}

/// An automatic source for `spot` on photo `id` (a small proxy of the photo, framed by `d`).
pub(super) fn pick_source(
    s: &mut Session,
    id: crate::PhotoId,
    d: &lightcraft_develop::DevelopSettings,
    spot: &Spot,
    avoid: Option<Point>,
) -> Option<Point> {
    let src = s.source_now(id, crate::media::SourceLevel::Thumb).ok()?;
    let info = s.source_info(id);
    lightcraft_pipeline::spots::pick_source(&src, &info, d, spot, avoid)
}

pub(crate) fn clamp_local(mut a: LocalAdjustments) -> LocalAdjustments {
    let c = |v: &mut f64, lo: f64, hi: f64| *v = if v.is_finite() { v.clamp(lo, hi) } else { 0.0 };
    c(&mut a.exposure, -4.0, 4.0);
    for v in [
        &mut a.temp,
        &mut a.tint,
        &mut a.contrast,
        &mut a.highlights,
        &mut a.shadows,
        &mut a.whites,
        &mut a.blacks,
        &mut a.texture,
        &mut a.clarity,
        &mut a.dehaze,
        &mut a.hue,
        &mut a.saturation,
        &mut a.sharpness,
        &mut a.noise,
        &mut a.moire,
        &mut a.defringe,
    ] {
        c(v, -100.0, 100.0);
    }
    c(&mut a.lens_blur, 0.0, 100.0);
    c(&mut a.lens_blur_boost, 0.0, 100.0);
    c(&mut a.lens_blur_transition, 0.0, 100.0);
    c(&mut a.color_hue, 0.0, 360.0);
    c(&mut a.color_sat, 0.0, 100.0);
    c(&mut a.amount, 0.0, 200.0);
    c(&mut a.recolor, 0.0, 100.0);
    for v in [&mut a.recolor_r, &mut a.recolor_g, &mut a.recolor_b, &mut a.recolor_from_r, &mut a.recolor_from_g, &mut a.recolor_from_b] {
        c(v, 0.0, 1.0);
    }
    c(&mut a.recolor_range, -100.0, 100.0);
    for w in [&mut a.grading.shadows, &mut a.grading.midtones, &mut a.grading.highlights, &mut a.grading.global] {
        c(&mut w.hue, 0.0, 360.0);
        c(&mut w.sat, 0.0, 100.0);
        c(&mut w.lum, -100.0, 100.0);
    }
    a.grading.blending = if a.grading.blending.is_finite() { a.grading.blending.clamp(0.0, 100.0) } else { 50.0 };
    c(&mut a.grading.balance, -100.0, 100.0);
    a
}

/// `mask.brushStroke`'s `pressure`: one number 0..1 per point (clamped), at most one per point; absent or `null`
/// is no pressure data.
pub(super) fn pressure_list(v: Option<&Value>, points: usize) -> Result<Vec<f32>> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let list = v.as_array().ok_or_else(|| bad("mask.brushStroke", "pressure must be a list of numbers 0..1"))?;
    if list.len() > points {
        return Err(bad("mask.brushStroke", "pressure has more values than points"));
    }
    list.iter()
        .map(|q| q.as_f64().filter(|f| f.is_finite()).map(|f| f.clamp(0.0, 1.0) as f32))
        .collect::<Option<Vec<f32>>>()
        .ok_or_else(|| bad("mask.brushStroke", "pressure must be a list of numbers 0..1"))
}

#[cfg(test)]
mod tests_color_range {
    use super::*;

    /// Automation (`mask.add`/`mask.update`) used to take any number of colour-range samples; render
    /// cost is pixels x samples, so a few hundred hung a large render. The list is now capped.
    #[test]
    fn color_range_samples_are_capped() {
        let samples: Vec<Value> = (0..1000).map(|i| json!([i as f64 / 1000.0, 0.1, 0.2])).collect();
        let shape = shape_from("colorRange", &json!({ "samples": samples }), "mask.add").unwrap();
        let MaskShape::ColorRange { samples, .. } = shape else { panic!("expected ColorRange") };
        assert_eq!(samples.len(), MAX_COLOR_RANGE_SAMPLES);
        // A reasonable request is unchanged.
        let few = shape_from("colorRange", &json!({ "samples": [[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]] }), "mask.add").unwrap();
        let MaskShape::ColorRange { samples, .. } = few else { panic!() };
        assert_eq!(samples.len(), 2);
        // mask.update deserializes the shape directly; it is capped the same way.
        let mut shape = shape_from("colorRange", &json!({ "samples": [[0.1, 0.2, 0.3]] }), "mask.add").unwrap();
        if let MaskShape::ColorRange { samples, .. } = &mut shape {
            samples.resize(1000, samples[0]);
        }
        sanitize_shape(&mut shape);
        let MaskShape::ColorRange { samples, .. } = shape else { panic!() };
        assert_eq!(samples.len(), MAX_COLOR_RANGE_SAMPLES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The thinning measures in long-edge units: on a portrait photo the y axis is the long one (issue #2359).
    #[test]
    fn spot_thinning_respects_the_aspect_ratio() {
        let pts: Vec<Point> = (0..100).map(|i| Point::new(0.1, 0.1 + 0.002 * f64::from(i))).collect();
        // size 0.04: one point per 0.01 long-edge units, which is 0.01 of y on a portrait photo but 0.015 on a landscape one
        let tall = thin_spot_points(&pts, 0.04, (2.0, 3.0));
        let wide = thin_spot_points(&pts, 0.04, (3.0, 2.0));
        assert!(tall.len() > wide.len(), "{} vs {}", tall.len(), wide.len());
        // 0.198 of y: 19.8 spacings of 0.01 (portrait), 13.2 of 0.015 (landscape), plus the first point
        assert!((tall.len() as f64 - 21.0).abs() <= 2.0, "{}", tall.len());
        assert!((wide.len() as f64 - 14.0).abs() <= 2.0, "{}", wide.len());
        assert_eq!(tall.first(), pts.first());
        assert_eq!(tall.last(), pts.last());
        assert_eq!(wide.last(), pts.last());
    }

    #[test]
    fn thinning_keeps_clicks_and_degenerate_input() {
        let one = vec![Point::new(0.5, 0.5)];
        assert_eq!(thin_spot_points(&one, 0.05, (3.0, 2.0)), one);
        assert_eq!(thin_spot_points(&[one[0], one[0], one[0]], 0.05, (3.0, 2.0)), one);
        assert!(thin_spot_points(&[], 0.05, (3.0, 2.0)).is_empty());
        // a zero-sized photo doesn't divide by zero
        assert_eq!(thin_spot_points(&[one[0], Point::new(0.6, 0.6)], 0.05, (0.0, 0.0)).len(), 1);
    }

    /// A long straight stroke keeps about one point per spacing, leaves no gap wider than a spacing plus one
    /// recorded step (two spacings at the end), and still ends where the stroke ended, also after a hold there.
    #[test]
    fn a_long_stroke_is_thinned_without_gaps() {
        let step = 0.0008;
        let mut pts: Vec<Point> = (0..=1000).map(|i| Point::new(0.1 + step * f64::from(i), 0.5)).collect();
        // the pointer rests at the end for a few frames
        pts.extend([*pts.last().unwrap(); 5]);
        let (size, dims) = (0.04, (3.0, 2.0));
        let thin = thin_spot_points(&pts, size, dims);
        // 0.8 long-edge units at one point per 0.01, plus the first
        assert!((70..=82).contains(&thin.len()), "{}", thin.len());
        assert_eq!(thin.first(), pts.first());
        assert_eq!(thin.last(), pts.last());
        let gaps: Vec<f64> = thin.windows(2).map(|w| w[1].x - w[0].x).collect();
        let spacing = size / 4.0;
        for &gap in &gaps[..gaps.len() - 1] {
            assert!(gap > 0.0 && gap <= spacing + step + 1e-12, "gap {gap}");
        }
        // the end takes the place of the last point kept, so the last gap may reach two spacings
        let end_gap = gaps[gaps.len() - 1];
        assert!(end_gap > 0.0 && end_gap < 2.0 * spacing + step, "end gap {end_gap}");
    }

    /// A zero or tiny brush thins nothing but exact repeats: every distinct point is kept, in order.
    #[test]
    fn a_zero_or_tiny_size_keeps_every_distinct_point() {
        let pts: Vec<Point> = (0..50).map(|i| Point::new(0.2 + 0.001 * f64::from(i), 0.3)).collect();
        let doubled: Vec<Point> = pts.iter().flat_map(|&q| [q, q]).collect();
        for size in [0.0, 1e-9] {
            assert_eq!(thin_spot_points(&doubled, size, (3.0, 2.0)), pts, "size {size}");
        }
    }

    #[test]
    fn mask_adjust_sets_and_clamps_local_color_grading() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
        s.execute("mask.adjust", &json!({"values": {"grading": {"shadows": {"hue": 220, "sat": 150, "lum": -140}, "blending": 75, "balance": 200}}}))
            .unwrap();
        let g = s.develop_of(id).unwrap().masks[0].adjust.grading;
        assert_eq!((g.shadows.hue, g.shadows.sat, g.shadows.lum), (220.0, 100.0, -100.0));
        assert_eq!((g.blending, g.balance), (75.0, 100.0));
        // Partial update preserves previously set wheels and fields.
        s.execute("mask.adjust", &json!({"values": {"grading": {"highlights": {"hue": 40, "sat": 55}}}})).unwrap();
        let g = s.develop_of(id).unwrap().masks[0].adjust.grading;
        assert_eq!((g.shadows.hue, g.shadows.sat, g.blending), (220.0, 100.0, 75.0));
        assert_eq!((g.highlights.hue, g.highlights.sat), (40.0, 55.0));
        // Switching off keeps values.
        s.execute("mask.adjust", &json!({"values": {"grading_off": true}})).unwrap();
        let a = s.develop_of(id).unwrap().masks[0].adjust;
        assert!(a.grading_off && a.grading.highlights.sat == 55.0);
    }
}
