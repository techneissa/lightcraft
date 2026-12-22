//! The fork's own settings types, kept out of official's `settings.rs`: the fields and variants that hold them stay there
//! (saved data).

use super::{ColorGrading, LocalAdjustments, MaskShape, is_false};
use crate::color_swap::MATCH_RULE;
use lightcraft_geom::Point;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The starting colour of a raw that carries no colour matrices (NEF, ARW, CR3, …).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CameraColour {
    /// The first available of: a camera profile with tone fitted to the file's JPEG, a look fitted
    /// to the file's JPEG, the model's spectral matrices, the neutral fallback.
    #[default]
    Auto,
    /// The model's matrices from measured spectral sensitivities with LightCraft's default tone
    /// curve, never the embedded JPEG; [`CameraColour::Auto`] for a model without them.
    Colorimetric,
    /// The user's own profile file for the photo's camera ([`Profile::camera_profile`]): its matrix and table are the
    /// base colour, the tone is fitted to the file's JPEG. A missing, invalid or other-camera file renders as
    /// [`CameraColour::Auto`] with a note, and the choice is kept.
    Local,
    /// The Mac's own raw decoder (macOS Colour): a computer or camera it can't make it for renders as
    /// [`CameraColour::Auto`] and says why. Declared with [`CameraColour::Local`] in catalog format v10, so a library that
    /// holds it is never read as corrupt.
    Macos,
}

impl CameraColour {
    pub fn is_auto(&self) -> bool {
        *self == CameraColour::Auto
    }
}

pub(super) fn no_pressure(p: &Arc<[f32]>) -> bool {
    p.is_empty()
}

/// Shared-matcher tuning for [`MaskShape::ColorRange`] (fork, issue #491): per-axis widths and edge softness,
/// 0..100 each (50 = default). Masks saved before #491 carry `None` and keep the legacy matcher so they render
/// identically.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorRangeTuning {
    #[serde(default = "default_fifty")]
    pub hue_range: f64,
    #[serde(default = "default_fifty")]
    pub sat_range: f64,
    #[serde(default = "default_fifty")]
    pub lum_range: f64,
    #[serde(default = "default_fifty")]
    pub softness: f64,
    /// Which colour matching the mask uses ([`MATCH_RULE`]; 0: as saved before it).
    #[serde(default, skip_serializing_if = "crate::color_swap::is_old_rule")]
    pub rule: u8,
}

fn default_fifty() -> f64 {
    50.0
}

impl Default for ColorRangeTuning {
    fn default() -> Self {
        Self { hue_range: 50.0, sat_range: 50.0, lum_range: 50.0, softness: 50.0, rule: MATCH_RULE }
    }
}

impl ColorRangeTuning {
    /// Clamped to 0..=100 (non-finite values default to 50).
    pub fn sanitized(self) -> Self {
        let f = |v: f64| if v.is_finite() { v.clamp(0.0, 100.0) } else { 50.0 };
        Self { hue_range: f(self.hue_range), sat_range: f(self.sat_range), lum_range: f(self.lum_range), softness: f(self.softness), rule: self.rule }
    }
}

/// A box drawn around an object of an Object selection (issue #490), in the mask's coordinates like its clicks
/// (`x0 ≤ x1`, `y0 ≤ y1`): the object inside is added, or taken away with `exclude`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ObjectBox {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exclude: bool,
}

impl ObjectBox {
    /// The box around `points` (any order), `None` when they hold no area or a number that isn't finite.
    pub fn around(points: impl IntoIterator<Item = Point>, exclude: bool) -> Option<ObjectBox> {
        let mut b = ObjectBox { x0: f64::INFINITY, y0: f64::INFINITY, x1: f64::NEG_INFINITY, y1: f64::NEG_INFINITY, exclude };
        for p in points {
            if !(p.x.is_finite() && p.y.is_finite()) {
                return None;
            }
            (b.x0, b.y0, b.x1, b.y1) = (b.x0.min(p.x), b.y0.min(p.y), b.x1.max(p.x), b.y1.max(p.y));
        }
        (b.x0 < b.x1 && b.y0 < b.y1).then_some(b)
    }

    /// Its four corners.
    pub fn corners(&self) -> [Point; 4] {
        [Point::new(self.x0, self.y0), Point::new(self.x1, self.y0), Point::new(self.x1, self.y1), Point::new(self.x0, self.y1)]
    }

    /// The part inside the unit square, `None` when nothing is.
    pub fn clipped(&self) -> Option<ObjectBox> {
        ObjectBox::around(self.corners().map(|p| Point::new(p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0))), self.exclude)
    }
}

impl MaskShape {
    /// After an edit of the shape `before`: a Color Range on the shared matcher whose colours or ranges changed takes
    /// today's matching ([`MATCH_RULE`]); unchanged, it keeps the one it had.
    pub fn settle_color_rule(&mut self, before: &MaskShape) {
        let MaskShape::ColorRange { samples, refine, tuning: Some(t) } = self else { return };
        let old = match before {
            MaskShape::ColorRange { samples: s0, refine: r0, tuning: Some(t0) } if s0 == samples && r0 == refine => Some(t0),
            _ => None,
        };
        t.rule = match old {
            Some(t0) if (ColorRangeTuning { rule: t.rule, ..*t0 }) == *t => t0.rule,
            _ => MATCH_RULE,
        };
    }

