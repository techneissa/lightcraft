//! Recolor on a mask (issue #83): `mask.recolor` sets the colour the mask's area takes (keeping its shading), its
//! amount, its Range and its Colour to Replace; `mask.recolorPick` takes either colour from a point of a photo, the
//! active one or another in the library.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::DevelopSettings;
use lightcraft_geom::Point;
use lightcraft_pipeline::colorops::ColorInput;
use lightcraft_pipeline::recolor::{parse_hex, to_hex};
use serde_json::{Value, json};

use super::masks::{find, mask_id, masks_edit};
use super::{CommandSpec, bad, cmd, f64_req, has_active};
use crate::media::SourceLevel;
use crate::{Result, Session};

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mask.recolor",
            "Recolor Mask",
            [],
            None,
            "{id?, color?: \"#rrggbb\", amount?: 0..100, range?: -100..100, from?: \"#rrggbb\"|null} — the main colour of the mask's area takes `color` and keeps its shading; other colours inside the mask stay (amount 0 = off; a new color on an unset Recolor turns it to 100; `range` widens or narrows which colours count as the main one; `from`, the Colour to Replace, picks the main colour instead of finding it, null = automatic); answers `{color, amount, range, from}`",
            has_active,
            |s, p| recolor(s, p)
        ),
        cmd!(
            "mask.recolorPick",
            "Pick Recolor Color",
            [],
            None,
            "{id?, x, y, photo?: photo id, target?: \"to\"|\"from\", edge?} — sets the mask's Recolor color (`to`, the default) or its Colour to Replace (`from`) to the color at (x, y) (each 0..1 across the uncropped photo; outside is an error) of `photo` (default: the active photo) where a mask's Recolor works, before local grading, vignette and grain (`from` is read before this mask recolors). `edge` reads one pixel of a render with that long edge instead of a small area; answers `{color, amount, range, from}`",
            has_active,
            |s, p| pick(s, p)
        ),
    ]
}

/// A change to a mask's Recolor.
#[derive(Default)]
struct Change {
    /// The colour the area takes (sRGB 0..1).
    to: Option<[f64; 3]>,
    amount: Option<f64>,
    range: Option<f64>,
    /// The Colour to Replace: `Some(None)` clears it (automatic).
    from: Option<Option<[f64; 3]>>,
}

/// Applies `ch` to mask `mid` as one undo step; answers the mask's Recolor after it.
fn set(s: &mut Session, c: &str, mid: u32, ch: Change) -> Result<Value> {
    let mut out = json!({});
    masks_edit(s, c, "Recolor", |masks, _| {
        let i = find(masks, mid, c)?;
        let a = &mut masks[i].adjust;
        let before = *a;
        if let Some([r, g, b]) = ch.to {
            (a.recolor_r, a.recolor_g, a.recolor_b) = (r, g, b);
            if ch.amount.is_none() && a.recolor <= 0.0 {
                a.recolor = 100.0;
            }
        }
        if let Some(v) = ch.amount {
            a.recolor = v;
        }
        if let Some(v) = ch.range {
            a.recolor_range = v;
        }
        if let Some(from) = ch.from {
            // (black is "automatic": a picked black is nudged so it stays a choice)
            let [r, g, b] = from.map_or([0.0; 3], |f| if f.iter().all(|v| *v <= 0.0) { [1.0 / 255.0; 3] } else { f });
            (a.recolor_from_r, a.recolor_from_g, a.recolor_from_b) = (r, g, b);
        }
        a.settle_recolor_rule(&before);
        let from = lightcraft_pipeline::recolor::source_rgb(a).map(to_hex);
        out = json!({"color": to_hex([a.recolor_r, a.recolor_g, a.recolor_b]), "amount": a.recolor, "range": a.recolor_range, "from": from});
        Ok(())
    })?;
    Ok(out)
}

/// An optional number parameter `key`, clamped to `lo..hi` (not a finite number is an error).
fn number(p: &Value, key: &str, lo: f64, hi: f64, c: &str) -> Result<Option<f64>> {
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => {
            Ok(Some(v.as_f64().filter(|a| a.is_finite()).ok_or_else(|| bad(c, format!("`{key}` must be a number {lo}..{hi}")))?.clamp(lo, hi)))
        }
    }
}

