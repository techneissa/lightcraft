//! The fork's additions to `develop.rs`.

use lightcraft_catalog::{Op, PhotoId};
use lightcraft_develop::DevelopSettings;
use lightcraft_geom::Rect;
use serde_json::Value;

use super::super::{bad, str_param};
use super::{Turn, paste_ops, pasted, set_aspect};
use crate::{Result, Session};

/// The ratio the crop tool shows for a photo that has no crop yet (`initialAspect`): it belongs to the tool until a crop
/// is stored, so a command that stores the first one is given it, and locks the crop to it (issue #568).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InitialRatio {
    /// The photo's own shape.
    Original,
    Of(u32, u32),
}

/// Lock a crop nobody has touched on a `w × h` photo to `ratio`, turned like the photo, and fit it. Whether it was.
pub(crate) fn lock_untouched(d: &mut DevelopSettings, w: f64, h: f64, ratio: Option<InitialRatio>) -> bool {
    let Some(ratio) = ratio.filter(|_| d.crop == lightcraft_develop::Crop::default()) else { return false };
    let aspect = match ratio {
        InitialRatio::Original => ((w * 100.0) as u32, (h * 100.0) as u32),
        InitialRatio::Of(aw, ah) => (aw, ah),
    };
    set_aspect(d, w, h, Some(aspect), Turn::LikeCrop);
    true
}

/// The largest crop of the locked ratio inside `d`'s crop, about its centre, turned as the crop was before (`was`, in
/// pixels). Without a lock the crop stays.
pub(in crate::cmd) fn fit_locked_ratio(d: &mut DevelopSettings, was: Rect, w: f64, h: f64) {
    let Some((aw, ah)) = d.crop.aspect.filter(|(aw, ah)| *aw > 0 && *ah > 0) else { return };
    let ratio = f64::from(aw) / f64::from(ah);
    let ratio = if (ratio > 1.0) == (was.width() > was.height()) || was.width() == was.height() { ratio } else { 1.0 / ratio };
    let r = d.crop.geometry.rect_px(w, h).fit_aspect(ratio);
    d.crop.geometry.rect = Rect { x0: r.x0 / w, y0: r.y0 / h, x1: r.x1 / w, y1: r.y1 / h };
}

/// The undo label of a turn by the crop angle, from `crop.straighten` and the Straighten slider alike.
pub(crate) const STRAIGHTEN: &str = "Straighten";

/// The ops of a paste that carries neither a profile nor a conversion (Paste Masks, Paste Portrait Settings).
pub(in crate::cmd) fn pasted_ops(s: &mut Session, ids: &[PhotoId], partial: &Value, label: &str) -> Vec<Op> {
    paste_ops(s, ids, None, partial, label).0
}

/// Paste, Paste from Previous and Sync: `partial` onto `ids` in one undo step. `source` is the profile of the photo the
/// settings come from, when known ([`Session::carried_onto`]). The AI mask parts it brings wait to be found on each photo
/// (fork, `fork/adaptive-masks.md`). `{changed}`, with the photos a conversion could not be measured on (`notMeasured`).
pub(super) fn paste_settings(s: &mut Session, ids: &[PhotoId], source: Option<&str>, partial: &Value, label: &str) -> Result<Value> {
    let (ops, failed) = paste_ops(s, ids, source, partial, label);
    let n = ops.len();
    // nothing to change: no empty undo step, which would clear the redo history
    if n > 0 {
        s.commit(label, Op::Batch { ops })?;
    }
    failed.remember(s);
    queue_denoise_given(s, ids, partial);
    Ok(pasted(n, &failed.listed))
}

/// Photos were given settings `partial` (a paste, a sync, a preset): when it carries AI Denoise, queue their denoised pictures.
pub(super) fn queue_denoise_given(s: &mut Session, ids: &[PhotoId], partial: &Value) {
    if partial.get("enhance").is_some() {
        s.denoise_queue_given(ids);
    }
}

/// The `camera_colour` and `camera_profile` parameters of `develop.profile`: the colour asked for, and the local profile's
/// id to store with it (`Some(None)`: none).
pub(super) fn camera_colour_param(p: &Value) -> Result<(Option<lightcraft_develop::CameraColour>, Option<Option<String>>)> {
    let colour = match str_param(p, "camera_colour") {
        None => None,
        Some("auto") => Some(lightcraft_develop::CameraColour::Auto),
        Some("colorimetric") => Some(lightcraft_develop::CameraColour::Colorimetric),
        Some("local") => Some(lightcraft_develop::CameraColour::Local),
        Some("macos") => Some(lightcraft_develop::CameraColour::Macos),
        Some(other) => {
            return Err(bad("develop.profile", format!("unknown camera_colour `{other}` (auto, colorimetric, local or macos)")));
        }
    };
    // the local profile's id travels with `local` and with nothing else, so no stale id is left behind
    let camera_profile = match (colour, str_param(p, "camera_profile")) {
        (Some(lightcraft_develop::CameraColour::Local), Some(name)) => {
            let name = name.trim();
            if !crate::camera_profiles::valid_id(name) {
                return Err(bad("develop.profile", format!("camera_profile `{name}` is not a profile id (a file name without .json)")));
            }
            Some(Some(name.to_string()))
        }
        (Some(lightcraft_develop::CameraColour::Local), None) => {
            return Err(bad("develop.profile", "camera_colour `local` needs camera_profile (the profile's id)"));
        }
        (Some(_), Some(_)) => return Err(bad("develop.profile", "camera_profile goes with camera_colour `local` only")),
        (Some(_), None) => Some(None),
        (None, Some(_)) => return Err(bad("develop.profile", "camera_profile needs camera_colour `local`")),
        (None, None) => None,
    };
    Ok((colour, camera_profile))
}

/// The history step of `develop.profile`.
pub(super) fn profile_label(id: Option<&str>, camera_profile: Option<&str>, colour: Option<lightcraft_develop::CameraColour>) -> String {
    // a local profile is named in the history (`Profile: A7 V Chart`), like the Switch step
    match (id, camera_profile) {
        (_, Some(file)) => {
            let name = crate::camera_profiles::local_profile(file).map_or_else(|| file.to_owned(), |l| l.name.clone());
            format!("Profile: {name}")
        }
        (None, None) => super::super::macos_colour::colour_label(colour).to_owned(),
        (Some(_), None) => "Profile".to_owned(),
    }
}
