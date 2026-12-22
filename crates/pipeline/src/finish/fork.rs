//! The fork's own per-pixel code, kept out of official's `finish.rs`: its vignette, the masks' Recolor and grading, and the
//! process V3 tone sliders.

use super::{FinishParams, MASK_SUMS, MASK_TERMS, PAINT_LEVEL, SRGB_LUT_N, Vig, encode_srgb, mask_terms, refine_saturation, smooth, split_headroom};
use crate::Prepared;
use lightcraft_color::luminance_2020;
use lightcraft_color::spline::Lut1;
use lightcraft_color::transfer::linear_to_srgb;
use lightcraft_develop::{LocalAdjustments, VignetteStyle};

/// Process V3 vignette: the darkening reaches `VIG_V3_DARK_STOPS * |amount|^VIG_V3_DARK_CURVE` stops at full strength
/// of the falloff `t` (about -2.75 stops in the corner at Amount -100, -1.2 at -50, -0.4 at -20). V1 / V2 multiply
/// by `1 + amount * t`, which is black at -100 and only -1 stop at -50. The WGSL kernel repeats the constants.
pub const VIG_V3_DARK_STOPS: f32 = 2.75;

pub const VIG_V3_DARK_CURVE: f32 = 1.2;

/// Process V3 lightening: the share of the way to white at Amount +100 and full falloff (V1 / V2: 0.85, which
/// takes a mid grey corner up 2.3 stops; this gives about 1.5).
pub const VIG_V3_LIGHT: f32 = 0.40;

/// The multiplier of a negative vignette `amount` (-1..0) at falloff `t` (0..1), process V3.
#[inline]
pub fn vignette_dark_factor(amount: f32, t: f32) -> f32 {
    (-VIG_V3_DARK_STOPS * (-amount).powf(VIG_V3_DARK_CURVE) * t).exp2()
}

/// `d` (display linear) with the vignette `v` at falloff `t` (above 0) applied; `hdr`: values above SDR white are kept.
pub(super) fn vignette_pixel(v: &Vig, t: f32, d: [f32; 3], hdr: bool) -> [f32; 3] {
    let lum = luminance_2020(d).clamp(0.0, 1.0);
    let flat_paint = v.paint_flat && v.style == VignetteStyle::PaintOverlay;
    if v.amount < 0.0 {
        // darkening picks `c * scale + base`; the flat paint settles on its own level instead of scaling towards zero
        // (by the fork's response to Amount, as the other styles)
        let mut f = if v.v3 { vignette_dark_factor(v.amount, t) } else { 1.0 + v.amount * t };
        let (scale, base) = if flat_paint {
            (f, PAINT_LEVEL * (1.0 - f))
        } else {
            if v.style == VignetteStyle::HighlightPriority {
                f += (1.0 - f) * v.highlights * smooth(0.4, 1.0, lum);
            }
            (f, 0.0)
        };
        return d.map(|c| {
            // with the headroom kept, the part up to SDR white darkens and the excess above it stays
            let (part, excess) = split_headroom(c, v.keep_headroom);
            part * scale + base + excess
        });
    }
    let k = if v.v3 { VIG_V3_LIGHT } else { 0.85 };
    if flat_paint {
        // never pulls a pixel down, so anything brighter than the paint (HDR highlights included) is left alone
        return d.map(|c| c + (1.0 - PAINT_LEVEL - c).max(0.0) * v.amount * t * k);
    }
    if hdr {
        // lighten towards SDR white; never pull HDR highlights down to it
        d.map(|c| c + (1.0 - c).max(0.0) * v.amount * t * k)
    } else {
        d.map(|c| c + (1.0 - c) * v.amount * t * k)
    }
}

/// `v`, or 0 when it is NaN or infinite.
#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Where a mask's Recolor terms ([`crate::recolor::terms`]) start in its term block.
pub const MASK_RECOLOR: usize = 24;

/// Where a mask's colour grading terms start in its term block: on (0/1), 4 × (a, b, lum), blending, balance.
pub const MASK_GRADING: usize = MASK_RECOLOR + crate::recolor::TERMS;

/// Number of per-mask colour grading terms.
pub const MASK_GRADING_TERMS: usize = 15;

