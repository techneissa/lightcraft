//! Keep Color (fork, issue #492, `fork/keep-color.md`): keep one or more picked colours and turn everything else
//! black and white. `keepColor.pick`, `keepColor.set`, `keepColor.addColor`, `keepColor.removeColor`, `keepColor.clear`
//! and `keepColor.get` reach every control (and all scalar sliders are also `develop.set` controls under `keepColor.*`).

use lightcraft_catalog::PhotoId;
use lightcraft_develop::color_swap::MATCH_RULE;
use lightcraft_develop::keep_color::{KeepColor, MAX_COLORS};
use lightcraft_develop::{DevelopSettings, SwapArea};
use lightcraft_pipeline::colorops::ColorInput;
use lightcraft_pipeline::recolor::{parse_hex, to_hex};
use serde_json::{Value, json};

use super::mask_recolor::color_at;
use super::{CommandSpec, bad, bool_or, cmd, has_active, index_req};
use crate::{Result, Session};

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "keepColor.pick",
            "Pick Keep Color",
            [],
            None,
            "{x, y, add?: bool, index?: 0..4, photo?: photo id, edge?} — picks the colour at (x, y) (0..1 across the photo, read where Keep Color works: before it, the vignette and the grain; `edge` reads one pixel of a render with that long edge instead of a small area). With `index` replaces that colour; with `add: true` appends (up to 5); otherwise replaces the list with that one colour. Answers `{color, colors}`",
            has_active,
            pick
        ),
        cmd!(
            "keepColor.set",
            "Change Keep Color",
            [],
            None,
            "{colors?: [\"#rrggbb\", ...], range?, amount?, boost?, hueRange?, satRange?, lumRange?, softness?: 0..100, bwMix?: {red?, orange?, yellow?, green?, aqua?, blue?, purple?, magenta?: -100..100}, tintColor?: \"#rrggbb\"|null, tintAmount?: 0..100, area?: {center?: {x, y}, rx?, ry?, angle?, feather?, invert?: bool}|null} — updates Keep Color in one undo step; answers the state (`keepColor.get`)",
            has_active,
            set
        ),
        cmd!(
            "keepColor.addColor",
            "Add Keep Color",
            [],
            None,
            "{color: \"#rrggbb\"} — adds a colour to Keep Color (at most 5); answers the state",
            has_active,
            add_color
        ),
        cmd!(
            "keepColor.removeColor",
            "Remove Keep Color",
            [],
            None,
            "{index} — removes one colour from Keep Color; answers the state",
            has_active,
            remove_color
        ),
        cmd!("keepColor.clear", "Clear Keep Color", [], None, "{} — clears all picked colours from Keep Color; answers the state", has_active, clear),
        cmd!(
            query "keepColor.get",
            "Get Keep Color",
            [],
            None,
            "{} — the active photo's Keep Color settings: `{active, colors, range, amount, boost, hueRange, satRange, lumRange, softness, bwMix, tintColor, tintAmount, area}`",
            has_active,
            get
        ),
    ]
}

fn state_json(kc: &KeepColor) -> Value {
    json!({
        "active": kc.is_active(),
        "colors": kc.colors.iter().copied().map(to_hex).collect::<Vec<_>>(),
        "range": kc.range,
        "amount": kc.amount,
        "boost": kc.boost,
        "hueRange": kc.hue_range,
        "satRange": kc.sat_range,
        "lumRange": kc.lum_range,
        "softness": kc.softness,
        "bwMix": kc.bw_mix,
        "tintColor": kc.tint_color.map(to_hex),
        "tintAmount": kc.tint_amount,
        "area": kc.area,
    })
}

fn photo_settings(s: &Session, c: &str) -> Result<(PhotoId, DevelopSettings)> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    Ok((id, (*s.develop_of(id).unwrap_or_default()).clone()))
}

fn parse_color_str(v: &Value, key: &str, c: &str) -> Result<[f64; 3]> {
    let text = v.as_str().ok_or_else(|| bad(c, format!("`{key}` must be a string like \"#cc3020\"")))?;
    parse_hex(text).ok_or_else(|| bad(c, format!("not a color: {text:?} (use \"#rrggbb\")")))
}

fn percent(p: &Value, key: &str, c: &str) -> Result<Option<f64>> {
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => {
            Ok(Some(v.as_f64().filter(|a| a.is_finite()).ok_or_else(|| bad(c, format!("`{key}` must be a number 0..100")))?.clamp(0.0, 100.0)))
        }
    }
}