    /// Create an automatic Subject mask shape with default empty segmentation.
    pub fn subject() -> Self {
        MaskShape::Subject { seg: None, detail: Vec::new(), edge: 0.0 }
    }

    /// Create an automatic Sky mask shape with default empty segmentation.
    pub fn sky() -> Self {
        MaskShape::Sky { seg: None, detail: Vec::new(), edge: 0.0 }
    }

    /// Create an automatic Background mask shape with default empty segmentation.
    pub fn background() -> Self {
        MaskShape::Background { seg: None, detail: Vec::new(), edge: 0.0 }
    }

    /// A People shape of `parts` of person `person`, without a stored selection (fork, `fork/select-people.md`).
    pub fn people(person: u32, parts: Vec<String>) -> Self {
        MaskShape::People { person, parts, face: None, seg: None, detail: Vec::new(), edge: 0.0 }
    }

    /// A Describe shape for `text` over the whole photo, without a selection yet.
    pub fn prompt(text: impl Into<String>) -> Self {
        MaskShape::Prompt { text: text.into(), seg: None, detail: Vec::new(), edge: 0.0, region: None }
    }

    /// The part of the photo a Describe shape is limited to ([`MaskShape::Prompt`]'s `region`, cleaned by
    /// [`prompt_region`]); `None` for the whole photo and every other shape.
    pub fn region(&self) -> Option<[f64; 4]> {
        match self {
            MaskShape::Prompt { region: Some(r), .. } => prompt_region(*r),
            _ => None,
        }
    }

    /// Create a Depth Range mask shape with sanitized near/far bounds and independent near/far feathers (0..=1).
    pub fn depth_range(lo: f64, hi: f64, lo_feather: f64, hi_feather: f64) -> Self {
        let clamp01 = |v: f64, fallback: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { fallback };
        let lo = clamp01(lo, 0.0);
        let hi = clamp01(hi, 1.0).max(lo);
        let lf = clamp01(lo_feather, 0.0);
        let hf = clamp01(hi_feather, 0.0);
        MaskShape::DepthRange { lo, hi, feather: 0.5 * (lf + hf), lo_feather: Some(lf), hi_feather: Some(hf) }
    }

    /// Resolved `(lo, hi, lo_feather, hi_feather)` for a [`MaskShape::DepthRange`], sanitized to `0..=1`
    /// with `lo <= hi`. Old edits that stored only `feather` use it for both ends.
    pub fn depth_range_params(&self) -> Option<(f64, f64, f64, f64)> {
        let MaskShape::DepthRange { lo, hi, feather, lo_feather, hi_feather } = self else { return None };
        let clamp01 = |v: f64, fallback: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { fallback };
        let lo = clamp01(*lo, 0.0);
        let hi = clamp01(*hi, 1.0).max(lo);
        let f = clamp01(*feather, 0.0);
        let lf = lo_feather.map_or(f, |v| clamp01(v, f));
        let hf = hi_feather.map_or(f, |v| clamp01(v, f));
        Some((lo, hi, lf, hf))
    }

    /// The segmentation mask data for shapes that carry one (Object, Describe/Prompt, Subject, Sky, Background).
    pub fn seg(&self) -> Option<&crate::SegMask> {
        match self {
            MaskShape::Object { seg, .. }
            | MaskShape::Prompt { seg, .. }
            | MaskShape::Subject { seg, .. }
            | MaskShape::Sky { seg, .. }
            | MaskShape::Background { seg, .. }
            | MaskShape::People { seg, .. } => seg.as_ref(),
            _ => None,
        }
    }
}

/// Smallest side of a Describe region, normalized: a smaller box (a slip of the mouse, a hostile document) is no area
/// to look in.
pub const MIN_PROMPT_REGION: f64 = 0.005;

/// A Describe region (`[x0, y0, x1, y1]`, normalized) made safe to use: inside the photo, corners in order, each side
/// at least [`MIN_PROMPT_REGION`]. `None` when it holds a non-finite number, is smaller than that, or covers (nearly)
/// the whole photo: the whole photo is looked in then.
pub fn prompt_region(r: [f64; 4]) -> Option<[f64; 4]> {
    if !r.iter().all(|v| v.is_finite()) {
        return None;
    }
    let (x0, x1) = (r[0].min(r[2]).clamp(0.0, 1.0), r[0].max(r[2]).clamp(0.0, 1.0));
    let (y0, y1) = (r[1].min(r[3]).clamp(0.0, 1.0), r[1].max(r[3]).clamp(0.0, 1.0));
    if x1 - x0 < MIN_PROMPT_REGION || y1 - y0 < MIN_PROMPT_REGION {
        return None;
    }
    // (a view that shows all but a sliver of the photo is the whole photo)
    ((x1 - x0) * (y1 - y0) < 0.98).then_some([x0, y0, x1, y1])
}

