//! Fork (issue #460, `fork/color-swap.md`): Recolor, which replaces one colour with another across the whole photo.
//!
//! It works on display-linear colour in OkLab, after the colour stage and the masks' Recolor and before the vignette
//! (the stage `crate::finish` runs a pixel through), and the GPU kernel (`color_swap.wgsl`) repeats it step by step.
//! Entries run in order: each sees what the one before it made, so a chain (blue to red, then red to green) works as
//! written.
//!
//! **Which pixels** ([`SwapK::weight`], 0..1): the distance of a pixel from the From colour in three terms, each over
//! its own half-width: the hue (an angle, ignored when the From colour is nearly grey), the saturation as
//! chroma over lightness, and the lightness. Chroma over lightness stays the same when light falls on a surface more
//! or less strongly (OkLab scales with the cube root of light), so a shirt's shadows and highlights are as much "the
//! shirt" as its middle, which is what lets a swap work in light and shadow. The three terms join as one distance, and
//! the weight is 1 up to [`SwapK::edge`] (a share of the distance) and falls to 0 at the distance 1 with a smoothstep:
//! no step anywhere in the colour space, so no banding in a gradient and no halo at an edge. Range widens saturation and
//! lightness most and the hue up to its family's edge, neutrals stay out ([`crate::color_match`]), the per-term ranges
//! change one width each, and Edge Softness moves where the fade starts (even at 0 the fade is a fifth of the distance, so
//! an edge never turns hard).
//!
//! **What changes**: [`crate::recolor::shade`], the part of mask Recolor that keeps shading: the pixel's chroma
//! relative to the From colour's becomes relative to the To colour's, its hue offset from the From hue (a little)
//! carries over, and its lightness is kept (or, with Keep Lightness off, follows the To colour's, in proportion). The
//! change is mixed in by weight × Intensity.
//!
//! **The range view** ([`ColorSwaps::view`]): one entry's weight drawn instead of its change, what Option-hover shows.
//!
//! **The area** (issue #481, [`AreaK`]): an entry may be limited to an oval of the photo; both weights are then
//! multiplied by the radial mask's falloff at the pixel ([`crate::masks::radial_falloff`]), so the change, and the
//! range view, fade out at the oval's feathered edge. With no area an entry works on the whole photo.

use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020, oklab_to_2020};
use lightcraft_develop::{ColorSwap, DevelopSettings};

pub use crate::color_match::{
    AreaK, ColorMatch, FADE, FROM_COLOURED, HUE_WIDTH, LUM_WIDTH, MatchParams, PIXEL_COLOURED, SAT_WIDTH, VIEW_AMBER, VIEW_DIM, VIEW_GLOW,
    WEAK_CHROMA, WIDTH_SPREAD,
};
use crate::color_match::{MATCH_WORDS, out_to_long, position, range_view, smooth};
#[cfg(test)]
use crate::recolor::wrap;
use crate::recolor::{self, Reference, Style, srgb_to_oklab};

/// Words per entry in the GPU parameter block ([`SwapK::words`]).
pub const SWAP_WORDS: usize = MATCH_WORDS + 14;

/// A To colour with less chroma than the first value is neutral (white, grey); from the second it is not.
pub const NEUTRAL_CHROMA: [f32; 2] = [0.01, 0.03];

/// One entry resolved for the per-pixel stage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwapK {
    /// The shared OkLab colour matcher (From colour, half-widths, fade start).
    pub matcher: ColorMatch,
    /// The To colour in OkLab.
    pub target: [f32; 3],
    /// Intensity, 0..1.
    pub k: f32,
    /// The pixel keeps its own lightness.
    pub keep: bool,
    /// How neutral the To colour is, 0..1 ([`NEUTRAL_CHROMA`]): a weakly coloured edge pixel then takes the To colour's
    /// chroma along with its hue, instead of keeping its own under the residue hue of white.
    pub neutral: f32,
    /// The oval the entry is limited to (`None`: the whole photo).
    pub area: Option<AreaK>,
}