/// Fork (`fork/slider-strength.md`): whether `process` takes upstream's V13 easing of the global Shadows, a negative
/// Texture and the Global grading wheel ([`tone_slider`], [`texture_slider`], `colorops::global_wheel`). Only
/// upstream's own V13 and V14 do, so a photo made there renders as it did; the fork's processes (V15 on) keep the
/// fork's full slider strength, which upstream's easing would weaken (techneissa, 2026-12-01).
pub fn upstream_slider_easing(process: lightcraft_develop::Process) -> bool {
    use lightcraft_develop::Process;
    (Process::V13..Process::V15).contains(&process)
}

/// A pixel of the output space encoded, then the encoded-space point curves with Refine Saturation.
#[inline]
pub(super) fn encode_pixel(fp: &FinishParams, curves: Option<&[Lut1; 3]>, srgb: &[f32; SRGB_LUT_N + 1], r: [f32; 3], exact: bool) -> [f32; 3] {
    let hdr = fp.peak > 1.0;
    let mut e = if hdr {
        // HDR: the (unbounded) sRGB curve, so values above SDR white encode above 1
        r.map(|v| {
            if v > 1.0 {
                linear_to_srgb(v)
            } else if exact {
                linear_to_srgb(v.max(0.0))
            } else {
                encode_srgb(srgb, v)
            }
        })
    } else if exact {
        r.map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))
    } else {
        r.map(|v| encode_srgb(srgb, v))
    };
    if let Some(l) = curves {
        let e0 = e;
        e = if hdr {
            // above SDR white the curves continue with slope 1 from their end point
            std::array::from_fn(|k| if e[k] > 1.0 { l[k].eval(1.0) + (e[k] - 1.0) } else { l[k].eval(e[k]) })
        } else {
            [l[0].eval(e[0]), l[1].eval(e[1]), l[2].eval(e[2])]
        };
        if fp.refine_sat < 1.0 {
            e = refine_saturation(e0, e, fp.refine_sat);
        }
    }
    e
}

/// A mask's effect terms with its Amount (`amount`: 1 = 100 %) applied: the Amount scales the terms
/// and the tint's strength, never the mask's alpha. A mask with no Amount (0 or less) has no effect
/// and no tint: all zeros, so it adds nothing and cannot take the tint of the mask before it.
pub fn effect_terms(j: &LocalAdjustments, amount: f32) -> [f32; MASK_TERMS] {
    if amount <= 0.0 {
        return [0.0; MASK_TERMS];
    }
    let mut t = mask_terms(j);
    t.iter_mut().take(MASK_SUMS).for_each(|v| *v *= amount);
    t[MASK_SUMS + 3] *= amount;
    if t[MASK_GRADING] > 0.0 {
        t[MASK_GRADING + 1..MASK_GRADING + 13].iter_mut().for_each(|v| *v *= amount);
    }
    t
}

/// [`effect_terms`] with the mask's Recolor, from its area's reference `r` ([`crate::Plan::recolor`]).
pub fn effect_terms_with(j: &LocalAdjustments, amount: f32, r: Option<&crate::recolor::Reference>) -> [f32; MASK_TERMS] {
    let mut t = effect_terms(j, amount);
    if let Some(tail) = t.get_mut(MASK_RECOLOR..MASK_GRADING) {
        tail.copy_from_slice(&crate::recolor::terms(j, amount, r));
    }
    t
}

/// Each mask's effect terms with its Amount applied (`None`: the mask has no effect: its Amount is
/// 0 or less). The Amount scales the terms and the tint's strength, never the alpha.
pub(crate) fn scaled_terms(p: &Prepared) -> Vec<Option<[f32; MASK_TERMS]>> {
    p.masks
        .iter()
        .map(|m| {
            if m.amount <= 0.0 || m.alpha.is_zero() {
                return None;
            }
            let r = p.recolor.iter().find(|(id, _)| *id == m.id).map(|(_, r)| r);
            Some(effect_terms_with(&m.adjust, m.amount, r))
        })
        .collect()
}