/// How a Remove or Content-Aware spot is filled (fork feature, `fork/lama-fill.md`). A spot saved without it, and a
/// build that does not know it, reads as [`SpotFill::Classic`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpotFill {
    /// The patch-based fill the app always had.
    #[default]
    Classic,
    /// The LaMa neural fill (needs its model; without it the spot shows the Classic fill).
    Lama,
}

impl SpotFill {
    pub fn is_classic(&self) -> bool {
        *self == SpotFill::Classic
    }

    /// The name used in commands and files: `classic` or `lama`.
    pub fn name(self) -> &'static str {
        match self {
            SpotFill::Classic => "classic",
            SpotFill::Lama => "lama",
        }
    }

    /// The fill a command names (case does not matter).
    pub fn from_name(name: &str) -> Option<SpotFill> {
        match name.trim().to_ascii_lowercase().as_str() {
            "classic" => Some(SpotFill::Classic),
            "lama" => Some(SpotFill::Lama),
            _ => None,
        }
    }
}

/// A cached, source-bound correction applied before ordinary develop edits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reflection {
    /// Original-source coordinates (before user crop/rotation), expressed as percentages.
    pub limit_region: bool,
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub protect_sky: bool,
    pub detail_protection: f64,
    pub model: String,
    pub enabled: bool,
    pub correction: String,
    pub source_key: String,
    pub amount: f64,
    pub quality: u32,
    /// Fork feature (`fork/glare-highlights.md`): reflections in glass or glare, the areas the model ran on (none: the
    /// whole photo), and the glare settings. Not written while default.
    #[serde(skip_serializing_if = "crate::ReflectionMode::is_reflections")]
    pub mode: crate::ReflectionMode,
    #[serde(skip_serializing_if = "Vec::is_empty", with = "crate::reflection_area::areas")]
    pub area: Vec<crate::ReflectionArea>,
    #[serde(skip_serializing_if = "crate::Glare::is_default")]
    pub glare: crate::Glare,
}

impl Reflection {
    pub fn is_default(&self) -> bool {
        self.correction.is_empty() && self.amount == 0.0
    }
}

impl Default for Reflection {
    fn default() -> Self {
        Self {
            enabled: false,
            correction: String::new(),
            source_key: String::new(),
            amount: 0.0,
            quality: 0,
            limit_region: false,
            left: 0.0,
            top: 0.0,
            right: 100.0,
            bottom: 100.0,
            protect_sky: false,
            detail_protection: 0.0,
            model: String::new(),
            mode: Default::default(),
            area: Vec::new(),
            glare: Default::default(),
        }
    }
}

impl ColorGrading {
    pub fn is_default(&self) -> bool {
        *self == ColorGrading::default()
    }
}

impl LocalAdjustments {
    /// After an edit of `before`: a Recolor whose colours or Range changed, or that was off, takes today's matching
    /// ([`MATCH_RULE`]).
    pub fn settle_recolor_rule(&mut self, before: &LocalAdjustments) {
        let reach =
            |a: &LocalAdjustments| [a.recolor_r, a.recolor_g, a.recolor_b, a.recolor_range, a.recolor_from_r, a.recolor_from_g, a.recolor_from_b];
        if reach(self) != reach(before) || (before.recolor <= 0.0 && self.recolor > 0.0) {
            self.recolor_rule = f64::from(MATCH_RULE);
        }
    }
}

impl super::Crop {
    /// Nobody has cropped or turned the photo yet: the crop tool shows its own ratio for it. A flip cuts nothing off, so a
    /// photo that was only flipped counts too (issue #575).
    pub fn is_untouched(&self) -> bool {
        *self == super::Crop { flip_h: self.flip_h, flip_v: self.flip_v, ..Default::default() }
    }
}

#[cfg(test)]
mod depth_range_tests {
    use super::*;

    #[test]
    fn depth_range_loads_legacy_symmetric_feather_and_round_trips_independent_feathers() {
        let old = r#"{"kind":"depthRange","lo":0.2,"hi":0.6,"feather":0.15}"#;
        let shape: MaskShape = serde_json::from_str(old).expect("legacy depthRange JSON loads");
        let (lo, hi, lf, hf) = shape.depth_range_params().expect("depth range params");
        assert!((lo - 0.2).abs() < 1e-9 && (hi - 0.6).abs() < 1e-9);
        assert!((lf - 0.15).abs() < 1e-9 && (hf - 0.15).abs() < 1e-9);

        let asymmetric = MaskShape::depth_range(0.25, 0.7, 0.05, 0.2);
        let json = serde_json::to_string(&asymmetric).expect("serialize");
        let back: MaskShape = serde_json::from_str(&json).expect("deserialize");
        let (lo2, hi2, lf2, hf2) = back.depth_range_params().expect("round-trip params");
        assert!(lo2 < hi2 && lf2 < hf2);
        assert!((lf2 - 0.05).abs() < 1e-9 && (hf2 - 0.2).abs() < 1e-9);
    }
}
