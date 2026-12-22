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
//! distance 1 with a smoothstep. [`ColorMatch::membership`] returns `[full, hue]` so weakly coloured edge pixels between
//! two colours can take a new hue alone without leaving a fringe of the old colour.
//!
//! **What Range reaches** (issue #574): from 50 to [`OWN_RANGE`] it takes in every version of the reference's own colour,
//! light, dark, pale and strong: saturation and lightness widen a lot, the hue only short of the next colour. From there to
//! 100 the hue goes on to the neighbouring colours, the nearest first, and ends before the ones behind them ([`FAMILIES`];
//! each side of the hue has its own width). Hue Range widens the hue on top of that, never to every hue.
//!
//! **Neutrals**: a pixel's chroma opens a gate, whatever the ranges say. A coloured reference takes only pixels above
//! [`PIXEL_COLOURED`] (more in the darkest tones, where noise is colour: [`DARK_CHROMA`]; less for a pale or dark reference,
//! in proportion to its own chroma, so lavender finds lavender), a neutral one only pixels below [`PIXEL_NEUTRAL`].
//!
//! Every limit is in the key ([`ColorMatch::words`]), so the CPU and the GPU run one formula. An edit saved before issue
//! #574 (`rule` 0) has its old limits there: gates that never close and equal widths on both sides.

use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020, oklab_to_2020};
use lightcraft_develop::{SwapArea, color_swap::MATCH_RULE};

use crate::recolor::{srgb_to_oklab, wrap};

/// Words per matcher key in GPU parameter / aux buffers ([`ColorMatch::words`]).
pub const MATCH_WORDS: usize = 19;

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
pub const FROM_COLOURED: [f32; 2] = [0.015, 0.03];
/// A pixel with less chroma than the first value is not of a coloured reference whatever its hue says; from the second it
/// may be. A white 10 % out of balance has a chroma of 0.019, lavender (`#e6e6fa`) 0.027.
pub const PIXEL_COLOURED: [f32; 2] = [0.018, 0.028];
/// A pixel with more chroma than the second value is not of a neutral reference; up to the first it may be.
pub const PIXEL_NEUTRAL: [f32; 2] = [0.02, 0.04];
/// What the chroma limits gain in the darkest tones, and the lightness from where they gain all of it and none.
pub const DARK_CHROMA: f32 = 0.01;
pub const DARK_L: [f32; 2] = [0.12, 0.26];
/// The limits of an edit saved before issue #574: the reference's and the pixel's chroma, and a neutral gate no pixel
/// reaches.
pub const OLD_FROM_COLOURED: [f32; 2] = [0.015, 0.05];
pub const OLD_PIXEL_COLOURED: [f32; 2] = [0.004, 0.03];
pub const OLD_PIXEL_NEUTRAL: [f32; 2] = [1e3, 2e3];
/// The Range (0..1) up to which a coloured reference takes its own colour alone; from there on it goes to its neighbours.
pub const OWN_RANGE: f32 = 0.7;
/// What Range [`OWN_RANGE`] multiplies the saturation and lightness half-widths of a coloured reference by: every version
/// of the colour, from pale to strong and from light to dark, is then in.
pub const OWN_SPREAD: f32 = 6.0;

/// A colour family: how far Range reaches from its hue, in OkLab degrees.
pub struct Family {
    pub hue: f32,
    /// At [`OWN_RANGE`], towards the next family (its own `own` is what that one reaches back): short of that family, and
    /// under 45.
    pub own: f32,
    /// At Range 100, towards the next and the previous family: that one mostly in, the one behind it out.
    pub next: f32,
    pub previous: f32,
}

const fn family(hue: f32, own: f32, next: f32, previous: f32) -> Family {
    Family { hue, own, next, previous }
}

/// Red, orange, yellow, green, aqua, blue, purple, magenta.
pub const FAMILIES: [Family; 8] = [
    family(30.0, 27.0, 47.0, 82.0),
    family(56.0, 41.0, 73.0, 47.0),
    family(96.0, 43.5, 85.0, 64.0),
    family(143.0, 43.5, 94.0, 84.0),
    family(195.0, 43.5, 107.0, 94.0),
    family(266.0, 40.0, 71.0, 119.0),
    family(305.0, 38.0, 65.0, 71.0),
    family(341.0, 43.5, 73.0, 65.0),
];
/// The hue half-width (radians) at Hue Range 100, and what that multiplies a hue Range has already taken further by.
pub const HUE_REACH: f32 = 1.4;
pub const HUE_FURTHER: f32 = 1.25;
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