/// An optional colour parameter `key` (`"#rrggbb"`).
fn colour(p: &Value, key: &str, c: &str) -> Result<Option<[f64; 3]>> {
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => {
            let text = v.as_str().ok_or_else(|| bad(c, format!("`{key}` must be a string like \"#7a3fb0\"")))?;
            Ok(Some(parse_hex(text).ok_or_else(|| bad(c, format!("not a color: {text:?} (use \"#rrggbb\")")))?))
        }
    }
}

fn recolor(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "mask.recolor";
    let mid = mask_id(p, s.active_mask, c)?;
    let ch = Change {
        to: colour(p, "color", c)?,
        amount: number(p, "amount", 0.0, 100.0, c)?,
        range: number(p, "range", -100.0, 100.0, c)?,
        from: match p.get("from") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(_) => Some(colour(p, "from", c)?),
        },
    };
    if ch.to.is_none() && ch.amount.is_none() && ch.range.is_none() && ch.from.is_none() {
        return Err(bad(c, "give `color`, `amount`, `range` or `from`"));
    }
    set(s, c, mid, ch)
}

/// The colour (sRGB 0..1) photo `id`, its settings changed by `edit`, brings to the tool named by `input` at the point
/// `x`, `y` of `p`: what that tool compares a pixel with, before the curve, vignette and grain that follow it. `edge`
/// in `p` (the long edge of the render on screen) asks for the one pixel there, else it is a small area's mean.
pub(crate) fn color_at(
    s: &mut Session,
    id: PhotoId,
    p: &Value,
    c: &str,
    input: ColorInput,
    edit: impl FnOnce(&mut DevelopSettings),
) -> Result<[f64; 3]> {
    let (x, y) = (f64_req(p, "x", c)?, f64_req(p, "y", c)?);
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return Err(bad(c, "`x` and `y` must be numbers 0..1 (a point on the photo)"));
    }
    let edge = match p.get("edge").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_u64().filter(|e| (1..=65_535).contains(e)).ok_or_else(|| bad(c, "`edge` must be a whole number 1..65535"))? as usize),
    };
    // (the source the view was drawn from when it is still in memory: a click never waits for a raw to decode)
    let level = [SourceLevel::Full, SourceLevel::Preview]
        .into_iter()
        .find(|l| edge.is_some_and(|e| l.max_edge() <= SourceLevel::for_size(e).max_edge()) && s.media.has_source(id, *l))
        .unwrap_or(SourceLevel::Thumb);
    let src = s.source_now(id, level).map_err(|e| bad(c, e))?;
    let info = s.source_info(id);
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    edit(&mut d);
    lightcraft_pipeline::colorops::sample_srgb(&src, &info, &d, Point::new(x, y), input, edge).map_err(|e| bad(c, e))
}

fn pick(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "mask.recolorPick";
    let mid = mask_id(p, s.active_mask, c)?;
    let photo = match p.get("photo").filter(|v| !v.is_null()) {
        None => s.active().ok_or_else(|| bad(c, "no active photo"))?,
        Some(v) => PhotoId(v.as_u64().ok_or_else(|| bad(c, "`photo` must be a photo id (a whole number)"))?),
    };
    let from = match p.get("target").and_then(Value::as_str).unwrap_or("to") {
        "to" => false,
        "from" => true,
        other => return Err(bad(c, format!("unknown target {other:?} (to|from)"))),
    };
    let here = s.active() == Some(photo);
    // the Colour to Replace is what this mask's Recolor meets: the masks before it have recoloured, it has not (on
    // another photo, none has)
    let rgb = color_at(s, photo, p, c, ColorInput::MaskRecolor, |d| {
        let first = if here { d.masks.iter().position(|m| m.id == mid).unwrap_or(0) } else { 0 };
        for m in d.masks.iter_mut().skip(first).filter(|_| from) {
            m.adjust.recolor = 0.0;
        }
    })?;
    let ch = if from { Change { from: Some(Some(rgb)), ..Change::default() } } else { Change { to: Some(rgb), ..Change::default() } };
    set(s, c, mid, ch)
}

#[cfg(test)]
#[path = "mask_recolor_tests.rs"]
mod tests;