/// The masks' Recolor at pixel `(x, y)` on display-linear `d`, in mask order (unchanged, exactly, where none is on).
pub(super) fn recolor_pixel(
    p: &Prepared,
    terms: &[Option<[f32; MASK_TERMS]>],
    active: &[usize],
    x: usize,
    y: usize,
    d: [f32; 3],
    over: Option<(usize, f32)>,
) -> [f32; 3] {
    let mut lab = None;
    for &k in active {
        let (Some(mask), Some(Some(t))) = (p.masks.get(k), terms.get(k)) else { continue };
        let Some(rc) = t.get(MASK_RECOLOR..MASK_GRADING) else { continue };
        let alpha = match over {
            Some((o, v)) if o == k => v,
            _ => mask.alpha.at(x, y),
        };
        if rc.first().is_some_and(|k| *k > 0.0) && alpha > 0.0 {
            let l = lab.unwrap_or_else(|| lightcraft_color::perceptual::oklab_from_2020(d));
            lab = Some(crate::recolor::apply_terms(l, rc, alpha));
        }
    }
    lab.map_or(d, lightcraft_color::perceptual::oklab_to_2020)
}

/// The masks' local colour grading at pixel `(x, y)` on display-linear `d`, in mask order (unchanged, exactly,
/// where none is on), reusing `craft_develop::colorops` through [`crate::colorops::apply_grading`].
pub(super) fn grade_pixel(
    p: &Prepared,
    terms: &[Option<[f32; MASK_TERMS]>],
    active: &[usize],
    x: usize,
    y: usize,
    mut d: [f32; 3],
    over: Option<(usize, f32)>,
) -> [f32; 3] {
    use crate::colorops::WheelK;
    for &k in active {
        let (Some(mask), Some(Some(t))) = (p.masks.get(k), terms.get(k)) else { continue };
        let Some(gr) = t.get(MASK_GRADING..MASK_TERMS) else { continue };
        if gr.first().copied().unwrap_or(0.0) <= 0.0 {
            continue;
        }
        let alpha = match over {
            Some((o, v)) if o == k => v,
            _ => mask.alpha.at(x, y),
        };
        if alpha <= 0.0 {
            continue;
        }
        let wheel = |i: usize| WheelK { a: gr[1 + 3 * i], b: gr[2 + 3 * i], lum: gr[3 + 3 * i] };
        let wheels = [wheel(0), wheel(1), wheel(2), wheel(3)];
        d = crate::colorops::apply_grading(d, wheels, gr[13], gr[14], alpha);
    }
    d
}

/// The local temperature and tint (`l_temp`, `l_tint`: the masks' terms) on scene-linear `color`, luminance kept. The GPU kernel
/// (`finish.wgsl`) carries the same constants; Relight's water colour is built from it (fork, issue #333).
pub(crate) fn local_temp_tint(color: [f32; 3], l_temp: f32, l_tint: f32) -> [f32; 3] {
    let luminance_before = luminance_2020(color);
    let tilted = [color[0] * (1.0 + 0.3 * l_temp), color[1] * (1.0 - 0.22 * l_tint), color[2] * (1.0 - 0.3 * l_temp).max(0.0)];
    let luminance_after = luminance_2020(tilted).max(1e-9);
    tilted.map(|value| value * luminance_before / luminance_after)
}

/// Change of log2 luminance from Shadows / Highlights (each -1..1) for a pixel whose edge-aware
/// base is `base` (log2 of luminance over mid grey). `v3` selects the process V3 weights; V1 and V2
/// keep theirs. The GPU shader (`finish.wgsl`) carries the same constants.
pub(crate) fn shadows_highlights_delta(shadows: f32, highlights: f32, base: f32, v3: bool) -> f32 {
    if v3 {
        // Shadows reach from the deepest tones into the lower midtones (about 0.9 EV at 0.05 linear,
        // 0.5 EV at 0.1, a little at mid grey) and stop before the highlights; Highlights mirror that
        // from the upper midtones. Both slopes stay well under 1, so tones never cross.
        let shadow_weight = 1.0 - smooth(-5.0, 1.5, base);
        let highlight_weight = smooth(-1.4, 2.8, base);
        let mut lift = highlights * 1.7 * highlight_weight;
        if lift > 0.0 {
            // a positive lift rolls off towards white instead of clipping the sky: past `KNEE` the
            // lifted base follows a tanh shoulder that never passes `WHITE` (0.98 linear), and a
            // tone is never made darker than it was
            const KNEE: f32 = 1.0;
            const WHITE: f32 = 2.45;
            let lifted = base + lift;
            if lifted > KNEE {
                let shoulder = KNEE + (WHITE - KNEE) * ((lifted - KNEE) / (WHITE - KNEE)).tanh();
                lift = (shoulder - base).max(0.0);
            }
        }
        return shadows * 1.7 * shadow_weight + lift;
    }
    let shadow_weight = 1.0 - smooth(-4.8, 0.3, base);
    let highlight_weight = smooth(-1.0, 2.8, base);
    shadows * 1.7 * shadow_weight * shadow_weight.sqrt() + highlights * 1.7 * highlight_weight
}