/// How far (radians) Range reaches from hue `h` (radians), `[towards a smaller hue, towards a larger one]`: its own colour
/// at `on` 0, its neighbours too at 1. Blended between the families of [`FAMILIES`].
pub fn family_reach(h: f32, on: f32) -> [f32; 2] {
    let deg = h.to_degrees().rem_euclid(360.0);
    let n = FAMILIES.len();
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    for (i, f) in FAMILIES.iter().enumerate() {
        let (next, before) = (&FAMILIES[(i + 1) % n], &FAMILIES[(i + n - 1) % n]);
        let (span, d) = ((next.hue - f.hue).rem_euclid(360.0), (deg - f.hue).rem_euclid(360.0));
        if d < span {
            let t = d / span;
            let down = mix(mix(before.own, f.own, t), mix(f.previous, next.previous, t), on);
            let up = mix(mix(f.own, next.own, t), mix(f.next, next.next, t), on);
            return [down.to_radians(), up.to_radians()];
        }
    }
    [HUE_WIDTH; 2]
}

/// How far Range `r` (0..1) is through its two parts: `[the own colour (0.5 to OWN_RANGE), the neighbours (from there to 1)]`,
/// 0..1 each.
pub(crate) fn range_parts(r: f32) -> [f32; 2] {
    [((r - 0.5) / (OWN_RANGE - 0.5)).clamp(0.0, 1.0), ((r - OWN_RANGE) / (1.0 - OWN_RANGE)).clamp(0.0, 1.0)]
}

/// What the chroma limits gain at lightness `l`, as a share of [`DARK_CHROMA`].
#[inline]
pub(crate) fn darkness(l: f32) -> f32 {
    1.0 - smooth(DARK_L[0], DARK_L[1], l)
}

/// The pixel limits of a coloured reference of lightness `l` and chroma `c`: [`PIXEL_COLOURED`] and [`DARK_CHROMA`], in
/// proportion for a reference whose own chroma is hardly above them.
pub(crate) fn pixel_gate(l: f32, c: f32) -> ([f32; 2], f32) {
    let share = (0.9 * c / (PIXEL_COLOURED[1] + DARK_CHROMA * darkness(l))).clamp(0.05, 1.0);
    (PIXEL_COLOURED.map(|v| v * share), DARK_CHROMA * share)
}

/// The five slider inputs (each 0..100, default 50) that shape a [`ColorMatch`], and its matching rule
/// ([`MATCH_RULE`]; 0: an edit saved before issue #574).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatchParams {
    pub range: f64,
    pub hue_range: f64,
    pub sat_range: f64,
    pub lum_range: f64,
    pub softness: f64,
    pub rule: u8,
}

impl Default for MatchParams {
    fn default() -> Self {
        Self { range: 50.0, hue_range: 50.0, sat_range: 50.0, lum_range: 50.0, softness: 50.0, rule: MATCH_RULE }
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
    /// Half-widths of the range: hue (radians; towards a smaller and a larger hue), saturation, lightness.
    pub wh: [f32; 2],
    pub ws: f32,
    pub wl: f32,
    /// Where the fade starts, as a share of the distance (weight is 1 inside it): `1 - (0.2 + 0.7 * softness)`.
    pub edge: f32,
    /// How much the reference is a colour (1) or a neutral (0).
    pub coloured: f32,
    /// The chroma a pixel of a coloured reference needs (none of it at the first value, all from the second), the chroma
    /// that takes it out of a neutral one, and what both gain in the darkest tones.
    pub pixel: [f32; 2],
    pub neutral: [f32; 2],
    pub dark: f32,
    /// Half-widths of the `hue` weight: hue and lightness.
    pub weak: [f32; 2],
    /// 1: the pixel's hue, and its chroma for the limits, are its scene colour's, where that is measured apart
    /// ([`Self::membership_scene`]).
    pub scene: f32,
}

impl ColorMatch {
    /// Builds a matcher around OkLab colour `lab` with `params`.
    pub fn from_oklab(lab: [f32; 3], params: MatchParams) -> ColorMatch {
        let [l, c, h] = lab_to_lch(lab);
        Self::with_scene(lab, [c / l.max(0.05), c, h], params)
    }

