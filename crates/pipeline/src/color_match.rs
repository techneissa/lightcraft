//! Fork (issue #491): shared OkLab colour matcher, used by Recolor (`crate::color_swap`),
//! the Color Range mask (`crate::masks::color_range`) and Keep Color (`crate::keep_color`), on CPU and GPU
//! (`crates/gpu/src/wgsl/color_match.wgsl`).
//!
//! A pixel's distance from a reference colour is three terms in OkLab, each over its own half-width:
//! - **hue** (an angle, left out when the reference colour is nearly grey),
//! - **saturation** as chroma over lightness (invariant to lighting strength because OkLab scales with the cube root
//!   of linear light, so shadows and highlights of a surface count as much as its middle),
//! - **lightness**.
//!
//! The three terms join as one Euclidean distance, and the weight stays 1 up to [`ColorMatch::edge`] and falls to 0 at
//! distance 1 with a smoothstep. A nearly grey pixel is not matched to a coloured reference by hue, and
//! [`ColorMatch::membership`] returns `[full, hue]` so weakly coloured edge pixels between two colours can take a new
//! hue alone without leaving a fringe of the old colour.

use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020, oklab_to_2020};
use lightcraft_develop::SwapArea;

use crate::recolor::{srgb_to_oklab, wrap};

/// Words per matcher key in GPU parameter / aux buffers ([`ColorMatch::words`]).
pub const MATCH_WORDS: usize = 9;

/// Hue half-width (radians) at Range 50 and Hue Range 50.
pub const HUE_WIDTH: f32 = 0.47;
/// Saturation (chroma over lightness) half-width at Range 50 and Saturation Range 50.
pub const SAT_WIDTH: f32 = 0.25;
/// Lightness half-width at Range 50 and Lightness Range 50.
pub const LUM_WIDTH: f32 = 0.675;
/// What a per-term range at 0 divides its half-width by, and at 100 multiplies it by (in even steps of ratio between):
/// a wide enough span that each slider visibly narrows and widens what the matcher reaches (issue #480).
pub const WIDTH_SPREAD: f32 = 4.0;
/// The fade's width (a share of the distance) at Edge Softness 0, and what Softness 100 adds: 50 fades over 0.55.
pub const FADE: [f32; 2] = [0.2, 0.7];
/// A reference colour with less chroma than the first value has no hue to select by; from the second it has all of it.
pub const FROM_COLOURED: [f32; 2] = [0.015, 0.05];
/// A pixel with less chroma than the first value is not of a coloured reference whatever its hue says; from the
/// second its hue counts fully.
pub const PIXEL_COLOURED: [f32; 2] = [0.004, 0.03];
/// The weakly coloured pixels that take the new hue alone ([`ColorMatch::membership`]): from none at the first chroma
/// to all at the second, and fading out again between the last two.
pub const WEAK_CHROMA: [f32; 4] = [0.008, 0.016, 0.03, 0.05];
/// The range view dims what is outside to this share of its lightness and drops its colour.
pub const VIEW_DIM: f32 = 0.38;
/// The range view's edge glow: how far a pixel at the middle of the fade moves to the accent colour.
pub const VIEW_GLOW: f32 = 0.3;
/// The default accent colour of the range view's edge glow (sRGB amber).
pub const VIEW_AMBER: [f64; 3] = [1.0, 0.72, 0.1];

/// Cubic smoothstep, safe for any `e0`, `e1`.
#[inline]
pub fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The five slider inputs (each 0..100, default 50) that shape a [`ColorMatch`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatchParams {
    pub range: f64,
    pub hue_range: f64,
    pub sat_range: f64,
    pub lum_range: f64,
    pub softness: f64,
}

impl Default for MatchParams {
    fn default() -> Self {
        Self { range: 50.0, hue_range: 50.0, sat_range: 50.0, lum_range: 50.0, softness: 50.0 }
    }
}

/// An oval area resolved for a per-pixel stage, in long-edge units (as the radial mask's).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AreaK {
    /// The centre.
    pub cx: f32,
    pub cy: f32,
    /// The cosine and sine of minus the turn.
    pub cos: f32,
    pub sin: f32,
    /// The semi-axes.
    pub rx: f32,
    pub ry: f32,
    /// The feather, 0..1 of the radius.
    pub feather: f32,
    /// Inside and outside swapped: the weight is 1 minus the oval's.
    pub invert: bool,
}