/// Process V3+ mask local Whites and Blacks on display-linear Rec.2020 `d` (`whites`, `blacks` are
/// the alpha-weighted mask sums: ±1 at ±100 and Amount 100%, up to ±2 at Amount 200%).
///
/// Matches global `SliderModel::Unified` (`craft_develop::tone::Sliders`) after the tone map so
/// camera-look highlight rolloff never squashes local Whites and local Blacks can deepen darks to
/// pure black or lift pure black cleanly without amplifying shadow chroma. Smooth and continuous
/// across 0 (so feathered mask edges have no seam), and an exact identity when both are 0.
/// The GPU shader (`finish.wgsl`) carries the same constants.
pub(crate) fn local_whites_blacks(mut d: [f32; 3], whites: f32, blacks: f32, peak: f32) -> [f32; 3] {
    let w = finite_or_zero(whites).clamp(-2.0, 2.0);
    let b = finite_or_zero(blacks).clamp(-2.0, 2.0);
    let peak = if peak.is_finite() { peak.max(1.0) } else { 1.0 };
    if w != 0.0 {
        let y = luminance_2020(d);
        // smooth(-3.0, 0.0, log2(y)) is 0 for y <= 2^-3 = 0.125
        if y > 0.125 {
            let w_ev = if w >= 0.0 { 0.75 * w } else { 0.70 * w };
            let mut o = y * (w_ev * smooth(-3.0, 0.0, y.log2())).exp2();
            if w > 0.0 {
                if peak > 1.0 {
                    let knee = 0.95f32.max(y);
                    if o > knee && knee < peak {
                        let r = peak - knee;
                        o = knee + r * (1.0 - (-(o - knee) / r).exp());
                    }
                } else {
                    let knee = 0.96f32.max(y);
                    if o > knee && knee < 1.0 {
                        let h = 1.0 - knee;
                        let s = (o - knee).min(2.0 * h);
                        o = knee + s - s * s / (4.0 * h);
                    }
                }
            }
            o = o.clamp(0.0, peak);
            let scale = o / y;
            d = d.map(|v| v * scale);
            let mx = d[0].max(d[1]).max(d[2]);
            if mx > peak {
                let t = ((mx - peak) / (mx - o).max(1e-6)).clamp(0.0, 1.0);
                d = d.map(|v| v + (o - v) * t);
            }
        }
    }
    if b < -1e-6 {
        let y = luminance_2020(d);
        if y > 1e-9 && y < 1.0 {
            let k = (-b) * 0.75 * 0.035;
            // Scale the knee radius with |b| up to 1 so the toe approaches identity continuously as b -> 0-.
            let e = (0.004 * (-b).min(1.0)).max(1e-7);
            let soft = |v: f32| ((v - k) + ((v - k) * (v - k) + e * e).sqrt()) * 0.5;
            let s0 = soft(0.0);
            let denom = (soft(1.0) - s0).max(1e-6);
            let o = ((soft(y) - s0) / denom).clamp(0.0, 1.0);
            let scale = o / y;
            d = d.map(|v| v * scale);
        }
    } else if b > 0.0 {
        let k = (b * 0.03).min(0.5);
        d = d.map(|v| v + k * (1.0 - v.clamp(0.0, 1.0)));
    }
    d
}

#[cfg(test)]
mod tests;
