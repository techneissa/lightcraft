//! The fork's additions to `masks.rs`.

use lightcraft_develop::{MaskShape, ObjectBox};
use lightcraft_geom::Point;
use serde_json::{Value, json};

use super::super::{bad, f64_or};
use super::{ai_err, find, mask_id, masks_edit, optional_index};
use crate::{Result, Session};

/// How many colours `mask.sampleColor` keeps in a colour range (clicks and boxes together; ⇧ adds until then).
pub(super) const PICKED_COLORS: usize = 5;

/// How many colours one box dragged with the eyedropper may add.
pub(super) const BOX_COLORS: usize = 4;

/// Sample the photo's normalized depth (`0` near .. `1` far) at a single normalized image point `at`,
/// using the median of a tiny 3×3 neighbourhood around the mapped point (`None` if outside `[0, 1]²`).
pub(super) fn sample_depth_point(field: &lightcraft_relight::Field, at: Point, map_pt: &impl Fn(Point) -> Point) -> Option<f64> {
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
pub(super) fn sample_depth_box(field: &lightcraft_relight::Field, a: Point, b: Point, map_pt: &impl Fn(Point) -> Point) -> Option<(f64, f64)> {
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

pub(super) const BOX_SHAPE: &str = "a box must be {x0, y0, x1, y1, exclude?}, normalized 0..1, with an inside";

/// An Object box `{x0, y0, x1, y1, exclude?}` (normalized, corners in any order; issue #490); `exclude` from `exclude`
/// when the value has none. `None` when malformed or without an inside.
pub(super) fn box_param(v: &Value, exclude: bool) -> Option<ObjectBox> {
    let n = |k: &str| v.get(k).and_then(Value::as_f64);
    let exclude = v.get("exclude").and_then(Value::as_bool).unwrap_or(exclude);
    ObjectBox::around([Point::new(n("x0")?, n("y0")?), Point::new(n("x1")?, n("y1")?)], exclude)
}

/// An Object's boxes (`boxes: [{x0, y0, x1, y1, exclude?}, …]`); a malformed one is an error.
pub(super) fn boxes_param(p: &Value, c: &str) -> Result<Vec<ObjectBox>> {
    let Some(a) = p.get("boxes").filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let a = a.as_array().ok_or_else(|| bad(c, BOX_SHAPE))?;
    a.iter().map(|v| box_param(v, false).and_then(|b| b.clipped()).ok_or_else(|| bad(c, BOX_SHAPE))).collect()
}

/// The part of the photo a Describe looks in (`region: [x0, y0, x1, y1]`, normalized; issue #281), cleaned by
/// [`lightcraft_develop::prompt_region`]: `None` when absent, or when it is (nearly) the whole photo. Malformed is an
/// error.
pub(super) fn region_param(p: &Value, c: &str) -> Result<Option<[f64; 4]>> {
    let Some(v) = p.get("region").filter(|v| !v.is_null()) else { return Ok(None) };
    let r: [f64; 4] = serde_json::from_value(v.clone()).map_err(|_| bad(c, "`region` must be [x0, y0, x1, y1], normalized 0..1"))?;
    if !r.iter().all(|v| v.is_finite()) {
        return Err(bad(c, "`region` must be [x0, y0, x1, y1], normalized 0..1"));
    }
    Ok(lightcraft_develop::prompt_region(r))
}

/// `mask.sampleDepth`.
pub(super) fn sample_depth(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "mask.sampleDepth";
    let mid = mask_id(p, s.active_mask, c)?;
    let comp = optional_index(p, "component", c)?;
    let (x, y) = (super::super::f64_req(p, "x", c)?, super::super::f64_req(p, "y", c)?);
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

/// `redeye.update`.
pub(super) fn update_red_eye(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "redeye.update";
    let i = super::super::index_req(p, "index", c)?;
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

/// A new Depth Range part from a command's parameters.
pub(super) fn depth_range_shape(p: &Value) -> MaskShape {
    let lo = f64_or(p, "lo", 0.0);
    let hi = f64_or(p, "hi", 0.5);
    let feather = f64_or(p, "feather", 0.1);
    let lf = p.get("loFeather").or_else(|| p.get("lo_feather")).and_then(Value::as_f64).unwrap_or(feather);
    let hf = p.get("hiFeather").or_else(|| p.get("hi_feather")).and_then(Value::as_f64).unwrap_or(feather);
    MaskShape::depth_range(lo, hi, lf, hf)
}

/// A new Color Range part of `samples`, with its ranges from a command's parameters.
pub(super) fn color_range_shape(samples: Vec<[f64; 3]>, p: &Value) -> MaskShape {
    let refine = p.get("range").and_then(Value::as_f64).unwrap_or_else(|| f64_or(p, "refine", 50.0));
    let tuning = lightcraft_develop::ColorRangeTuning {
        hue_range: f64_or(p, "hueRange", 50.0),
        sat_range: f64_or(p, "satRange", 50.0),
        lum_range: f64_or(p, "lumRange", 50.0),
        softness: f64_or(p, "softness", 50.0),
        ..Default::default()
    }
    .sanitized();
    MaskShape::ColorRange { samples, refine, tuning: Some(tuning) }
}