impl SwapK {
    /// The entry's numbers for the per-pixel stage; `None` without a From colour. A missing To colour is the glow
    /// colour of the range view and an Intensity of 0.
    pub fn new(e: &ColorSwap) -> Option<SwapK> {
        let e = e.sanitized();
        let from = e.from?;
        let matcher = ColorMatch::from_srgb(
            from,
            MatchParams {
                range: e.range,
                hue_range: e.hue_range,
                sat_range: e.sat_range,
                lum_range: e.lum_range,
                softness: e.softness,
                rule: e.rule,
            },
        );
        let target = srgb_to_oklab(e.to.unwrap_or(VIEW_AMBER));
        Some(SwapK {
            matcher,
            target,
            k: if e.to.is_some() { (e.intensity / 100.0) as f32 } else { 0.0 },
            keep: e.keep_lightness,
            neutral: 1.0 - smooth(NEUTRAL_CHROMA[0], NEUTRAL_CHROMA[1], lab_to_lch(target)[1]),
            area: None,
        })
    }

    /// The GPU parameter words: matcher ([`ColorMatch::words`]); the To colour; Intensity, Keep Lightness, how neutral the To colour is; whether there is an area, and the
    /// area: centre, cosine and sine, semi-axes, feather ([`AreaK`]).
    pub fn words(&self) -> [f32; SWAP_WORDS] {
        let [tl, ta, tb] = self.target;
        let mut w = [0.0; SWAP_WORDS];
        w[..MATCH_WORDS].copy_from_slice(&self.matcher.words());
        w[MATCH_WORDS..MATCH_WORDS + 6].copy_from_slice(&[tl, ta, tb, self.k, f32::from(u8::from(self.keep)), self.neutral]);
        if let Some(a) = &self.area {
            w[MATCH_WORDS + 6] = a.flag();
            w[MATCH_WORDS + 7..].copy_from_slice(&a.words());
        }
        w
    }

    /// How much a pixel of OkLCh `lch` belongs to this entry's range: `[full, hue]` (0..1, smooth), the weight of the
    /// whole change and the weight of a change of hue alone (never less than `full`). The hue alone is for the
    /// weakly coloured pixels between the From colour and something else (the grey-purple where a purple stripe
    /// meets an olive one): they take the new hue at their own chroma, so no thin line of the old hue is left
    /// along an edge ([`crate::recolor::membership`] does the same for a mask).
    pub fn membership(&self, lch: [f32; 3]) -> [f32; 2] {
        self.membership_at(lch, None)
    }

    /// [`Self::membership`] at the pixel `p` (long-edge units): both weights times the area's ([`AreaK::weight`]).
    pub fn membership_at(&self, lch: [f32; 3], p: Option<[f32; 2]>) -> [f32; 2] {
        let a = match (&self.area, p) {
            (Some(area), Some(p)) => area.weight(p),
            _ => 1.0,
        };
        if a <= 0.0 {
            return [0.0; 2];
        }
        let [full, hue] = self.matcher.membership(lch);
        [full * a, hue * a]
    }

    /// How much a pixel belongs to this entry's range at all ([`Self::membership`]'s `full`).
    pub fn weight(&self, lch: [f32; 3]) -> f32 {
        self.membership(lch)[0]
    }

    /// The pixel `lab` (OkLab) after this entry, its area ignored.
    pub fn apply(&self, lab: [f32; 3]) -> [f32; 3] {
        self.apply_at(lab, None)
    }

    /// The pixel `lab` (OkLab) at `p` (long-edge units; `None`: ignore the area) after this entry.
    pub fn apply_at(&self, lab: [f32; 3], p: Option<[f32; 2]>) -> [f32; 3] {
        if self.k <= 0.0 {
            return lab;
        }
        let lch = lab_to_lch(lab);
        let member = self.membership_at(lch, p);
        if member[1] <= 0.0 {
            return lab;
        }
        let (s, c) = self.matcher.h.sin_cos();
        let r = Reference { l: self.matcher.l, c: self.matcher.c, h: [c, s], spread: 0.0 };
        recolor::shade(lab, lch, self.target, &r, member, self.k, Style { keep_lightness: self.keep, neutral: self.neutral })
    }

    /// The range view of display-linear `d`: the photo dimmed and drained of colour where the entry does not reach,
    /// as it is where it does, with a glow in the To colour on the fade between, so the edge of the range reads as a line.
    pub fn view(&self, d: [f32; 3]) -> [f32; 3] {
        self.view_at(d, None)
    }