    /// [`Self::from_oklab`] with the reference's saturation, chroma for the limits and hue measured elsewhere (as
    /// [`Self::membership_scene`] takes a pixel's).
    pub fn with_scene(lab: [f32; 3], [sat, scene_c, scene_h]: [f32; 3], params: MatchParams) -> ColorMatch {
        let [l, c, h] = lab_to_lch(lab);
        let f = |v: f64| ((if v.is_finite() { v.clamp(0.0, 100.0) } else { 50.0 }) / 100.0) as f32;
        let reach = (f(params.range) * 2.0).max(0.05);
        // 50 is the half-width itself; each step of the slider multiplies it by the same ratio
        let width = |mid: f32, share: f64, reach: f32| mid * WIDTH_SPREAD.powf(2.0 * f(share) - 1.0) * reach;
        let edge = 1.0 - (FADE[0] + FADE[1] * f(params.softness));
        if params.rule < MATCH_RULE {
            let (wh, wl) = (width(HUE_WIDTH, params.hue_range, reach), width(LUM_WIDTH, params.lum_range, reach));
            return ColorMatch {
                l,
                c,
                h,
                sat,
                wh: [wh; 2],
                ws: width(SAT_WIDTH, params.sat_range, reach),
                wl,
                edge,
                coloured: smooth(OLD_FROM_COLOURED[0], OLD_FROM_COLOURED[1], c),
                pixel: OLD_PIXEL_COLOURED,
                neutral: OLD_PIXEL_NEUTRAL,
                dark: 0.0,
                weak: [wh, wl],
                scene: 0.0,
            };
        }
        let (h, gain) = (scene_h, DARK_CHROMA * darkness(l));
        let coloured = smooth(FROM_COLOURED[0] + gain, FROM_COLOURED[1] + gain, scene_c);
        let (pixel, dark) = pixel_gate(l, scene_c);
        // up to 50 Range narrows all three alike; above, a colour goes through its two parts and a neutral widens evenly
        let ([own, on], near) = (range_parts(f(params.range)), reach.min(1.0));
        let hue = f(params.hue_range);
        let wh = family_reach(h, on).map(|family| {
            let w = HUE_WIDTH * near + (family - HUE_WIDTH) * own;
            let widest = (HUE_REACH * near).max(w * HUE_FURTHER);
            if hue > 0.5 { w + (widest - w) * (2.0 * hue - 1.0) } else { w * WIDTH_SPREAD.powf(2.0 * hue - 1.0) }
        });
        let wide = near * reach.max(1.0).powf(1.0 - coloured) * OWN_SPREAD.powf(own * coloured);
        let wl = width(LUM_WIDTH, params.lum_range, wide);
        ColorMatch {
            l,
            c,
            h,
            sat,
            wh,
            ws: width(SAT_WIDTH, params.sat_range, wide),
            wl,
            edge,
            coloured,
            pixel,
            neutral: PIXEL_NEUTRAL,
            dark: DARK_CHROMA + (dark - DARK_CHROMA) * coloured,
            weak: [wh[0].max(wh[1]).min(HUE_WIDTH), wl.min(LUM_WIDTH)],
            scene: 1.0,
        }
    }

    /// Builds a matcher around sRGB-encoded colour `srgb` (0..1 per channel) with `params`.
    pub fn from_srgb(srgb: [f64; 3], params: MatchParams) -> ColorMatch {
        Self::from_oklab(srgb_to_oklab(srgb), params)
    }

    /// The GPU words, in the order `match_member` in `color_match.wgsl` reads them.
    #[inline]
    pub fn words(&self) -> [f32; MATCH_WORDS] {
        let (s, c) = self.h.sin_cos();
        let ([down, up], [p0, p1], [n0, n1], [hh, hl]) = (self.wh, self.pixel, self.neutral, self.weak);
        [self.l, self.c, c, s, self.sat, down, up, self.ws, self.wl, self.edge, self.coloured, p0, p1, n0, n1, self.dark, hh, hl, self.scene]
    }

    /// How much a pixel of OkLCh `lch` belongs to this range: `[full, hue]` (0..1, smooth).
    /// `full` is the full-effect weight; `hue` (`>= full`) includes weakly coloured edge pixels near the hue.
    #[inline]
    pub fn membership(&self, lch: [f32; 3]) -> [f32; 2] {
        self.membership_scene(lch, [lch[1] / lch[0].max(0.05), lch[1], lch[2]])
    }

    /// [`ColorMatch::membership`] with the pixel's saturation, chroma for the limits and hue measured
    /// elsewhere (Color Range takes them from the scene colour, before the selection tone map:
    /// `crate::masks::color_range`).
    #[inline]
    pub fn membership_scene(&self, lch: [f32; 3], [sat, scene_c, scene_h]: [f32; 3]) -> [f32; 2] {
        let [l, c, h] = lch;
        let coloured = self.coloured;
        let turn = wrap(if self.scene > 0.5 { scene_h } else { h } - self.h);
        let dh_angle = turn.abs();
        let dh = dh_angle / self.wh[usize::from(turn >= 0.0)] * coloured;
        let ds = (sat - self.sat) / self.ws;
        let dl = (l - self.l) / self.wl;
        let d = (dh * dh + ds * ds + dl * dl).sqrt();
        // a nearly grey pixel is not of a coloured reference, nor a coloured one of a neutral
        let (gc, gain) = (c + (scene_c - c) * self.scene, self.dark * darkness(l));
        let neutral = 1.0 - smooth(self.neutral[0] + gain, self.neutral[1] + gain, gc);
        let gate = neutral - coloured * (neutral - smooth(self.pixel[0] + gain, self.pixel[1] + gain, gc));
        let full = (1.0 - smooth(self.edge, 1.0, d)) * gate;
        let [c0, c1, c2, c3] = WEAK_CHROMA;
        let [hh, hl] = self.weak;
        let loose = 1.0 - smooth(hh * 1.2, hh * 2.0 + 0.1, dh_angle);
        let weak = smooth(c0, c1, c) * (1.0 - smooth(c2, c3, c));
        let in_light = 1.0 - smooth(0.5, 1.0, ((l - self.l) / hl).abs());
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

#[cfg(test)]
#[path = "color_match/tests.rs"]
mod tests;
