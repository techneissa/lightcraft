//! Fork (issue #492, `fork/keep-color.md`): Keep Color, which keeps one or more picked colours and turns
//! everything else black and white, with a smooth edge using the shared OkLab colour matcher (`lightcraft_pipeline::color_match`).
//!
//! Lives in its own JSON namespace (`fork_keep_color`): omitted while at default, read leniently so malformed or
//! partial data never breaks a photo's settings. Every scalar slider is registered in `controls` (`keepColor.*`).

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::color_swap::{MATCH_RULE, SwapArea, is_old_rule, read_rule};
use crate::settings::BwMix;

/// The settings' JSON key.
pub const KEY: &str = "fork_keep_color";

/// The section id (its eye, `section.keepColor`).
pub const SECTION: &str = "keepColor";

/// Maximum picked colours kept at once.
pub const MAX_COLORS: usize = 5;

/// Default sepia tint colour (sRGB 0..1, `#c49a6c`).
pub const TINT_SEPIA: [f64; 3] = [196.0 / 255.0, 154.0 / 255.0, 108.0 / 255.0];
/// Default cool tint colour (sRGB 0..1, `#6a8fb8`).
pub const TINT_COOL: [f64; 3] = [106.0 / 255.0, 143.0 / 255.0, 184.0 / 255.0];

/// Keep Color settings for a photo.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeepColor {
    /// Picked colours to keep, sRGB-encoded 0..1 (up to [`MAX_COLORS`]). Empty: stage is identity.
    pub colors: Vec<[f64; 3]>,
    /// How far from a picked colour still counts, 0..100 (50 = default).
    pub range: f64,
    /// Per-axis half-width multipliers, 0..100 (50 = as Range says).
    pub hue_range: f64,
    pub sat_range: f64,
    pub lum_range: f64,
    /// Edge softness, 0..100 (50 = default).
    pub softness: f64,
    /// How grey the rest becomes: 100 = full B&W, 0 = untouched colour.
    pub amount: f64,
    /// Extra saturation added to the kept colour only, 0..100.
    pub boost: f64,
    /// Black-and-white brightness mix for the desaturated part (8 hue bands, -100..100).
    pub bw_mix: BwMix,
    /// Optional tint colour for the desaturated part, sRGB-encoded 0..1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tint_color: Option<[f64; 3]>,
    /// Tint strength, 0..100 (0 = no tint).
    pub tint_amount: f64,
    /// Optional oval area the kept colour is limited to (`None`: whole photo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<SwapArea>,
    /// Which colour matching it uses ([`MATCH_RULE`]; 0: as saved before it).
    #[serde(skip_serializing_if = "is_old_rule")]
    pub rule: u8,
    /// Not saved: draws the kept-colour range view (⌥ over sliders or photo, `Overlay::KeepColorRange`).
    #[serde(skip)]
    pub view: bool,
}

impl Default for KeepColor {
    fn default() -> Self {
        Self {
            colors: Vec::new(),
            range: 50.0,
            hue_range: 50.0,
            sat_range: 50.0,
            lum_range: 50.0,
            softness: 50.0,
            amount: 100.0,
            boost: 0.0,
            bw_mix: BwMix::default(),
            tint_color: None,
            tint_amount: 0.0,
            area: None,
            rule: MATCH_RULE,
            view: false,
        }
    }
}

impl KeepColor {
    /// True when at default (omitted from serialized JSON).
    pub fn is_default(&self) -> bool {
        let mut a = self.clone();
        a.view = false;
        a.rule = MATCH_RULE;
        a == Self::default()
    }

    /// True when Keep Color has at least one colour picked and can affect pixels (or is in ⌥ view).
    pub fn is_active(&self) -> bool {
        !self.colors.is_empty() && (self.view || (self.amount.is_finite() && self.amount > 0.0) || (self.boost.is_finite() && self.boost > 0.0))
    }

    /// After an edit of `before`: a changed colour or range takes today's matching ([`MATCH_RULE`]).
    pub fn settle_rule(&mut self, before: &KeepColor) {
        let ranges = |k: &KeepColor| [k.range, k.hue_range, k.sat_range, k.lum_range, k.softness];
        if self.colors != before.colors || ranges(self) != ranges(before) {
            self.rule = MATCH_RULE;
        }
    }

    /// The rule after `block` (a partial Keep Color that may not name one) was merged onto `before`: a whole block without
    /// a rule was saved before there was one and keeps the old matching; a part of one is an edit ([`Self::settle_rule`]).
    pub(crate) fn settle_merged(&mut self, before: &KeepColor, block: Option<&Value>) {
        let Some(o) = block.and_then(Value::as_object).filter(|o| !o.contains_key("rule")) else { return };
        if ["colors", "range", "hue_range", "sat_range", "lum_range", "softness"].iter().all(|k| o.contains_key(*k)) {
            self.rule = 0;
        } else {
            self.rule = before.rule;
            self.settle_rule(before);
        }
    }