    /// [`Self::view`] of the pixel at `p` (long-edge units): dimmed outside the area too.
    pub fn view_at(&self, d: [f32; 3], p: Option<[f32; 2]>) -> [f32; 3] {
        let w = self.membership_at(lab_to_lch(oklab_from_2020(d)), p)[1];
        range_view(d, w, self.target)
    }
}

/// The entries of a render, in order, resolved once ([`crate::finish::FinishParams::swaps`]).
#[derive(Clone, Debug, Default)]
pub struct ColorSwaps {
    /// The entries that change the photo, up to [`lightcraft_develop::MAX_SWAPS`].
    pub entries: Vec<SwapK>,
    /// The entry whose range is drawn instead of its change; `entries` then holds the ones before it.
    pub view: Option<SwapK>,
    /// Output pixel → long-edge units of the oriented photo (the radial mask's coordinates), as an affine
    /// `[a, b, c, d, e, f]`: `x' = a·x + c·y + e`, `y' = b·x + d·y + f`. Set only when an entry has an area.
    pub out_to_long: Option<[f32; 6]>,
}

impl ColorSwaps {
    /// The entries of `s`, their areas ignored (a render places them with [`Self::placed`]).
    pub fn new(s: &DevelopSettings) -> ColorSwaps {
        Self::placed(s, &lightcraft_geom::Affine::IDENTITY, 0.0, 0.0)
    }

    /// The entries of `s` for a render through `out_to_norm` (output pixel → normalized oriented coordinates) of a
    /// photo of `ow × oh` (oriented, before crop). A photo of no size ignores the areas.
    pub fn placed(s: &DevelopSettings, out_to_norm: &lightcraft_geom::Affine, ow: f64, oh: f64) -> ColorSwaps {
        let mut out = ColorSwaps::default();
        if !s.section_enabled(lightcraft_develop::color_swap::SECTION) || is_bw(s) {
            return out;
        }
        let sized = ow > 0.0 && oh > 0.0 && ow.is_finite() && oh.is_finite();
        let resolve = |e: &ColorSwap| SwapK::new(e).map(|k| SwapK { area: e.area.filter(|_| sized).map(|a| AreaK::new(&a, ow, oh)), ..k });
        for e in s.color_swaps.iter().take(lightcraft_develop::MAX_SWAPS) {
            if e.view {
                out.view = resolve(e);
                break;
            }
            if e.is_active()
                && let Some(k) = resolve(e)
            {
                out.entries.push(k);
            }
        }
        if out.entries.iter().chain(&out.view).any(|k| k.area.is_some()) {
            out.out_to_long = out_to_long(out_to_norm, ow, oh);
        }
        out
    }

    /// The long-edge position of output pixel `(x, y)` (its centre), for the entries' areas; `None` when no entry
    /// has one.
    #[inline]
    pub fn position(&self, x: usize, y: usize) -> Option<[f32; 2]> {
        position(self.out_to_long, x, y)
    }

    /// Whether the stage changes nothing.
    pub fn is_identity(&self) -> bool {
        self.entries.is_empty() && self.view.is_none()
    }

    /// The display-linear Rec.2020 colour `d` after the stage, the areas ignored.
    #[inline]
    pub fn apply(&self, d: [f32; 3]) -> [f32; 3] {
        self.apply_at(d, None)
    }

    /// The display-linear Rec.2020 colour `d` of the pixel at `p` ([`Self::position`]) after the stage (exactly `d`
    /// when [`Self::is_identity`]).
    #[inline]
    pub fn apply_at(&self, d: [f32; 3], p: Option<[f32; 2]>) -> [f32; 3] {
        if self.is_identity() {
            return d;
        }
        let lab0 = oklab_from_2020(d);
        let mut lab = lab0;
        for e in &self.entries {
            lab = e.apply_at(lab, p);
        }
        // (a pixel no entry reaches keeps its own value, exactly, not the round trip through OkLab)
        let d = if lab == lab0 { d } else { oklab_to_2020(lab) };
        match &self.view {
            Some(v) => v.view_at(d, p),
            None => d,
        }
    }
}

#[cfg(test)]
mod tests;

/// Whether `s` renders in black and white (the pipeline's own `is_bw` went with the official update of 2026-12-01).
pub(crate) fn is_bw(s: &DevelopSettings) -> bool {
    s.treatment == lightcraft_develop::Treatment::Bw || s.profile.id == "lc.mono" || s.profile.id.starts_with("lc.bw.")
}
