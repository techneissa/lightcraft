//! The fork's additions to `denoise.rs`.

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::super::bad;
use crate::shared_models::ModelRoots;
use crate::{EngineError, Result, Session};

/// The shared folder and the models folder together (see `shared_models`).
pub(super) fn roots(s: &Session, cmd: &str) -> Result<ModelRoots> {
    s.denoise_roots().ok_or_else(|| bad(cmd, "this build has nowhere to keep denoise models (the desktop app does)"))
}

/// [`roots`], with the pre-upgrade default remembered before a change can replace its settings or weights.
pub(super) fn model_change_roots(s: &Session, cmd: &str) -> Result<ModelRoots> {
    let roots = roots(s, cmd)?;
    crate::denoise::ensure_legacy_settings(&roots).map_err(EngineError::Other)?;
    Ok(roots)
}

/// The most photos one `denoise.toggle` switches (a whole wedding is far below it).
pub(super) const MAX_TOGGLE: usize = 50_000;

/// [`toggle`] with the undo step named `label` (Auto AI Denoise's is "Auto AI Denoise").
pub(crate) fn switch(s: &mut Session, p: &Value, label: &str) -> Result<Value> {
    const C: &str = "denoise.toggle";
    let (ids, explicit) = match (p.get("ids"), p.get("id")) {
        (Some(Value::Array(_)), _) => (s.targets(p).map_err(|_| bad(C, "`ids` must be photo ids"))?, true),
        (Some(v), _) if !v.is_null() => return Err(bad(C, "`ids` must be photo ids")),
        (_, Some(v)) if !v.is_null() => (vec![PhotoId(v.as_u64().ok_or_else(|| bad(C, "`id` must be a photo id"))?)], true),
        _ => (s.slider_targets(), false),
    };
    if ids.is_empty() {
        return Err(bad(C, "select a raw photo"));
    }
    if ids.len() > MAX_TOGGLE {
        return Err(bad(C, format!("at most {MAX_TOGGLE} photos at a time")));
    }
    let first = ids[0];
    s.catalog.photo(first).ok_or_else(|| bad(C, "no such photo"))?;
    // the photos it applies to (raw, developed from their sensor data); the one named or active must be one of them
    let raws: Vec<PhotoId> = ids.iter().copied().filter(|id| s.catalog.photo(*id).is_some_and(|p| crate::denoise::eligible(p))).collect();
    if !raws.contains(&first) && (!explicit || ids.len() == 1) {
        return Err(bad(C, "AI Denoise applies to raw photos developed from their sensor data"));
    }
    if raws.is_empty() {
        return Err(bad(C, "AI Denoise applies to raw photos developed from their sensor data: none of these are"));
    }
    let lead = (*s.develop_of(raws[0]).ok_or_else(|| bad(C, "no such photo"))?).clone();
    let on = match p.get("enabled") {
        Some(v) => v.as_bool().ok_or_else(|| bad(C, "`enabled` must be true or false"))?,
        None => !lead.enhance.denoise_enabled(),
    };
    if on {
        s.denoise_refresh_active(true);
    }
    // The switch is its own setting: the Amount stays where it is (0 included) when it is flipped, so flipping compares
    // with and without. A photo that never had an Amount starts at 50 the first time.
    let mut ops = Vec::new();
    let mut amounts = Vec::with_capacity(raws.len());
    for id in &raws {
        let Some(mut d) = s.develop_of(*id).map(|d| (*d).clone()) else { continue };
        if on && !d.enhance.denoise.is_finite() {
            if *id == raws[0] {
                return Err(bad(C, "the photo has an invalid Denoise amount"));
            }
            continue;
        }
        // a photo without a denoiser of its own remembers the one in use now
        let assign = on && d.enhance.denoise_model.is_none();
        if assign {
            d.enhance.denoise_model = Some(s.denoise_assignment_pin());
        }
        if on && let Err(why) = s.denoise_validate_settings(&d) {
            if *id == raws[0] {
                return Err(EngineError::Other(why));
            }
            continue;
        }
        let amount = if on && d.enhance.denoise_on.is_none() && d.enhance.denoise <= 0.0 { 50.0 } else { d.enhance.denoise };
        amounts.push(amount);
        if assign || d.enhance.denoise != amount || d.enhance.denoise_on != Some(on) {
            d.enhance.denoise = amount;
            d.enhance.denoise_on = Some(on);
            ops.extend(s.develop_op(*id, d, label));
        }
    }
    if !ops.is_empty() {
        s.end_interaction()?;
        let op = if ops.len() == 1 { ops.remove(0) } else { lightcraft_catalog::Op::Batch { ops } };
        s.commit(label, op)?;
    }
    if on {
        s.denoise_release(&raws);
        // the photo being looked at first, the others behind it in the order given
        let (front, rest): (Vec<PhotoId>, Vec<PhotoId>) = raws.iter().copied().partition(|id| *id == raws[0]);
        s.denoise_enqueue(&rest, false, false);
        s.denoise_enqueue(&front, true, false);
    } else {
        for id in &raws {
            s.denoise_cancel(Some(*id), false);
        }
    }
    let amount = amounts.first().copied().unwrap_or(0.0);
    Ok(
        json!({"id": raws[0].0, "ids": raws.iter().map(|i| i.0).collect::<Vec<_>>(), "enabled": on, "amount": amount, "skipped": ids.len() - raws.len()}),
    )
}

pub(super) fn auto_open(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.autoOpen";
    let id = match p.get("id") {
        Some(v) => PhotoId(v.as_u64().ok_or_else(|| bad(C, "`id` must be a photo id"))?),
        None => s.active().ok_or_else(|| bad(C, "no photo is open"))?,
    };
    s.denoise_auto_open(id)
}
