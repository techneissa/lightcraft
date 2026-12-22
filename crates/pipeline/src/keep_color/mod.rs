//! Fork (issue #492, `fork/keep-color.md`): Keep Color, which keeps one or more picked colours and turns
//! everything else black and white, using the shared OkLab colour matcher (`crate::color_match`).
//!
//! Runs in display-linear Rec.2020 right after Recolor (`crate::color_swap`) and before the vignette, on both CPU
//! (`crate::finish`) and GPU (`crates/gpu/src/wgsl/keep_color.wgsl`).

use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020, oklab_to_2020};
use lightcraft_develop::DevelopSettings;
use lightcraft_develop::keep_color::{MAX_COLORS, SECTION};

use crate::color_match::{AreaK, ColorMatch, MatchParams, VIEW_AMBER, out_to_long, position, range_view, smooth};
use crate::colorops::band_weights;
use crate::recolor::srgb_to_oklab;

/// Extra chroma multiplier at Boost 100 (`1.0 + boost * BOOST_SCALE`).
pub const BOOST_SCALE: f32 = 0.8;
/// Maximum chroma scale of the B&W Tint colour at Tint Strength 100.
pub const TINT_SCALE: f32 = 0.65;

/// Keep Color resolved once per render (`crate::finish::FinishParams::keep_color`).
#[derive(Clone, Debug, Default)]
pub struct KeepColorStage {
    /// Picked-colour matchers (up to [`MAX_COLORS`]).
    pub matchers: Vec<ColorMatch>,
    /// How grey the rest turns, 0..1.
    pub amount: f32,
    /// Extra saturation on the kept colour only, 0..1.
    pub boost: f32,
    /// B&W luminance mix across the 8 hue bands (-1..1 each).
    pub bw: [f32; 8],
    /// OkLab `(a, b)` tint applied to the B&W pixels (already scaled by `tint_amount` and [`TINT_SCALE`]).
    pub tint_ab: [f32; 2],
    /// Optional radial oval area (`None`: whole photo).
    pub area: Option<AreaK>,
    /// Output pixel → long-edge units affine (`Some` only when `area` is set).
    pub out_to_long: Option<[f32; 6]>,
    /// Draws the ⌥ range view instead of the effect (`Overlay::KeepColorRange`).
    pub view: bool,
    /// Accent colour in OkLab for the ⌥ view's edge glow.
    pub accent: [f32; 3],
}

impl KeepColorStage {
    /// Resolves `s.keep_color` ignoring the radial area.
    pub fn new(s: &DevelopSettings) -> KeepColorStage {
        Self::placed(s, &lightcraft_geom::Affine::IDENTITY, 0.0, 0.0)
    }

    /// Resolves `s.keep_color` for a render with `out_to_norm` on an oriented frame of `ow × oh`.
    pub fn placed(s: &DevelopSettings, out_to_norm: &lightcraft_geom::Affine, ow: f64, oh: f64) -> KeepColorStage {
        if !s.section_enabled(SECTION) || crate::color_swap::is_bw(s) || !s.keep_color.is_active() {
            return KeepColorStage::default();
        }
        let kc = s.keep_color.sanitized();
        let params = MatchParams {
            range: kc.range,
            hue_range: kc.hue_range,
            sat_range: kc.sat_range,
            lum_range: kc.lum_range,
            softness: kc.softness,
            rule: kc.rule,
        };
        let matchers: Vec<ColorMatch> = kc.colors.iter().take(MAX_COLORS).map(|&c| ColorMatch::from_srgb(c, params)).collect();
        if matchers.is_empty() {
            return KeepColorStage::default();
        }
        let amount = (kc.amount / 100.0) as f32;
        let boost = (kc.boost / 100.0) as f32;
        let bw = kc.bw_mix.bands().map(|v| (v / 100.0) as f32);
        let tint_ab = match kc.tint_color {
            Some(rgb) if kc.tint_amount > 0.0 => {
                let lab = srgb_to_oklab(rgb);
                let k = (kc.tint_amount / 100.0) as f32 * TINT_SCALE;
                [lab[1] * k, lab[2] * k]
            }
            _ => [0.0, 0.0],
        };
        let sized = ow > 0.0 && oh > 0.0 && ow.is_finite() && oh.is_finite();
        let area = kc.area.filter(|_| sized).map(|a| AreaK::new(&a, ow, oh));
        let out_to_long = area.is_some().then(|| out_to_long(out_to_norm, ow, oh)).flatten();
        KeepColorStage { matchers, amount, boost, bw, tint_ab, area, out_to_long, view: kc.view, accent: srgb_to_oklab(VIEW_AMBER) }
    }

    /// True when the stage leaves every pixel unchanged.
    #[inline]
    pub fn is_identity(&self) -> bool {
        self.matchers.is_empty() || (!self.view && self.amount <= 0.0 && self.boost <= 0.0)
    }

    /// Long-edge position of output pixel `(x, y)` for the radial area.
    #[inline]
    pub fn position(&self, x: usize, y: usize) -> Option<[f32; 2]> {
        position(self.out_to_long, x, y)
    }

    /// Keep weight (0..1) of OkLCh `lch` at `p` (long-edge units; `None` ignores the area).
    #[inline]
    pub fn weight_at(&self, lch: [f32; 3], p: Option<[f32; 2]>) -> f32 {
        let a = match (&self.area, p) {
            (Some(area), Some(p)) => area.weight(p),
            _ => 1.0,
        };
        if a <= 0.0 {
            return 0.0;
        }
        self.matchers.iter().map(|m| m.weight(lch)).fold(0.0f32, f32::max) * a
    }

    /// Applies Keep Color to display-linear Rec.2020 `d`, ignoring area.
    #[inline]
    pub fn apply(&self, d: [f32; 3]) -> [f32; 3] {
        self.apply_at(d, None)
    }

    /// Applies Keep Color to display-linear Rec.2020 `d` at `p` (long-edge units).
    #[inline]
    pub fn apply_at(&self, d: [f32; 3], p: Option<[f32; 2]>) -> [f32; 3] {
        if self.is_identity() {
            return d;
        }
        let lab = oklab_from_2020(d);
        let lch = lab_to_lch(lab);
        let w = self.weight_at(lch, p);
        if self.view {
            return range_view(d, w, self.accent);
        }
        let rest = (1.0 - w) * self.amount;
        if rest <= 0.0 && (self.boost <= 0.0 || w <= 0.0) {
            return d;
        }
        let k_boost = 1.0 + self.boost * BOOST_SCALE * w;
        let base = [lab[0], lab[1] * k_boost, lab[2] * k_boost];
        if rest <= 0.0 {
            return oklab_to_2020(base);
        }
        let bw_w = band_weights(lch[2]);
        let mix: f32 = (0..8).map(|i| bw_w[i] * self.bw[i]).sum();
        let l_bw = (lch[0] + mix * (lch[1] / 0.2).min(1.0) * 0.25).max(0.0);
        let ends = smooth(0.0, 0.15, l_bw) * (1.0 - smooth(0.85, 1.0, l_bw));
        let bw_lab = [l_bw, self.tint_ab[0] * ends, self.tint_ab[1] * ends];
        let out: [f32; 3] = std::array::from_fn(|i| base[i] + (bw_lab[i] - base[i]) * rest);
        oklab_to_2020(out)
    }
}

#[cfg(test)]
mod tests;