impl AreaK {
    /// The area of `a` on a photo of `ow × oh` (oriented, before crop: the frame's size).
    pub fn new(a: &SwapArea, ow: f64, oh: f64) -> AreaK {
        let a = a.sanitized();
        let long = ow.max(oh).max(1e-9);
        let (sin, cos) = (-a.angle.to_radians()).sin_cos();
        AreaK {
            cx: (a.center.x * ow / long) as f32,
            cy: (a.center.y * oh / long) as f32,
            cos: cos as f32,
            sin: sin as f32,
            rx: a.rx.max(1e-6) as f32,
            ry: a.ry.max(1e-6) as f32,
            feather: (a.feather / 100.0).clamp(0.0, 1.0) as f32,
            invert: a.invert,
        }
    }

    /// The weight at `p` (long-edge units), 0..1.
    #[inline]
    pub fn weight(&self, p: [f32; 2]) -> f32 {
        let (dx, dy) = (p[0] - self.cx, p[1] - self.cy);
        let (x, y) = (dx * self.cos - dy * self.sin, dx * self.sin + dy * self.cos);
        let r = ((x / self.rx).powi(2) + (y / self.ry).powi(2)).sqrt();
        let w = crate::masks::radial_falloff(r, self.feather);
        if self.invert { 1.0 - w } else { w }
    }

    /// The GPU's "has an area" word: 1 for an oval, 2 for its outside (`area_weight` in `color_match.wgsl`).
    #[inline]
    pub fn flag(&self) -> f32 {
        if self.invert { 2.0 } else { 1.0 }
    }

    /// The seven GPU words `[cx, cy, cos, sin, rx, ry, feather]`.
    #[inline]
    pub fn words(&self) -> [f32; 7] {
        [self.cx, self.cy, self.cos, self.sin, self.rx, self.ry, self.feather]
    }
}

/// Output pixel → long-edge units of the oriented photo (the radial mask's coordinates), as an affine
/// `[a, b, c, d, e, f]`: `x' = a·x + c·y + e`, `y' = b·x + d·y + f`.
pub fn out_to_long(out_to_norm: &lightcraft_geom::Affine, ow: f64, oh: f64) -> Option<[f32; 6]> {
    if !(ow > 0.0 && oh > 0.0 && ow.is_finite() && oh.is_finite()) {
        return None;
    }
    let long = ow.max(oh).max(1e-9);
    let (kx, ky) = (ow / long, oh / long);
    let [a, b, c, d, e, f] = out_to_norm.0;
    let m = [a * kx, b * ky, c * kx, d * ky, e * kx, f * ky].map(|v| v as f32);
    m.iter().all(|v| v.is_finite()).then_some(m)
}

/// Long-edge position of output pixel `(x, y)` (its centre) under `out_to_long`.
#[inline]
pub fn position(out_to_long: Option<[f32; 6]>, x: usize, y: usize) -> Option<[f32; 2]> {
    let [a, b, c, d, e, f] = out_to_long?;
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    Some([a * px + c * py + e, b * px + d * py + f])
}

/// One resolved reference colour and its matching widths.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorMatch {
    /// Reference colour: OkLab lightness, chroma, hue (radians), saturation (chroma over lightness).
    pub l: f32,
    pub c: f32,
    pub h: f32,
    pub sat: f32,
    /// Half-widths of the range: hue (radians), saturation, lightness.
    pub wh: f32,
    pub ws: f32,
    pub wl: f32,
    /// Where the fade starts, as a share of the distance (weight is 1 inside it): `1 - (0.2 + 0.7 * softness)`.
    pub edge: f32,
}

impl ColorMatch {
    /// Builds a matcher around OkLab colour `lab` with `params`.
    pub fn from_oklab(lab: [f32; 3], params: MatchParams) -> ColorMatch {
        let [l, c, h] = lab_to_lch(lab);
        let f = |v: f64| ((if v.is_finite() { v.clamp(0.0, 100.0) } else { 50.0 }) / 100.0) as f32;
        let reach = (f(params.range) * 2.0).max(0.05);
        // 50 is the half-width itself; each step of the slider multiplies it by the same ratio
        let width = |mid: f32, share: f64| mid * WIDTH_SPREAD.powf(2.0 * f(share) - 1.0) * reach;
        ColorMatch {
            l,
            c,
            h,
            sat: c / l.max(0.05),
            wh: width(HUE_WIDTH, params.hue_range),
            ws: width(SAT_WIDTH, params.sat_range),
            wl: width(LUM_WIDTH, params.lum_range),
            edge: 1.0 - (FADE[0] + FADE[1] * f(params.softness)),
        }
    }