fn area_param(p: &Value, current: Option<SwapArea>, c: &str) -> Result<Option<Option<SwapArea>>> {
    let v = match p.get("area") {
        None => return Ok(None),
        Some(Value::Null) => return Ok(Some(None)),
        Some(v) => v.as_object().ok_or_else(|| bad(c, "`area` must be an object {center: {x, y}, rx, ry, angle, feather, invert} or null"))?,
    };
    let num = |key: &str| -> Result<Option<f64>> {
        match v.get(key).filter(|v| !v.is_null()) {
            None => Ok(None),
            Some(n) => Ok(Some(n.as_f64().filter(|a| a.is_finite()).ok_or_else(|| bad(c, format!("`area.{key}` must be a number")))?)),
        }
    };
    let mut a = current.unwrap_or_default();
    if let Some(centre) = v.get("center").filter(|v| !v.is_null()) {
        let at = |k: &str| centre.get(k).and_then(Value::as_f64).filter(|a| a.is_finite());
        let (Some(x), Some(y)) = (at("x"), at("y")) else { return Err(bad(c, "`area.center` must be {x, y}")) };
        a.center = lightcraft_geom::Point::new(x, y);
    }
    for (key, slot) in [("rx", &mut a.rx), ("ry", &mut a.ry), ("angle", &mut a.angle), ("feather", &mut a.feather)] {
        if let Some(n) = num(key)? {
            *slot = n;
        }
    }
    if let Some(v) = v.get("invert").filter(|v| !v.is_null()) {
        a.invert = v.as_bool().ok_or_else(|| bad(c, "`area.invert` must be true or false"))?;
    }
    Ok(Some(Some(a.sanitized())))
}

fn apply_changes(kc: &mut KeepColor, p: &Value, c: &str) -> Result<()> {
    let colors = match p.get("colors") {
        None => None,
        Some(v) => {
            let list = v.as_array().ok_or_else(|| bad(c, "`colors` must be a list of \"#rrggbb\" strings"))?;
            if list.len() > MAX_COLORS {
                return Err(bad(c, format!("at most {MAX_COLORS} colors")));
            }
            let mut parsed = Vec::with_capacity(list.len());
            for item in list {
                parsed.push(parse_color_str(item, "colors[]", c)?);
            }
            Some(parsed)
        }
    };
    let range = percent(p, "range", c)?;
    let amount = percent(p, "amount", c)?;
    let boost = percent(p, "boost", c)?;
    let hue_range = percent(p, "hueRange", c)?;
    let sat_range = percent(p, "satRange", c)?;
    let lum_range = percent(p, "lumRange", c)?;
    let softness = percent(p, "softness", c)?;
    let tint_amount = percent(p, "tintAmount", c)?;
    let tint_color = match p.get("tintColor") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(parse_color_str(v, "tintColor", c)?)),
    };
    let area = area_param(p, kc.area, c)?;
    let mut bw_updates: Vec<(&str, f64)> = Vec::new();
    if let Some(bw_v) = p.get("bwMix").filter(|v| !v.is_null()) {
        let obj = bw_v.as_object().ok_or_else(|| bad(c, "`bwMix` must be an object with band weights -100..100"))?;
        for (k, v) in obj {
            let n = v.as_f64().filter(|a| a.is_finite()).ok_or_else(|| bad(c, format!("`bwMix.{k}` must be a number -100..100")))?;
            if !matches!(k.as_str(), "red" | "orange" | "yellow" | "green" | "aqua" | "blue" | "purple" | "magenta") {
                return Err(bad(c, format!("unknown bwMix band `{k}`")));
            }
            bw_updates.push((k.as_str(), n.clamp(-100.0, 100.0)));
        }
    }
    let before = kc.clone();
    if let Some(list) = colors {
        kc.colors = list;
    }
    if let Some(v) = range {
        kc.range = v;
    }
    if let Some(v) = amount {
        kc.amount = v;
    }
    if let Some(v) = boost {
        kc.boost = v;
    }
    if let Some(v) = hue_range {
        kc.hue_range = v;
    }
    if let Some(v) = sat_range {
        kc.sat_range = v;
    }
    if let Some(v) = lum_range {
        kc.lum_range = v;
    }
    if let Some(v) = softness {
        kc.softness = v;
    }
    if let Some(v) = tint_amount {
        kc.tint_amount = v;
    }
    if let Some(tc) = tint_color {
        kc.tint_color = tc;
    }
    if let Some(a) = area {
        kc.area = a;
    }
    for (k, v) in bw_updates {
        match k {
            "red" => kc.bw_mix.red = v,
            "orange" => kc.bw_mix.orange = v,
            "yellow" => kc.bw_mix.yellow = v,
            "green" => kc.bw_mix.green = v,
            "aqua" => kc.bw_mix.aqua = v,
            "blue" => kc.bw_mix.blue = v,
            "purple" => kc.bw_mix.purple = v,
            "magenta" => kc.bw_mix.magenta = v,
            _ => {}
        }
    }
    kc.settle_rule(&before);
    Ok(())
}