    /// Clamps every number and colour channel into range (non-finite values take their defaults).
    pub fn sanitized(&self) -> KeepColor {
        let d = KeepColor::default();
        let pct = |v: f64, def: f64| if v.is_finite() { v.clamp(0.0, 100.0) } else { def };
        let band = |v: f64| if v.is_finite() { v.clamp(-100.0, 100.0) } else { 0.0 };
        let rgb = |c: [f64; 3]| c.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        KeepColor {
            colors: self.colors.iter().take(MAX_COLORS).copied().map(rgb).collect(),
            range: pct(self.range, d.range),
            hue_range: pct(self.hue_range, d.hue_range),
            sat_range: pct(self.sat_range, d.sat_range),
            lum_range: pct(self.lum_range, d.lum_range),
            softness: pct(self.softness, d.softness),
            amount: pct(self.amount, d.amount),
            boost: pct(self.boost, d.boost),
            bw_mix: BwMix {
                red: band(self.bw_mix.red),
                orange: band(self.bw_mix.orange),
                yellow: band(self.bw_mix.yellow),
                green: band(self.bw_mix.green),
                aqua: band(self.bw_mix.aqua),
                blue: band(self.bw_mix.blue),
                purple: band(self.bw_mix.purple),
                magenta: band(self.bw_mix.magenta),
            },
            tint_color: self.tint_color.map(rgb),
            tint_amount: pct(self.tint_amount, d.tint_amount),
            area: self.area.map(|a| a.sanitized()),
            rule: self.rule,
            view: self.view,
        }
    }

    fn from_value(v: &Value) -> KeepColor {
        let d = KeepColor::default();
        let Some(obj) = v.as_object() else { return d };
        let num = |k: &str, def: f64| obj.get(k).and_then(Value::as_f64).unwrap_or(def);
        let parse_rgb = |val: &Value| -> Option<[f64; 3]> {
            let a = val.as_array()?;
            let [r, g, b] = a.as_slice() else { return None };
            Some([r.as_f64()?, g.as_f64()?, b.as_f64()?])
        };
        let colors =
            obj.get("colors").and_then(Value::as_array).map(|a| a.iter().filter_map(parse_rgb).take(MAX_COLORS).collect()).unwrap_or_default();
        let bw_mix = obj.get("bw_mix").and_then(|v| serde_json::from_value::<BwMix>(v.clone()).ok()).unwrap_or_default();
        KeepColor {
            colors,
            range: num("range", d.range),
            hue_range: num("hue_range", d.hue_range),
            sat_range: num("sat_range", d.sat_range),
            lum_range: num("lum_range", d.lum_range),
            softness: num("softness", d.softness),
            amount: num("amount", d.amount),
            boost: num("boost", d.boost),
            bw_mix,
            tint_color: obj.get("tint_color").and_then(parse_rgb),
            tint_amount: num("tint_amount", d.tint_amount),
            area: obj.get("area").and_then(SwapArea::from_value),
            rule: read_rule(obj.get("rule")),
            view: false,
        }
        .sanitized()
    }
}

impl<'de> Deserialize<'de> for KeepColor {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(de)?;
        Ok(KeepColor::from_value(&v))
    }
}

/// Lenient deserializer for `DevelopSettings::keep_color`: null or malformed data becomes default.
pub fn deserialize_opt<'de, D: Deserializer<'de>>(de: D) -> Result<KeepColor, D::Error> {
    let v = Value::deserialize(de)?;
    Ok(KeepColor::from_value(&v))
}

/// Writes `fork_keep_color` explicitly for Copy / Paste / Sync / Preset merges so pasting an empty Keep Color
/// clears colours, tint, and area on the target photo.
pub(crate) fn state_for_merge(out: &mut Value, s: &crate::DevelopSettings) {
    let Some(root) = out.as_object_mut() else { return };
    if s.keep_color.is_default() {
        root.insert(KEY.to_string(), Value::Null);
    } else if let Some(Value::Object(obj)) = root.get_mut(KEY) {
        obj.entry("tint_color").or_insert(Value::Null);
        obj.entry("area").or_insert(Value::Null);
        obj.entry("rule").or_insert(Value::from(s.keep_color.rule));
    } else {
        let mut obj = Map::new();
        obj.insert("tint_color".into(), Value::Null);
        obj.insert("area".into(), Value::Null);
        root.insert(KEY.to_string(), Value::Object(obj));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_json_reads_leniently_and_caps_colors() {
        let v = serde_json::json!({
            "colors": [[1.0, 0.0, 0.0], "bad", [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 0.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]],
            "range": "wide",
            "amount": 150.0,
            "boost": -10.0,
            "tint_color": [0.8, 0.6, 0.4],
            "tint_amount": 40.0
        });
        let kc: KeepColor = serde_json::from_value(v).unwrap_or_default();
        assert_eq!(kc.colors.len(), MAX_COLORS);
        assert_eq!(kc.range, 50.0);
        assert_eq!(kc.amount, 100.0);
        assert_eq!(kc.boost, 0.0);
        assert_eq!(kc.tint_color, Some([0.8, 0.6, 0.4]));
        assert_eq!(kc.tint_amount, 40.0);
        let from_null: KeepColor = serde_json::from_value(Value::Null).unwrap_or_default();
        assert_eq!(from_null, KeepColor::default());
    }

    #[test]
    fn copying_an_empty_keep_color_clears_the_target() {
        let mut photo = crate::DevelopSettings::default();
        photo.keep_color.colors.push([0.9, 0.1, 0.1]);
        photo.keep_color.tint_color = Some(TINT_SEPIA);
        photo.keep_color.area = Some(SwapArea::default());
        let clip = crate::extract_groups(&crate::DevelopSettings::default(), &[crate::SettingsGroup::KeepColor]);
        let merged = photo.merged(&clip).expect("merge");
        assert!(merged.keep_color.is_default(), "merged: {:?}", merged.keep_color);
    }
}