    /// Builds a matcher around sRGB-encoded colour `srgb` (0..1 per channel) with `params`.
    pub fn from_srgb(srgb: [f64; 3], params: MatchParams) -> ColorMatch {
        Self::from_oklab(srgb_to_oklab(srgb), params)
    }

    /// The 9 GPU words `[l, c, cos(h), sin(h), sat, wh, ws, wl, edge]` matching `match_member` in `color_match.wgsl`.
    #[inline]
    pub fn words(&self) -> [f32; MATCH_WORDS] {
        let (s, c) = self.h.sin_cos();
        [self.l, self.c, c, s, self.sat, self.wh, self.ws, self.wl, self.edge]
    }

    /// How much a pixel of OkLCh `lch` belongs to this range: `[full, hue]` (0..1, smooth).
    /// `full` is the full-effect weight; `hue` (`>= full`) includes weakly coloured edge pixels near the hue.
    #[inline]
    pub fn membership(&self, lch: [f32; 3]) -> [f32; 2] {
        self.membership_sat(lch, lch[1] / lch[0].max(0.05))
    }

    /// [`ColorMatch::membership`] with the pixel's saturation `sat` measured elsewhere (Color Range takes it from
    /// the scene colour, before the selection tone map: `crate::masks::color_range`).
    #[inline]
    pub fn membership_sat(&self, lch: [f32; 3], sat: f32) -> [f32; 2] {
        let [l, c, h] = lch;
        let coloured = smooth(FROM_COLOURED[0], FROM_COLOURED[1], self.c);
        let dh_angle = wrap(h - self.h).abs();
        let dh = dh_angle / self.wh * coloured;
        let ds = (sat - self.sat) / self.ws;
        let dl = (l - self.l) / self.wl;
        let d = (dh * dh + ds * ds + dl * dl).sqrt();
        // a nearly grey pixel has no hue to match a coloured reference with
        let gate = 1.0 - coloured * (1.0 - smooth(PIXEL_COLOURED[0], PIXEL_COLOURED[1], c));
        let full = (1.0 - smooth(self.edge, 1.0, d)) * gate;
        let [c0, c1, c2, c3] = WEAK_CHROMA;
        let loose = 1.0 - smooth(self.wh * 1.2, self.wh * 2.0 + 0.1, dh_angle);
        let weak = smooth(c0, c1, c) * (1.0 - smooth(c2, c3, c));
        let in_light = 1.0 - smooth(0.5, 1.0, dl.abs());
        [full, full.max(loose * weak * coloured * in_light)]
    }

    /// Full membership weight of OkLCh `lch` (`membership(lch)[0]`).
    #[inline]
    pub fn weight(&self, lch: [f32; 3]) -> f32 {
        self.membership(lch)[0]
    }
}

/// The range view of display-linear Rec.2020 pixel `d` at weight `w` (0..1) and edge-glow colour `accent_lab` (OkLab):
/// the photo dimmed and drained of colour where `w == 0`, as it is where `w == 1`, with a glow on the fade between.
#[inline]
pub fn range_view(d: [f32; 3], w: f32, accent_lab: [f32; 3]) -> [f32; 3] {
    let w = w.clamp(0.0, 1.0);
    let lab = oklab_from_2020(d);
    let dim = [lab[0] * VIEW_DIM, 0.0, 0.0];
    let mut out: [f32; 3] = std::array::from_fn(|i| dim[i] + (lab[i] - dim[i]) * w);
    let glow = 4.0 * w * (1.0 - w) * VIEW_GLOW;
    let accent = [accent_lab[0].clamp(0.7, 0.95), accent_lab[1], accent_lab[2]];
    out = std::array::from_fn(|i| out[i] + (accent[i] - out[i]) * glow);
    oklab_to_2020(out)
}