fn pick(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "keepColor.pick";
    let active = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let photo = match p.get("photo").filter(|v| !v.is_null()) {
        None => active,
        Some(v) => PhotoId(v.as_u64().ok_or_else(|| bad(c, "`photo` must be a photo id (a whole number)"))?),
    };
    let add = bool_or(p, "add", false);
    let index = match p.get("index").filter(|v| !v.is_null()) {
        None => None,
        Some(_) => Some(index_req(p, "index", c)?),
    };
    let (_, d0) = photo_settings(s, c)?;
    if let Some(i) = index
        && i >= d0.keep_color.colors.len()
    {
        return Err(bad(c, format!("no keep color {i} (the photo has {})", d0.keep_color.colors.len())));
    }
    if index.is_none() && add && d0.keep_color.colors.len() >= MAX_COLORS {
        return Err(bad(c, format!("at most {MAX_COLORS} kept colors")));
    }
    // the colour Keep Color compares with: before it, the vignette and the grain
    let rgb = color_at(s, photo, p, c, ColorInput::KeepColor, |_| {})?;
    let (_, mut d) = photo_settings(s, c)?;
    if let Some(i) = index {
        if let Some(slot) = d.keep_color.colors.get_mut(i) {
            *slot = rgb;
        }
    } else if add {
        if d.keep_color.colors.len() >= MAX_COLORS {
            return Err(bad(c, format!("at most {MAX_COLORS} kept colors")));
        }
        d.keep_color.colors.push(rgb);
    } else {
        d.keep_color.colors = vec![rgb];
    }
    d.keep_color.rule = MATCH_RULE;
    let colors: Vec<String> = d.keep_color.colors.iter().copied().map(to_hex).collect();
    s.set_develop(active, d, "Pick Keep Color")?;
    Ok(json!({"color": to_hex(rgb), "colors": colors}))
}

fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "keepColor.set";
    let (id, mut d) = photo_settings(s, c)?;
    let before = d.keep_color.clone();
    apply_changes(&mut d.keep_color, p, c)?;
    let after = d.keep_color.clone();
    if after != before {
        s.set_develop(id, d, "Keep Color")?;
    }
    Ok(state_json(&after))
}

fn add_color(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "keepColor.addColor";
    let (id, mut d) = photo_settings(s, c)?;
    if d.keep_color.colors.len() >= MAX_COLORS {
        return Err(bad(c, format!("at most {MAX_COLORS} kept colors")));
    }
    let v = p.get("color").ok_or_else(|| bad(c, "`color` is required (\"#rrggbb\")"))?;
    let rgb = parse_color_str(v, "color", c)?;
    d.keep_color.colors.push(rgb);
    d.keep_color.rule = MATCH_RULE;
    let out = state_json(&d.keep_color);
    s.set_develop(id, d, "Add Keep Color")?;
    Ok(out)
}

fn remove_color(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "keepColor.removeColor";
    let (id, mut d) = photo_settings(s, c)?;
    let i = index_req(p, "index", c)?;
    if i >= d.keep_color.colors.len() {
        return Err(bad(c, format!("no keep color {i} (the photo has {})", d.keep_color.colors.len())));
    }
    d.keep_color.colors.remove(i);
    let out = state_json(&d.keep_color);
    s.set_develop(id, d, "Remove Keep Color")?;
    Ok(out)
}

fn clear(s: &mut Session, _p: &Value) -> Result<Value> {
    let c = "keepColor.clear";
    let (id, mut d) = photo_settings(s, c)?;
    if !d.keep_color.colors.is_empty() {
        d.keep_color.colors.clear();
        s.set_develop(id, d.clone(), "Clear Keep Color")?;
    }
    Ok(state_json(&d.keep_color))
}

fn get(s: &mut Session, _p: &Value) -> Result<Value> {
    let (_, d) = photo_settings(s, "keepColor.get")?;
    Ok(state_json(&d.keep_color))
}

#[cfg(test)]
#[path = "keep_color_tests.rs"]
mod tests;
