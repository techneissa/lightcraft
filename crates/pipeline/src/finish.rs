//! The per-pixel stage: everything after the spatial planes are ready, in one parallel pass.

use lightcraft_color::luminance_2020;
use lightcraft_color::spline::{Lut1, MonotoneCurve};
use lightcraft_color::transfer::linear_to_srgb;
use lightcraft_develop::{DevelopSettings, LocalAdjustments, Process, ToneCurve, VignetteStyle};
use lightcraft_geom::Point;
use lightcraft_raster::Rgba8;

use crate::colorops::ColorOps;
use crate::geometry::Frame;
use crate::local::log_lum;
use crate::output::{DeepImage, DeepSamples, OutputDepth, OutputSpace, OutputTrc};
use crate::tone::{SliderModel, ToneMap};
use crate::{Prepared, SourceInfo, for_rows};

// Fork (`fork/slider-strength.md`): the sharpening helpers are the fork's process V3 ones (`sharpen_mask_weight(…, v3)`,
// `sharpen_gain(radius)`, `sharpen_mix`), ported into craft-develop; upstream's #757 ones are not taken.
pub use craft_develop::finish::{
    GAMUT_WARN, GRAIN_HASH, SHARPEN_GAIN_V3, SHARPEN_MIX_HI, SHARPEN_MIX_LO, ValueGrain, gamut_map, gamut_map_to, grain_noise, refine_saturation,
    sharpen_gain, sharpen_mask_weight, sharpen_mix,
};

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Parametric region curve (encoded domain) composed with the master point curve.
pub(crate) fn curve_luts(c: &ToneCurve) -> Option<[Lut1; 3]> {
    let parametric = c.highlights != 0.0 || c.lights != 0.0 || c.darks != 0.0 || c.shadows != 0.0;
    let master = !ToneCurve::point_curve_is_identity(&c.master);
    let chans = [&c.red, &c.green, &c.blue].map(|p| !ToneCurve::point_curve_is_identity(p));
    if !parametric && !master && !chans.iter().any(|b| *b) {
        return None;
    }
    const N: usize = 1024;
    let mut base = crate::curve::ParametricCurve::new(c).to_lut();
    let to_pts = |p: &[Point]| p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>();
    if master {
        base = MonotoneCurve::new(&to_pts(&c.master)).to_lut(N).compose_len(&base, N);
    }
    let per = [&c.red, &c.green, &c.blue];
    Some(std::array::from_fn(|i| {
        if chans.get(i).copied().unwrap_or(false) {
            let pts = per.get(i).map(|&p| to_pts(p)).unwrap_or_default();
            MonotoneCurve::new(&pts).to_lut(N).compose_len(&base, N)
        } else {
            base.clone()
        }
    }))
}

/// Vignette (post-crop) parameters.
#[derive(Clone, Copy, Debug)]
pub struct Vig {
    pub amount: f32,
    pub start: f32,
    pub width: f32,
    pub aspect_mix: f32,
    pub power: f32,
    pub highlights: f32,
    pub style: VignetteStyle,
    /// Process V3: the response is in stops ([`vignette_dark_factor`]) instead of a straight multiplier.
    pub v3: bool,
}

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

/// A vignette's falloff over the summed per-axis terms, with the band edges raised to the power once.
#[derive(Clone, Copy, Debug)]
struct VigFalloff {
    power: f32,
    kx: f32,
    ky: f32,
    start: f32,
    end: f32,
    s0: f32,
    s1: f32,
}

impl VigFalloff {
    fn new(v: &Vig, aspect: f32) -> Self {
        let sx = 1.0 + (aspect - 1.0) * v.aspect_mix;
        let sy = 1.0 + (1.0 / aspect - 1.0) * v.aspect_mix;
        let m = sx.max(sy);
        let end = v.start + v.width;
        Self { power: v.power, kx: sx.max(1.0) / m, ky: sy.max(1.0) / m, start: v.start, end, s0: term(v.start, v.power), s1: term(end, v.power) }
    }

    /// One axis's share of the distance for a normalised coordinate `c` in -1..1 (`horizontal` picks the axis).
    fn axis(&self, c: f32, horizontal: bool) -> f32 {
        term((c * if horizontal { self.kx } else { self.ky }).abs(), self.power)
    }

    /// The vignette strength 0..1 from the summed axis terms.
    fn falloff(&self, s: f32) -> f32 {
        if s <= self.s0 {
            0.0
        } else if s >= self.s1 {
            1.0
        } else {
            let dist = if self.power == 2.0 { s.sqrt() } else { s.powf(1.0 / self.power) };
            smooth(self.start, self.end, dist)
        }
    }
}

/// `d` (display linear) with the vignette `v` at falloff `t` (above 0) applied; `hdr`: values above SDR white are kept.
fn vignette_pixel(v: &Vig, t: f32, d: [f32; 3], hdr: bool) -> [f32; 3] {
    let lum = luminance_2020(d).clamp(0.0, 1.0);
    let k = if v.v3 { VIG_V3_LIGHT } else { 0.85 };
    if v.amount < 0.0 {
        let mut f = if v.v3 { vignette_dark_factor(v.amount, t) } else { 1.0 + v.amount * t };
        if v.style == VignetteStyle::HighlightPriority {
            f += (1.0 - f) * v.highlights * smooth(0.4, 1.0, lum);
        }
        if v.style == VignetteStyle::PaintOverlay && !v.v3 { d.map(|c| c * (1.0 - (-v.amount) * t) + 0.0) } else { d.map(|c| c * f) }
    } else if hdr {
        // lighten towards SDR white; never pull HDR highlights down to it
        d.map(|c| c + (1.0 - c).max(0.0) * v.amount * t * k)
    } else {
        d.map(|c| c + (1.0 - c) * v.amount * t * k)
    }
}

/// `a` raised to the vignette power, for `a >= 0`.
#[inline]
fn term(a: f32, p: f32) -> f32 {
    if p == 2.0 { a * a } else { a.powf(p) }
}

fn vignette(s: &DevelopSettings) -> Option<Vig> {
    let v = &s.vignette;
    (v.amount != 0.0).then(|| {
        let r = (v.roundness / 100.0) as f32;
        Vig {
            amount: (v.amount / 100.0) as f32,
            start: 0.15 + (v.midpoint / 100.0) as f32 * 0.95,
            width: 0.05 + (v.feather / 100.0) as f32 * 1.1,
            aspect_mix: ((r + 1.0) / 2.0).clamp(0.0, 1.0),
            power: if r >= 0.0 { 2.0 } else { 2.0 + (-r) * 6.0 },
            highlights: (v.highlights / 100.0) as f32,
            style: v.style,
            v3: s.process >= Process::V3.version(),
        }
    })
}

/// `v`, or 0 when it is NaN or infinite.
#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// A render's film grain. The model follows the photo's process: changing it would change how
/// existing photos look, so the crystal grain came with process V4.
#[derive(Clone, Debug)]
pub enum GrainModel {
    /// V1 to V3: value noise.
    Value(ValueGrain),
    /// V4 and later: crystal layers ([`crate::crystal`]).
    Crystal(crate::crystal::CrystalGrain),
}

impl GrainModel {
    /// The grain `s` renders with at `px_per_long` output pixels per long edge (`None`: none);
    /// `draft`: for a drag ([`crate::crystal::CrystalGrain::draft`]).
    pub fn new(s: &DevelopSettings, px_per_long: f64, draft: bool) -> Option<GrainModel> {
        let g = &s.grain;
        match s.process.process() {
            Process::V1 | Process::V2 | Process::V3 | Process::V4 | Process::V5 | Process::V6 => (g.amount > 0.0).then(|| {
                let cell = (0.0006 + (g.size / 100.0) as f32 * 0.0024) * px_per_long as f32;
                GrainModel::Value(ValueGrain {
                    amt: (g.amount / 100.0) as f32 * 0.13,
                    cell: cell.max(0.6),
                    rough: (g.roughness / 100.0) as f32,
                    seed: g.seed,
                })
            }),
            Process::V7 | Process::V8 | Process::V10 | Process::V13 | Process::V14 | Process::V15 | Process::V16 | Process::V17 | Process::V18
                if draft =>
            {
                crate::crystal::CrystalGrain::draft(g, px_per_long).map(GrainModel::Crystal)
            }
            Process::V7 | Process::V8 | Process::V10 | Process::V13 | Process::V14 | Process::V15 | Process::V16 | Process::V17 | Process::V18 => {
                crate::crystal::CrystalGrain::new(g, px_per_long).map(GrainModel::Crystal)
            }
        }
    }
}

/// The crystal grain of output row `y` (`w` pixels) when its pixels are axis-aligned; empty
/// otherwise (and without crystal grain): the pixels then take it one by one.
fn crystal_row(fp: &FinishParams, y: usize, w: usize) -> Vec<f32> {
    let Some(GrainModel::Crystal(g)) = &fp.grain else { return Vec::new() };
    let long = fp.ow.max(fp.oh);
    let (a, b) = (fp.out_to_norm.apply(Point::new(0.5, y as f64 + 0.5)), fp.out_to_norm.apply(Point::new(1.5, y as f64 + 0.5)));
    let (gx, gy) = (a.x * fp.ow / long, a.y * fp.oh / long);
    let (dx, dy) = ((b.x - a.x) * fp.ow / long, (b.y - a.y) * fp.oh / long);
    let mut out = vec![0.0; w];
    if !g.row(gx, gy, dx, dy, &mut out) {
        out.clear();
    }
    out
}

/// Where a mask's Recolor terms ([`crate::recolor::terms`]) start in its term block.
pub const MASK_RECOLOR: usize = 24;

/// Where a mask's colour grading terms start in its term block: on (0/1), 4 × (a, b, lum), blending, balance.
pub const MASK_GRADING: usize = MASK_RECOLOR + crate::recolor::TERMS;

/// Number of per-mask colour grading terms.
pub const MASK_GRADING_TERMS: usize = 15;

/// Film grain on display-encoded colour `e` at output pixel `(x, y)`, the model of the photo's
/// process ([`GrainModel`]). `crystal_row`: that row's crystal grain ([`crystal_row`]; empty: the
/// pixel takes it alone).
#[inline]
fn add_grain(fp: &FinishParams, crystal_row: &[f32], x: usize, y: usize, mut e: [f32; 3], hdr: bool) -> [f32; 3] {
    let (out_to_norm, long) = (fp.out_to_norm, fp.ow.max(fp.oh));
    match &fp.grain {
        Some(GrainModel::Value(g)) => {
            // V1/V2 (frozen): exactly the arithmetic those processes always had
            let n = out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let (gx, gy) = ((n.x * fp.ow) as f32 / long as f32, (n.y * fp.oh) as f32 / long as f32);
            let sc = fp.px_per_long as f32 / g.cell;
            let mut v = grain_noise(gx * sc, gy * sc, g.seed);
            v = v * (1.0 - g.rough * 0.5) + grain_noise(gx * sc * 2.3, gy * sc * 2.3, g.seed ^ 0x55) * g.rough * 0.7;
            let mut lum = 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
            if hdr {
                lum = lum.clamp(0.0, 1.0);
            }
            let k = g.amt * v * (0.35 + 2.6 * lum * (1.0 - lum));
            if k.is_finite() {
                e = e.map(|v| v + k);
            }
        }
        Some(GrainModel::Crystal(g)) => match crystal_row.get(x) {
            Some(&f) => e = g.apply_field(e, f),
            None => {
                let n = out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                e = g.apply(e, (n.x * fp.ow / long) as f32, (n.y * fp.oh / long) as f32);
            }
        },
        None => {}
    }
    e
}

/// Number of per-mask terms in [`mask_terms`].
pub const MASK_TERMS: usize = MASK_GRADING + MASK_GRADING_TERMS;

/// Number of alpha-weighted terms at the start of [`mask_terms`].
pub const MASK_SUMS: usize = 20;

/// A mask's local adjustments as the per-pixel stage uses them (alpha-weighted sums), in order:
/// exposure, temp, tint, contrast, highlights, shadows, whites, blacks, texture, clarity, dehaze,
/// saturation, hue, sharpness, noise, moiré, defringe, the light added on top (red, green, blue; fork, issue #317), then the
/// colour overlay: on (0/1), cos and
/// sin of its OkLCh hue, and its strength, then the Recolor ([`MASK_RECOLOR`]; off here: its terms need the area's
/// reference, [`effect_terms_with`]), then colour grading ([`MASK_GRADING`]).
pub fn mask_terms(j: &LocalAdjustments) -> [f32; MASK_TERMS] {
    let (on, cos, sin, amt) = if j.color_sat > 0.0 {
        let hue = crate::colorops::oklch_hue_of_srgb_hue(j.color_hue);
        (1.0, hue.cos(), hue.sin(), (j.color_sat / 100.0) as f32)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    let mut t = [0.0; MASK_TERMS];
    t[..24].copy_from_slice(&[
        j.exposure as f32,
        (j.temp / 100.0) as f32,
        (j.tint / 100.0) as f32,
        (j.contrast / 100.0) as f32,
        (j.highlights / 100.0) as f32,
        (j.shadows / 100.0) as f32,
        (j.whites / 100.0) as f32,
        (j.blacks / 100.0) as f32,
        (j.texture / 100.0) as f32,
        (j.clarity / 100.0) as f32,
        (j.dehaze / 100.0) as f32,
        (j.saturation / 100.0) as f32,
        (j.hue / 100.0) as f32 * 0.6,
        (j.sharpness / 100.0) as f32,
        (j.noise / 100.0) as f32,
        (j.moire / 100.0) as f32,
        (j.defringe / 100.0) as f32,
        j.fork_added[0] as f32,
        j.fork_added[1] as f32,
        j.fork_added[2] as f32,
        on,
        cos,
        sin,
        amt,
    ]);
    if !j.grading_off
        && let Some((wheels, blending, balance)) = crate::colorops::grading_params(&j.grading)
    {
        t[MASK_GRADING] = 1.0;
        for (k, w) in wheels.iter().enumerate() {
            let base = MASK_GRADING + 1 + 3 * k;
            t[base] = w.a;
            t[base + 1] = w.b;
            t[base + 2] = w.lum;
        }
        t[MASK_GRADING + 13] = blending;
        t[MASK_GRADING + 14] = balance;
    }
    t
}

/// Everything the per-pixel stage computes once per render: the CPU loop below and the GPU kernel
/// (`lightcraft-gpu`) both read their parameters from here, so the two cannot drift apart.
pub struct FinishParams {
    /// A LUT profile and its amount (0..2), applied to the display-encoded colour.
    pub lut: Option<(std::sync::Arc<crate::lut::Lut3d>, f32)>,
    pub tone: ToneMap,
    /// Process V4's calibrated Contrast and Blacks on the camera-look path, applied after
    /// the tone map (`None`: another process or path, or both at 0; see [`crate::light_v3`]).
    pub light: Option<crate::light_v3::LightOps>,
    /// Apple ProRAW's tone in Lightroom's chain for process V17 ([`crate::proraw`]). When present,
    /// CPU and GPU use its tables in place of the normal tone map.
    pub proraw: Option<crate::proraw::ProRawMap>,
    /// Highlights / Shadows as Lightroom applies them there, after the tone map; the base plane is
    /// then the neighbourhood blur ([`crate::proraw::LR_CONTEXT_SIGMA`]) and `hl` / `sh` are 0.
    pub lr_hs: Option<crate::proraw::LrHs>,
    pub ops: ColorOps,
    /// Recolor (fork, issue #460): the colours replaced by others, after the masks' Recolor.
    pub swaps: crate::color_swap::ColorSwaps,
    /// Keep Color (fork, issue #492): keeps picked colours and turns everything else black and white.
    pub keep_color: crate::keep_color::KeepColorStage,
    /// Calibration: primaries matrix (row-major, linear Rec.2020) and shadows tint (−1..1).
    pub calib: Option<[[f32; 3]; 3]>,
    pub shadow_tint: f32,
    /// Tone curves (parametric ∘ point, per channel) on encoded values, 1024 entries each.
    pub curves: Option<[Lut1; 3]>,
    /// Process V18's Whites and tone curves (they replace `curves`, which stays `None` from V18 on).
    pub curve_stage: Option<crate::curve_stage::CurveStage>,
    /// A curve-input sample ([`crate::curve_input`]) under V18 is taken where the curve stage reads: right after it, as
    /// sRGB-encoded linear ProPhoto, before the colour tools and the output.
    pub sample_at_curve_stage: bool,
    /// Refine Saturation as 0..1 (1 = the curves' own saturation).
    pub refine_sat: f32,
    pub vig: Option<Vig>,
    /// Linear Rec.2020 → linear output RGB, the output's luminance weights (gamut mapping) and its
    /// encoding curve (see [`crate::output`]).
    pub to_out: [[f32; 3]; 3],
    pub out_luma: [f32; 3],
    pub out_trc: OutputTrc,
    /// Soft proofing (the GPU kernel reads the same parameters).
    pub proof: Option<crate::output::ProofParams>,
    pub hl: f32,
    pub sh: f32,
    /// Process V3 or later: the wider Shadows / Highlights weights ([`shadows_highlights_delta`]).
    pub tone_v3: bool,
    pub clar: f32,
    pub tex: f32,
    pub dehaze: f32,
    pub sharpen: f32,
    pub sharpen_mask: f32,
    /// Sharpening Detail as 0..1 (process V3: how much of the finest, noise-sized detail is sharpened, see [`sharpen_mix`]).
    pub sharpen_detail: f32,
    /// Process V3: the sharpening gain for the Radius slider ([`sharpen_gain`]).
    pub sharpen_gain: f32,
    /// Airlight after and before exposure, exposure gain and EV (see [`crate::Prepared`]).
    pub air: f32,
    pub air_pre: f32,
    pub gain: f32,
    pub ev: f32,
    /// Film grain: the model of the photo's process ([`GrainModel`]).
    pub grain: Option<GrainModel>,
    /// Output px → normalized oriented coordinates.
    pub out_to_norm: lightcraft_geom::Affine,
    pub ow: f64,
    pub oh: f64,
    pub w: usize,
    pub h: usize,
    pub px_per_long: f64,
    /// The window's offset and the whole output's size (pixels): `(0, 0, w, h)` unless windowed.
    pub view: [f32; 4],
    /// Peak linear output relative to SDR white: 1 for SDR renders; `2^max_ev` for an HDR render
    /// ([`OutputDepth::F32Hdr`] with HDR on), which keeps values above 1 instead of clipping them.
    pub peak: f32,
}

pub struct FinishParamsInput<'a> {
    pub settings: &'a DevelopSettings,
    pub frame: &'a Frame,
    pub info: &'a SourceInfo,
    pub image_size: (usize, usize),
    pub px_per_long: f64,
    pub air_pre: f32,
    pub space: OutputSpace,
    /// A draft render (a drag, [`crate::Quality::Draft`]): see [`GrainModel::new`].
    pub draft: bool,
}

impl FinishParams {
    /// Parameters for a `w × h` render into `space`; `ev`/`air_pre` as in [`crate::Prepared`].
    pub fn new(input: FinishParamsInput<'_>) -> FinishParams {
        let FinishParamsInput { settings: s, frame, info, image_size: (w, h), px_per_long, air_pre, space, draft } = input;
        let effects = s.section_enabled("effects");
        let (clar, tex, dehaze) = if effects {
            ((s.effects.clarity / 100.0) as f32, texture_slider(s.effects.texture, s.process.process()), (s.effects.dehaze / 100.0) as f32)
        } else {
            (0.0, 0.0, 0.0)
        };
        let ev = s.light.exposure as f32;
        let gain = 2f32.powf(ev);
        // A degenerate frame (zero-width crop, zero scale) has no finite grain mapping: skip grain (CPU and GPU).
        let out_to_norm = frame.out_to_norm(w, h);
        let finite_frame = px_per_long.is_finite()
            && px_per_long > 0.0
            && frame.ow.is_finite()
            && frame.oh.is_finite()
            && frame.ow.max(frame.oh) > 0.0
            && out_to_norm.0.iter().all(|v| v.is_finite());
        let grain = if effects && finite_frame { GrainModel::new(s, px_per_long, draft) } else { None };
        let calibration = s.section_enabled("calibration");
        let peak = s.hdr.peak();
        let l = &s.light;
        let lr = crate::proraw::active(s, info);
        let lr_hs = lr.and_then(|_| crate::proraw::LrHs::new(l.highlights, l.shadows));
        let proraw = lr.map(|t| crate::proraw::ProRawMap::new(t, l.exposure, l.contrast, l.whites, l.blacks, lr_hs.is_some(), peak));
        FinishParams {
            peak,
            // the channel mixer and the calibration primaries, composed (each only when its section is on)
            calib: crate::colorops::scene_colour_matrix(s),
            shadow_tint: if calibration { (s.calibration.shadows_tint / 100.0) as f32 } else { 0.0 },
            tone: base_tone(s, info, peak),
            light: crate::light_v3::LightOps::new(s, info),
            lut: crate::residual_look::finish_lut(s, crate::lut::get(&s.profile.id).map(|l| (l, (s.profile.amount / 100.0).clamp(0.0, 2.0) as f32))),
            ops: ColorOps::new(s),
            swaps: crate::color_swap::ColorSwaps::placed(s, &out_to_norm, frame.ow, frame.oh),
            keep_color: crate::keep_color::KeepColorStage::placed(s, &out_to_norm, frame.ow, frame.oh),
            curves: if s.process.process() < Process::V18 { curve_luts(&s.curve) } else { None },
            sample_at_curve_stage: false,
            curve_stage: curve_stage_for(s),
            refine_sat: (s.curve.refine_saturation / 100.0).clamp(0.0, 1.0) as f32,
            vig: if effects { vignette(s) } else { None },
            to_out: space.from_working(),
            out_luma: space.luma(),
            out_trc: space.trc(),
            proof: None,
            hl: if proraw.is_some() { 0.0 } else { (s.light.highlights / 100.0) as f32 },
            sh: if proraw.is_some() { 0.0 } else { tone_slider(s.light.shadows, SHADOWS_EASE, s.process.process()) },
            proraw,
            lr_hs,
            tone_v3: s.process >= Process::V3.version(),
            clar,
            tex,
            dehaze,
            sharpen: (s.detail.sharpen_amount / 150.0) as f32,
            sharpen_mask: (s.detail.sharpen_masking / 100.0) as f32,
            sharpen_detail: (s.detail.sharpen_detail / 100.0).clamp(0.0, 1.0) as f32,
            sharpen_gain: sharpen_gain(s.detail.sharpen_radius),
            air: air_pre * gain,
            air_pre,
            gain,
            ev,
            grain,
            out_to_norm,
            ow: frame.ow,
            oh: frame.oh,
            w,
            h,
            px_per_long,
            view: frame.view.map_or([0.0, 0.0, w as f32, h as f32], |v| [v.x as f32, v.y as f32, v.full_w as f32, v.full_h as f32]),
        }
    }

    /// Render into a display's primaries (sRGB curve) instead of the output space, soft proof
    /// included (see [`crate::DisplaySpace`]).
    pub fn for_display(&mut self, d: &crate::DisplaySpace, proof: Option<crate::Proof>) {
        self.to_out = d.from_working;
        self.out_luma = d.luma;
        self.out_trc = OutputTrc::Srgb;
        self.proof = proof.map(|pr| pr.params_display(d));
    }
}

/// How much a full global Shadows (−100 or +100) eases off from V6's strength under V13: it acts at
/// `1 / (1 + SHADOWS_EASE)` of it.
pub const SHADOWS_EASE: f64 = 1.33;

/// A global Shadows slider (−100..100) as the strength the local tone operator takes (−1..1), with `ease` =
/// [`SHADOWS_EASE`].
///
/// Up to V10 the strength is the slider's, linearly. From V13 it eases off as the amount grows, `a / (1 + ease·|a|)`
/// for `a` = slider / 100: slope 1 at 0, so small amounts change least (Shadows +10 acts at 0.88 of V6's), and
/// `1 / (1 + ease)` of V6's at ±100.
/// Fitted to 56 Lightroom exports of real portrait edits (Canon raws, Shadows +40 to +100): V6 left their darkest
/// tones about 6 L* above the exports; the amounts that cancel that are about 0.6 of V6's at +52 and 0.43 at +100.
/// Global Highlights stays linear in every process: on the same edits V6 renders their brightest tones about 5 L*
/// too dark, but Lightroom's response to Highlights alone is close to linear and depends on the frame's content
/// (single-slider exports, #3923), which a fixed easing would not follow. Masks keep their linear amounts.
pub fn tone_slider(value: f64, ease: f64, process: lightcraft_develop::Process) -> f32 {
    if !upstream_slider_easing(process) {
        return (value / 100.0) as f32;
    }
    let a = (value / 100.0).clamp(-1.0, 1.0);
    if !a.is_finite() {
        return 0.0;
    }
    (a / (1.0 + ease * a.abs())) as f32
}

/// How much of V6's strength a global negative Texture keeps under V13.
pub const NEGATIVE_TEXTURE_V13: f64 = 0.67;

/// The global Texture slider (−100..100) as the strength of the texture band (−1..1).
///
/// From V13 a negative amount smooths at [`NEGATIVE_TEXTURE_V13`] of V6's strength: at Texture −27, V6 left the
/// 1–8 px detail of four full-size Lightroom exports of real Canon EOS R6 edits at 0.87–0.94 of the exports' and
/// 0.67 of the amount brings it to 0.94–1.02. Positive amounts, masks and V1 to V10 are unchanged.
pub fn texture_slider(value: f64, process: lightcraft_develop::Process) -> f32 {
    let t = value / 100.0;
    if upstream_slider_easing(process) && t < 0.0 { (t * NEGATIVE_TEXTURE_V13) as f32 } else { t as f32 }
}

/// Fork (`fork/slider-strength.md`): whether `process` takes upstream's V13 easing of the global Shadows, a negative
/// Texture and the Global grading wheel ([`tone_slider`], [`texture_slider`], `colorops::global_wheel`). Only
/// upstream's own V13 and V14 do, so a photo made there renders as it did; the fork's processes (V15 on) keep the
/// fork's full slider strength, which upstream's easing would weaken (techneissa, 2026-12-01).
pub fn upstream_slider_easing(process: lightcraft_develop::Process) -> bool {
    use lightcraft_develop::Process;
    (Process::V13..Process::V15).contains(&process)
}

/// The base tone map (scene → display luminance, with Contrast, Whites and Blacks) of `s`'s
/// rendering process. This is where a new tone model branches: a retuned default tone curve (issue
/// #146) is a new [`Process`] with its own arm here, and V1's arm stays as it is, so photos edited
/// under V1 keep their look (`docs/process-versions.md`). CPU and GPU both take it from here.
/// From V4 a raw's camera curve keeps V3 Whites; its Contrast and Blacks are the
/// calibrated operators that follow the tone map ([`crate::light_v3`], [`FinishParams::light`]).
/// `peak` is the HDR render's peak relative to SDR white ([`lightcraft_develop::Hdr::peak`]); at 1.0 (SDR)
/// every arm is the SDR tone map. An HDR render keeps the camera's look through the midtones and
/// lifts its highlights past white ([`ToneMap::camera_hdr`]), so it matches the SDR render below them.
pub fn base_tone(s: &DevelopSettings, info: &SourceInfo, peak: f32) -> ToneMap {
    let l = &s.light;
    let model = match s.process.process() {
        // V2 changes the Highlights/Shadows base (`local::tone_base`), not the tone map
        Process::V1 | Process::V2 => SliderModel::Legacy,
        // V3: Contrast, Whites and Blacks as strong on every path as on `ToneMap::hdr`; V4 and later keep that (V18
        // too: the fork's Whites stays in the tone map, see `curve_stage_for`)
        Process::V3
        | Process::V4
        | Process::V5
        | Process::V6
        | Process::V7
        | Process::V8
        | Process::V10
        | Process::V13
        | Process::V14
        | Process::V15
        | Process::V16
        | Process::V17
        | Process::V18 => SliderModel::Unified,
    };
    // V5 and later: a raw's tone curve rolls off into white in stops, a camera curve past its last knot, the
    // generic curve from half a stop below its white point instead of clipping (issue #1632)
    let rolloff = s.process.process() >= Process::V5;
    // V4: on a raw's camera curve only Whites stays in the tone map; calibrated Contrast and
    // Blacks follow it ([`crate::light_v3`]). Other paths keep V3's Contrast and Blacks.
    let calibrated = crate::light_v3::applies(s, info);
    let (contrast, blacks) = if calibrated { (0.0, 0.0) } else { (l.contrast, l.blacks) };
    match info.camera_tone.as_ref().filter(|_| info.raw) {
        Some(curve) if rolloff => ToneMap::camera_rolloff_hdr_with(curve, contrast, l.whites, blacks, peak, model),
        Some(curve) => ToneMap::camera_hdr_with(curve, contrast, l.whites, blacks, peak, model),
        None if info.raw && rolloff => ToneMap::rolloff_hdr(l.contrast, l.whites, l.blacks, peak),
        None if info.raw => ToneMap::hdr(l.contrast, l.whites, l.blacks, peak),
        None => ToneMap::display_hdr_with(l.contrast, l.whites, l.blacks, peak, model, crate::tone::GREY),
    }
}

/// The curve stage of `s` ([`crate::curve_stage`]): the tone curves alone. The official V18 also applies its fitted
/// Whites there; the fork's Whites is stronger and stays in the tone map ([`base_tone`], `fork/slider-strength.md`), and
/// Apple ProRAW's chain applies Whites itself (`crate::proraw`). The render and the curve editor's input sample
/// ([`crate::curve_input`]) both build it here, so Whites applies once in each.
pub(crate) fn curve_stage_for(s: &DevelopSettings) -> Option<crate::curve_stage::CurveStage> {
    if s.light.whites == 0.0 {
        return crate::curve_stage::CurveStage::new(s);
    }
    let mut no_whites = s.clone();
    no_whites.light.whites = 0.0;
    crate::curve_stage::CurveStage::new(&no_whites)
}

/// Finish the prepared pipeline stages into an 8-bit RGBA image in `space` (or `display`).
pub(crate) fn finish(p: &Prepared, s: &DevelopSettings, frame: &Frame, info: &SourceInfo, req: &crate::RenderRequest) -> Rgba8 {
    let (space, display, proof) = (req.space, req.display.as_ref(), req.proof);
    let (w, h) = (p.img.width, p.img.height);
    let draft = req.quality == crate::Quality::Draft;
    let mut fp = FinishParams::new(FinishParamsInput {
        settings: s,
        frame,
        info,
        image_size: (w, h),
        px_per_long: p.px_per_long,
        air_pre: p.air,
        space,
        draft,
    });
    fp.proof = proof.map(|pr| pr.params(space));
    if let Some(d) = display {
        fp.for_display(d, proof);
    }
    let trc = fp.out_trc;
    let data = finish_with(p, &fp, false, Stop::Output, |x, y, e| {
        let d = bayer_dither_offset(x, y);
        match trc {
            OutputTrc::Srgb => [enc(e[0], d), enc(e[1], d), enc(e[2], d), 255],
            t => {
                let c = e.map(|v| enc(t.encode(lightcraft_color::transfer::srgb_to_linear(v.clamp(0.0, 1.0))), d));
                [c[0], c[1], c[2], 255]
            }
        }
    });
    Rgba8 { width: w, height: h, data }
}

/// [`finish`] into 16-bit display-encoded or 32-bit float linear samples (output primaries).
pub(crate) fn finish_deep(p: &Prepared, s: &DevelopSettings, frame: &Frame, info: &SourceInfo, req: &crate::RenderRequest) -> DeepImage {
    use lightcraft_color::transfer::srgb_to_linear;
    let (space, depth, proof) = (req.space, req.depth, req.proof);
    let (w, h) = (p.img.width, p.img.height);
    let draft = req.quality == crate::Quality::Draft;
    let mut fp = FinishParams::new(FinishParamsInput {
        settings: s,
        frame,
        info,
        image_size: (w, h),
        px_per_long: p.px_per_long,
        air_pre: p.air,
        space,
        draft,
    });
    fp.proof = proof.map(|pr| pr.params(space));
    let trc = fp.out_trc;
    let samples = match depth {
        OutputDepth::F32Linear => {
            let v = finish_with(p, &fp, true, Stop::Output, |_x, _y, e| e.map(|v| srgb_to_linear(v.clamp(0.0, 1.0))));
            DeepSamples::F32(v.into_flattened())
        }
        OutputDepth::F32Hdr => {
            // the sRGB curve extended past 1 (it is unbounded), so values up to `peak` survive
            let peak = fp.peak;
            let v = finish_with(p, &fp, true, Stop::Output, |_x, _y, e| e.map(|v| srgb_to_linear(v.max(0.0)).clamp(0.0, peak)));
            DeepSamples::F32(v.into_flattened())
        }
        _ => {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
            let v = finish_with(p, &fp, true, Stop::Output, |_x, _y, e| match trc {
                OutputTrc::Srgb => e.map(q),
                t => e.map(|v| q(t.encode(srgb_to_linear(v.clamp(0.0, 1.0))))),
            });
            DeepSamples::U16(v.into_flattened())
        }
    };
    DeepImage { width: w, height: h, space, samples }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Stop {
    Output,
    Curve,
    Color(crate::colorops::ColorInput),
}

/// The per-pixel stage: every output pixel's colour in the output primaries, encoded with the sRGB
/// curve (tone curves and grain applied; not clamped), handed to `store` for the final encoding.
/// `exact`: encode with the exact sRGB curve instead of the (8/10-bit accurate) table.
pub(crate) fn finish_with<T: Copy + Default + Send>(
    p: &Prepared,
    fp: &FinishParams,
    exact: bool,
    stop: Stop,
    store: impl Fn(usize, usize, [f32; 3]) -> T + Sync + Send,
) -> Vec<T> {
    let (w, h) = (p.img.width, p.img.height);
    let p_lut = fp.lut.clone();
    let FinishParams { light, curves, vig, to_out, out_luma, .. } = fp;
    let terms = scaled_terms(p);
    let [vx, vy, vw, vh] = fp.view;
    let (vx_u, vy_u) = (vx.round() as usize, vy.round() as usize);
    // the vignette belongs to the whole output frame, not to the window being drawn
    let aspect = vw / vh;

    let srgb = srgb_lut();
    let preview_light = if exact { None } else { light.as_ref().and_then(|lo| crate::light_v3::PreviewOps::new(lo, &|v| encode_srgb(srgb, v))) };
    let peak = fp.peak;
    let hdr = peak > 1.0;
    let to_pro = crate::light_v3::prophoto_matrices().0;
    let split_index = crate::decontam::pixel::index(p);
    // a scene colour after the local tone stage (`base`: its tone base) to display linear, before the curve stage
    let to_tone = |mut c: [f32; 3], base: f32| -> [f32; 3] {
        // --- calibration (scene linear, before the tone map)
        if fp.calib.is_some() || fp.shadow_tint != 0.0 {
            c = crate::colorops::calibrate(c, fp.calib.as_ref(), fp.shadow_tint);
        }

        // --- tone map: on luminance with highlight desaturation, or Apple ProRAW's in
        // Lightroom's chain (per channel, with its Highlights / Shadows)
        let d = match &fp.proraw {
            Some(map) => proraw_tone(map, fp.lr_hs.as_ref(), c, base),
            None => luminance_tone(&fp.tone, c, peak),
        };

        // --- process V4: calibrated Contrast, Blacks (ProPhoto with the sRGB transfer)
        apply_light(d, light.as_ref(), preview_light.as_ref(), exact, srgb)
    };
    // --- process V18: the tone curves, hue-preserving
    let to_curved = |d: [f32; 3]| fp.curve_stage.as_ref().map_or(d, |stage| stage.apply(d));
    let mut out = vec![T::default(); w * h];
    // the vignette splits into a column term and a row term, so each is computed once
    let vig_fall = vig.as_ref().map(|v| VigFalloff::new(v, aspect));
    let vig_cols: Vec<f32> =
        vig_fall.as_ref().map_or_else(Vec::new, |f| (0..w).map(|x| f.axis((vx + x as f32 + 0.5) / vw * 2.0 - 1.0, true)).collect());
    for_rows(&mut out, w, |y, row| {
        // the masks whose bounds hold this row, in order (the last tinted one wins)
        let active: Vec<usize> = (0..p.masks.len()).filter(|k| terms[*k].is_some() && p.masks[*k].alpha.row(y).is_some()).collect();
        let vig_row = vig_fall.as_ref().map_or(0.0, |f| f.axis((vy + y as f32 + 0.5) / vh * 2.0 - 1.0, false));
        // the crystal grain of the whole row at once when its pixels are axis-aligned
        let crystal_row = crystal_row(fp, y, row.len());
        for (x, px) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let raw = p.img.data[i];
            let local = pixel_local_terms(p, &terms, &active, x, y, None);
            let l_pre = p.log_l.data[i];
            let l0 = l_pre + fp.ev;
            let (mut c, mut l1) = adjust_scene_pixel(p, fp, i, raw, &local);
            // (fork, `fork/decontaminate.md`: at a decontaminated mask's soft edge, its edits made to each colour apart)
            let hits = crate::decontam::pixel::hits(p, &split_index, x, y);
            let cx = crate::decontam::pixel::Ctx { p, fp, terms: &terms, active: &active, x, y, i };
            let layers = if hits.is_empty() {
                Vec::new()
            } else {
                let (composite, shift, layers) = crate::decontam::pixel::scene(&cx, &local, c, &hits);
                (c, l1) = (composite, l1 + shift);
                layers
            };

            // --- local tone in log luminance
            let shift = l1 - l0;
            let base = p.base.data[i] + fp.ev + shift;
            let delta = local_tone_delta(p, fp, i, base, l1, &local);
            let g = if delta != 0.0 { delta.exp2() } else { 1.0 };
            if delta != 0.0 {
                c = c.map(|v| v * g);
            }

            // --- colour
            let mut pre = to_tone(c, base);
            if fp.tone_v3 && (local.values[6] != 0.0 || local.values[7] != 0.0) {
                pre = local_whites_blacks(pre, local.values[6], local.values[7], peak);
            }
            let pre = to_curved(pre);
            if stop == Stop::Curve && fp.sample_at_curve_stage {
                let pro = mul3(&to_pro, pre);
                // (above SDR white stays above 1, beyond the curve's axes, as on the output path)
                *px = store(vx_u + x, vy_u + y, pro.map(|v| linear_to_srgb(v.max(0.0))));
                continue;
            }
            // A colour probe uses the same resolved ops, truncated at its target.
            // Only the B&W mix follows the mask's saturation and hue.
            // (a Recolor or Keep Color probe comes after them: it stops further down)
            use crate::colorops::ColorInput;
            if let Stop::Color(input @ (ColorInput::Mixer | ColorInput::Point | ColorInput::Bw)) = stop {
                let value = match input {
                    ColorInput::Mixer => pre,
                    ColorInput::Point => fp.ops.apply(pre, 0.0, 0.0),
                    // The B&W probe needs the band angle even at zero chroma.
                    _ => fp.ops.bw_input(pre, local.values[11], local.values[12]),
                };
                *px = store(vx_u + x, vy_u + y, value);
                continue;
            }
            let colour = |d: [f32; 3], local: &PixelLocalTerms, over: Option<(usize, f32)>| {
                let mut d = fp.ops.apply(d, local.values[11], local.values[12]);
                if let Some((dir, amt)) = local.tint {
                    let lab = lightcraft_color::perceptual::oklab_from_2020(d);
                    d = lightcraft_color::perceptual::oklab_to_2020([lab[0], lab[1] + dir[0] * 0.08 * amt, lab[2] + dir[1] * 0.08 * amt]);
                }
                let d = recolor_pixel(p, &terms, &active, x, y, d, over);
                if stop == Stop::Color(ColorInput::MaskRecolor) {
                    return d;
                }
                grade_pixel(p, &terms, &active, x, y, d, over)
            };
            let mut d = colour(pre, &local, None);
            if !hits.is_empty() {
                d = crate::decontam::pixel::colour(&cx, &hits, &layers, (pre, d, g), &|c| to_curved(to_tone(c, base)), &colour);
            }
            if stop == Stop::Color(ColorInput::MaskRecolor) {
                *px = store(vx_u + x, vy_u + y, d);
                continue;
            }
            // --- Recolor (fork, issue #460), after the masks' Recolor and a decontaminated edge's two colours
            d = fp.swaps.apply_at(d, fp.swaps.position(x, y));
            if stop == Stop::Color(ColorInput::KeepColor) {
                *px = store(vx_u + x, vy_u + y, d);
                continue;
            }
            // --- Keep Color (fork, issue #492): keep picked colours, turn the rest black and white
            d = fp.keep_color.apply_at(d, fp.keep_color.position(x, y));

            // --- vignette (display linear, post-crop)
            if let (Some(v), Some(f)) = (vig, &vig_fall) {
                let t = f.falloff(vig_cols.get(x).copied().unwrap_or(0.0) + vig_row);
                if t > 0.0 {
                    d = vignette_pixel(v, t, d, hdr);
                }
            }

            // --- gamut map to the output space (desaturate towards luminance until in range);
            // soft proofing maps into the proof space first and shows that in the output space
            let mut warn = None;
            let mut r = match &fp.proof {
                Some(pp) if pp.table.is_some() => {
                    let (q, dist) = pp.table.as_ref().map_or((d, 0.0), |t| t.sample(d));
                    if pp.dest_warning && dist > crate::output::PROOF_GAMUT_TOLERANCE {
                        warn = Some(crate::output::PROOF_DEST_WARNING);
                    }
                    mul3(to_out, q)
                }
                Some(pp) => {
                    let q0 = mul3(&pp.to_proof, d);
                    let (q, t) = gamut_map_to(q0, pp.luma, peak);
                    if pp.dest_warning && out_of_gamut(q0, t) {
                        warn = Some(crate::output::PROOF_DEST_WARNING);
                    }
                    mul3(&pp.proof_to_out, q)
                }
                None => mul3(to_out, d),
            };
            let (mapped, t) = gamut_map_to(r, *out_luma, peak);
            if fp.proof.as_ref().is_some_and(|pp| pp.display_warning) && warn.is_none() && out_of_gamut(r, t) {
                warn = Some(crate::output::PROOF_DISPLAY_WARNING);
            }
            r = mapped;

            // --- encode, curves, grain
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
            if stop == Stop::Curve {
                // A diagnostic supplies only the selected curve's predecessors. Do not include
                // grain, a LUT profile, proof warning colours or final output re-encoding.
                *px = store(vx_u + x, vy_u + y, e);
                continue;
            }
            e = add_grain(fp, &crystal_row, x, y, e, hdr);
            let e = match &p_lut {
                Some((l, k)) if hdr => {
                    // the LUT sees SDR values; the part above SDR white is carried over
                    let c = e.map(|v| v.clamp(0.0, 1.0));
                    let m = l.apply(c);
                    [e[0] + (m[0] - c[0]) * k, e[1] + (m[1] - c[1]) * k, e[2] + (m[2] - c[2]) * k]
                }
                Some((l, k)) => {
                    let m = l.apply(e.map(|v| v.clamp(0.0, 1.0)));
                    [e[0] + (m[0] - e[0]) * k, e[1] + (m[1] - e[1]) * k, e[2] + (m[2] - e[2]) * k]
                }
                None => e,
            };
            *px = store(vx_u + x, vy_u + y, warn.unwrap_or(e));
        }
    });
    out
}

#[inline]
pub(crate) fn apply_light(
    color: [f32; 3],
    light: Option<&crate::light_v3::LightOps>,
    preview: Option<&crate::light_v3::PreviewOps>,
    exact: bool,
    srgb: &[f32; SRGB_LUT_N + 1],
) -> [f32; 3] {
    if let Some(lo) = preview {
        lo.apply(color)
    } else if let Some(lo) = light {
        if exact { lo.apply(color, &linear_to_srgb) } else { lo.apply(color, &|v| encode_srgb(srgb, v)) }
    } else {
        color
    }
}

pub(crate) struct PixelLocalTerms {
    pub(crate) values: [f32; MASK_SUMS],
    pub(crate) tint: Option<([f32; 3], f32)>,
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

/// The sum of the masks' terms at pixel `(x, y)`: only the `active` masks (those whose bounds hold
/// the row) are read, and a mask reads nothing outside its bounds.
/// `over`: mask `k` reads alpha `v` here instead of its own (a decontaminated edge's layers, `crate::decontam`).
pub(crate) fn pixel_local_terms(
    p: &Prepared,
    terms: &[Option<[f32; MASK_TERMS]>],
    active: &[usize],
    x: usize,
    y: usize,
    over: Option<(usize, f32)>,
) -> PixelLocalTerms {
    let mut values = [0.0; MASK_SUMS];
    let mut tint = None;
    for &k in active {
        let (Some(mask), Some(Some(terms))) = (p.masks.get(k), terms.get(k)) else { continue };
        let alpha = match over {
            Some((o, v)) if o == k => v,
            _ => mask.alpha.at(x, y),
        };
        if alpha <= 0.0 {
            continue;
        }
        for (sum, term) in values.iter_mut().zip(terms.iter().take(MASK_SUMS)) {
            *sum += alpha * term;
        }
        if terms[MASK_SUMS] > 0.0 {
            tint = Some(([terms[MASK_SUMS + 1], terms[MASK_SUMS + 2], 0.0], alpha * terms[MASK_SUMS + 3]));
        }
    }
    PixelLocalTerms { values, tint }
}

/// The masks' Recolor at pixel `(x, y)` on display-linear `d`, in mask order (unchanged, exactly, where none is on).
fn recolor_pixel(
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
fn grade_pixel(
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

pub(crate) fn adjust_scene_pixel(p: &Prepared, fp: &FinishParams, index: usize, raw: [f32; 3], local: &PixelLocalTerms) -> ([f32; 3], f32) {
    let [l_exp, l_temp, l_tint, _, _, _, _, _, _, _, l_dehaze, _, _, _, l_noise, l_moire, l_defringe, add_r, add_g, add_b] = local.values;
    let mut color = if fp.gain == 1.0 { raw } else { raw.map(|value| value * fp.gain) };

    let moire = (l_moire + 0.5 * l_noise.max(0.0)).clamp(-1.0, 1.0);
    if moire != 0.0
        && let Some(blur) = &p.chroma_blur
    {
        let (luminance, original, blurred) = (luminance_2020(color), crate::masks::chromaticity(raw), blur.data[index]);
        color = std::array::from_fn(|channel| ((original[channel] + (blurred[channel] - original[channel]) * moire) * luminance).max(0.0));
    }
    let defringe = l_defringe.clamp(0.0, 1.0);
    if defringe > 0.0
        && let Some(blur) = &p.texture_blur
    {
        let amount = defringe * defringe_weight(color, p.log_l.data[index] - blur.data[index]);
        if amount > 0.0 {
            let luminance = luminance_2020(color);
            color = color.map(|value| value + (luminance - value) * amount);
        }
    }

    let dehaze = fp.dehaze + l_dehaze;
    if dehaze != 0.0
        && let Some(dark) = &p.dark
    {
        // Limit the estimated veil to the pixel's own minimum channel. This avoids crushing bright
        // neighbours when the dark-channel blur spans the edge of a local window.
        let min_channel = color[0].min(color[1]).min(color[2]);
        let veil = (if fp.air_pre > 0.0 { dark.data[index] / fp.air_pre } else { 0.0 })
            .min(if fp.air > 0.0 { min_channel / fp.air } else { 0.0 })
            .clamp(0.0, 1.0);
        if dehaze > 0.0 {
            let transmission = (1.0 - 0.95 * dehaze.min(1.0) * veil).max(0.12);
            color = color.map(|value| ((value - fp.air * (1.0 - transmission)) / transmission).max(0.0));
        } else {
            let amount = (-dehaze).min(1.0) * 0.7 * (0.35 + 0.65 * veil);
            color = color.map(|value| value + (fp.air * 0.9 - value) * amount);
        }
    }

    if l_exp != 0.0 {
        let gain = l_exp.exp2();
        color = color.map(|value| value * gain);
    }
    if l_temp != 0.0 || l_tint != 0.0 {
        color = local_temp_tint(color, l_temp, l_tint);
    }
    // (fork, issue #317: Relight's beams, light added on top in the light's own colour, after the light's gain and colour)
    let added = add_r != 0.0 || add_g != 0.0 || add_b != 0.0;
    if added {
        color = [color[0] + add_r.max(0.0), color[1] + add_g.max(0.0), color[2] + add_b.max(0.0)];
    }

    let l0 = p.log_l.data[index] + fp.ev;
    let log_luminance = if dehaze != 0.0 || l_exp != 0.0 || added { log_lum(color) } else { l0 };
    (color, log_luminance)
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

/// The tone map on luminance, with the curve's chroma scale and desaturation above `peak`.
pub(crate) fn luminance_tone(tone: &ToneMap, c: [f32; 3], peak: f32) -> [f32; 3] {
    let yl = luminance_2020(c);
    let o = tone.apply(yl);
    let mut d = if yl > 1e-9 { c.map(|v| v * o / yl) } else { [0.0; 3] };
    let k = tone.chroma_scale(o);
    if k != 1.0 {
        d = d.map(|v| o + (v - o) * k);
    }
    let mx = d[0].max(d[1]).max(d[2]);
    if mx > peak {
        let t = ((mx - peak) / (mx - o).max(1e-6)).clamp(0.0, 1.0);
        d = d.map(|v| v + (o - v) * t);
    }
    d
}

/// Apple ProRAW's tone in Lightroom's chain on scene-linear `c` ([`crate::proraw::ProRawMap`]),
/// with Highlights / Shadows as Lightroom applies them there: a luminance gain read at the pixel's
/// and its neighbourhood's display luminance (`base`: the base plane, log2 relative to grey after
/// exposure), before Whites / Blacks (inside the map when those are set) and Contrast.
#[inline]
pub(crate) fn proraw_tone(map: &crate::proraw::ProRawMap, lr_hs: Option<&crate::proraw::LrHs>, c: [f32; 3], base: f32) -> [f32; 3] {
    let Some(lr) = lr_hs else {
        return map.apply_hdr(c, map.apply_rgb(c));
    };
    let ctx = map.apply_context(crate::tone::GREY * base.exp2()).max(1e-6).log2();
    if map.hs_inside() {
        return map.apply_hdr(c, map.apply_contrast_rgb(map.apply_rgb_hs(c, |y| lr.gain(y.max(1e-6).log2(), ctx))));
    }
    let mut d = map.apply_rgb(c);
    let k = lr.gain(luminance_2020(d).max(1e-6).log2(), ctx);
    if k != 0.0 {
        let g = k.exp2();
        d = d.map(|v| v * g);
    }
    map.apply_hdr(c, map.apply_contrast_rgb(d))
}

pub(crate) fn local_tone_delta(p: &Prepared, fp: &FinishParams, index: usize, base: f32, l1: f32, local: &PixelLocalTerms) -> f32 {
    let [_, _, _, l_con, l_hl, l_sh, l_wh, l_bl, l_tex, l_clar, _, _, _, l_sharp, l_noise, _, _, _, _, _] = local.values;
    let mut delta = 0.0;
    let (highlights, shadows) = (fp.hl + l_hl, fp.sh + l_sh);
    if highlights != 0.0 || shadows != 0.0 {
        delta += shadows_highlights_delta(shadows, highlights, base, fp.tone_v3);
    }
    if !fp.tone_v3 {
        if l_wh != 0.0 {
            delta += l_wh * 0.8 * smooth(0.5, 3.0, l1);
        }
        if l_bl != 0.0 {
            delta += l_bl * 0.8 * (1.0 - smooth(-6.0, -1.5, l1));
        }
    }
    if l_con != 0.0 {
        delta += l_con * 0.14 * l1.clamp(-6.0, 4.0);
    }
    let clarity = fp.clar + l_clar;
    if clarity != 0.0
        && let Some(blur) = &p.clarity_blur
    {
        let detail = (p.log_l.data[index] - blur.data[index]).clamp(-2.5, 2.5);
        let midtone = (-(base / 3.2).powi(2)).exp();
        delta += clarity * 0.85 * detail * (0.35 + 0.65 * midtone);
    }
    let texture = fp.tex + l_tex;
    let sharpen = l_sharp * 0.6 + fp.sharpen;
    if (texture != 0.0 || (sharpen != 0.0 && !fp.tone_v3))
        && let Some(blur) = &p.texture_blur
    {
        let detail = p.log_l.data[index] - blur.data[index];
        let tame = 1.0 - 0.6 * smooth(0.4, 1.6, detail.abs());
        delta += texture * 1.1 * detail.clamp(-1.0, 1.0) * tame;
        if sharpen != 0.0 && !fp.tone_v3 {
            let mask = sharpen_mask_weight(fp.sharpen_mask, detail, false);
            delta += sharpen * 1.3 * detail.clamp(-0.8, 0.8) * mask;
        }
    }
    // process V3: sharpening has a band of its own, at the Radius slider's scale
    if sharpen != 0.0
        && fp.tone_v3
        && let Some(blur) = &p.sharpen_blur
    {
        let detail = p.log_l.data[index] - blur.data[index];
        let mask = sharpen_mask_weight(fp.sharpen_mask, detail, true);
        delta += sharpen * fp.sharpen_gain * detail.clamp(-0.8, 0.8) * mask * sharpen_mix(fp.sharpen_detail, detail);
    }
    if l_noise != 0.0
        && let Some(blur) = &p.texture_blur
    {
        let detail = p.log_l.data[index] - blur.data[index];
        delta -= l_noise.clamp(-1.0, 1.0) * 0.9 * detail * (1.0 - smooth(0.1, 0.5, detail.abs()));
    }
    delta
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

/// For the gamut warnings: `r` needed desaturating by `t` to fit, and isn't simply a neutral
/// beyond white or below black (that's clipping, which the clipping warnings show).
#[inline]
fn out_of_gamut(r: [f32; 3], t: f32) -> bool {
    let (lo, hi) = (r[0].min(r[1]).min(r[2]), r[0].max(r[1]).max(r[2]));
    t < GAMUT_WARN && (hi - lo) > 0.02 * hi.abs().max(1e-3) && hi - lo > 1e-3 && (lo < -1e-3 || (hi > 1.0 && lo < 1.0))
}

#[inline]
pub(crate) fn mul3(m: &[[f32; 3]; 3], d: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * d[0] + m[0][1] * d[1] + m[0][2] * d[2],
        m[1][0] * d[0] + m[1][1] * d[1] + m[1][2] * d[2],
        m[2][0] * d[0] + m[2][1] * d[1] + m[2][2] * d[2],
    ]
}

/// Local Defringe weight of a scene-linear colour `c` whose log luminance differs by `det` from
/// its fine blur: high on strong edges with a purple or green cast.
#[inline]
pub fn defringe_weight(c: [f32; 3], det: f32) -> f32 {
    let y = luminance_2020(c).max(1e-6);
    let purple = (c[0].min(c[2]) - c[1]) / y;
    let green = (c[1] - c[0].max(c[2])) / y;
    smooth(0.04, 0.3, det.abs()) * smooth(0.02, 0.2, purple).max(smooth(0.02, 0.2, green))
}

pub const SRGB_LUT_N: usize = 4096;

/// Linear → sRGB-encoded table (`SRGB_LUT_N + 1` entries over 0..1), interpolated linearly.
pub fn srgb_lut() -> &'static [f32; SRGB_LUT_N + 1] {
    static LUT: std::sync::OnceLock<Box<[f32; SRGB_LUT_N + 1]>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = Box::new([0.0f32; SRGB_LUT_N + 1]);
        for (i, v) in t.iter_mut().enumerate() {
            *v = linear_to_srgb(i as f32 / SRGB_LUT_N as f32);
        }
        t
    })
}

/// Linear → sRGB-encoded (clamped to 0..1) by an interpolated table: within 2e-5 of the exact
/// curve (≪ one 8-bit or 10-bit step), several times faster than `powf`.
#[inline]
pub(crate) fn encode_srgb(lut: &[f32; SRGB_LUT_N + 1], v: f32) -> f32 {
    let f = v.clamp(0.0, 1.0) * SRGB_LUT_N as f32;
    let i = (f as usize).min(SRGB_LUT_N - 1);
    let t = f - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * t
}

#[rustfmt::skip]
const BAYER_8X8: [u8; 64] = [
     0, 32,  8, 40,  2, 34, 10, 42,
    48, 16, 56, 24, 50, 18, 58, 26,
    12, 44,  4, 36, 14, 46,  6, 38,
    60, 28, 52, 20, 62, 30, 54, 22,
     3, 35, 11, 43,  1, 33,  9, 41,
    51, 19, 59, 27, 49, 17, 57, 25,
    15, 47,  7, 39, 13, 45,  5, 37,
    63, 31, 55, 23, 61, 29, 53, 21,
];

/// Returns the ordered Bayer 8×8 dither threshold offset in `0..1` for pixel `(x, y)`.
#[inline]
pub(crate) fn bayer_dither_offset(x: usize, y: usize) -> f32 {
    let idx = (y & 7) * 8 + (x & 7);
    (BAYER_8X8[idx] as f32 + 0.5) / 64.0
}

/// Quantizes display-curve-encoded value `v` (0..1) to 8-bit integer with 8×8 ordered Bayer dithering.
#[inline]
pub(crate) fn enc(v: f32, dither: f32) -> u8 {
    let y = v.clamp(0.0, 1.0) * 255.0;
    // Guard against floating point rounding error (e.g. sRGB <-> Rec.2020 matrix conversion)
    // where numerical white (1.0) evaluates to ~254.95.
    if y >= 254.9 {
        return 255;
    }
    (y + dither).clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::Process;

    /// Every process before V13, which renders global Shadows, negative Texture and the Global wheel as before.
    fn before_v13() -> impl Iterator<Item = Process> {
        Process::ALL.into_iter().filter(|p| *p < Process::V13)
    }

    #[test]
    fn separable_vignette_matches_the_direct_formula() {
        let (vx, vy, vw, vh) = (0.0f32, 0.0f32, 61.0f32, 41.0f32);
        let (mut zero, mut mid, mut one) = (false, false, false);
        let vigs = [(2.0, 1.0, 0.25, 0.6), (2.0, 0.5, 0.3, 0.8), (5.0, 1.0, 0.3, 0.5), (5.0, 0.0, 0.4, 0.7)];
        for aspect in [1.5f32, 0.6] {
            for (power, aspect_mix, start, width) in vigs {
                let v = Vig { amount: -0.5, start, width, aspect_mix, power, highlights: 0.0, style: VignetteStyle::default(), v3: true };
                let f = VigFalloff::new(&v, aspect);
                for y in 0..vh as usize {
                    for x in 0..vw as usize {
                        let u = (vx + x as f32 + 0.5) / vw * 2.0 - 1.0;
                        let vv = (vy + y as f32 + 0.5) / vh * 2.0 - 1.0;
                        let sx = 1.0 + (aspect - 1.0) * v.aspect_mix;
                        let sy = 1.0 + (1.0 / aspect - 1.0) * v.aspect_mix;
                        let (ax, ay) = ((u * sx.max(1.0) / sx.max(sy)).abs(), (vv * sy.max(1.0) / sx.max(sy)).abs());
                        let dist = (ax.powf(v.power) + ay.powf(v.power)).powf(1.0 / v.power);
                        let t_ref = smooth(v.start, v.start + v.width, dist);
                        let t = f.falloff(f.axis(u, true) + f.axis(vv, false));
                        assert!((t - t_ref).abs() < 1e-4, "{power} {aspect} at {x},{y}: {t} vs {t_ref}");
                        zero |= t == 0.0;
                        one |= t == 1.0;
                        mid |= t > 0.0 && t < 1.0;
                    }
                }
            }
        }
        assert!(zero && mid && one, "the grid covers the whole falloff");
    }

    #[test]
    fn tone_sliders_ease_off_from_v13_only() {
        for v in [-100.0, -52.0, 0.0, 13.0, 100.0, 250.0] {
            for p in before_v13() {
                assert_eq!(tone_slider(v, SHADOWS_EASE, p), (v / 100.0) as f32, "{p:?} keeps the linear amount");
            }
        }
        let v13 = |v: f64| tone_slider(v, SHADOWS_EASE, Process::V13);
        assert_eq!(v13(0.0), 0.0);
        assert!((v13(1.0) - 0.01).abs() < 2e-4, "slope 1 at 0");
        // eases off more as the amount grows: a small amount keeps most of the linear strength, a full one less
        let share = |v: f64| v13(v) / (v / 100.0) as f32;
        assert!(share(10.0) < 1.0 && share(10.0) > share(52.0) && share(52.0) > share(100.0) && share(100.0) > 0.0);
        assert_eq!(v13(-100.0), -v13(100.0), "symmetric");
        assert_eq!(v13(250.0), v13(100.0), "clamped to the slider's range");
        assert_eq!(v13(f64::NAN), 0.0);
        let mut last = -1.0;
        for i in -100..=100 {
            let y = v13(i as f64);
            assert!(y > last, "monotonic at {i}");
            last = y;
        }
    }

    #[test]
    fn v13_eases_negative_texture_only() {
        for v in [-100.0, -27.0, 0.0, 35.0] {
            for p in before_v13() {
                assert_eq!(texture_slider(v, p), (v / 100.0) as f32, "{p:?} keeps the linear amount");
            }
        }
        let (eased, linear) = (texture_slider(-27.0, Process::V13), -0.27f32);
        assert!(eased < 0.0 && eased > linear, "a negative Texture still smooths, less: {eased}");
        assert_eq!(texture_slider(35.0, Process::V13), 0.35, "positive amounts unchanged");
        assert_eq!(texture_slider(0.0, Process::V13), 0.0);
    }

    #[test]
    fn v13_shadows_lift_less_than_v10() {
        let src = lightcraft_raster::Rgb32f::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
        let mean = |p: Process, shadows: f64| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            s.light.shadows = shadows;
            let r = crate::render(&src, &SourceInfo::default(), &s, &crate::RenderRequest::fit(64, 8));
            r.image.data.iter().take(24).map(|px| px[1] as f32).sum::<f32>() / 24.0
        };
        let (base, v10, v13) = (mean(Process::V13, 0.0), mean(Process::V10, 80.0), mean(Process::V13, 80.0));
        assert!(v13 > base && v13 < v10, "Shadows still lifts the darks, less than V10: none {base}, V10 {v10}, V13 {v13}");
        assert_eq!(mean(Process::V10, 0.0), base, "without Shadows V13 renders as V10");
    }

    #[test]
    fn a_render_takes_the_eased_shadows_and_linear_highlights() {
        let params = |p: Process, highlights: f64, shadows: f64| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            (s.light.highlights, s.light.shadows) = (highlights, shadows);
            let frame = crate::geometry::Frame::new(64, 8, &s, false);
            let info = SourceInfo::default();
            let fp = FinishParams::new(FinishParamsInput {
                settings: &s,
                frame: &frame,
                info: &info,
                image_size: (64, 8),
                px_per_long: 64.0,
                air_pre: 0.0,
                space: OutputSpace::Srgb,
                draft: false,
            });
            (fp.hl, fp.sh)
        };
        for (highlights, shadows) in [(0.0, 52.0), (-100.0, 100.0), (-48.0, 0.0)] {
            let linear = ((highlights / 100.0) as f32, (shadows / 100.0) as f32);
            assert_eq!(params(Process::V13, highlights, shadows), (linear.0, tone_slider(shadows, SHADOWS_EASE, Process::V13)));
            for p in before_v13() {
                assert_eq!(params(p, highlights, shadows), linear, "{p:?} {highlights}/{shadows}");
            }
        }
    }

    #[test]
    fn curve_luts_keep_1024_entries_when_composing_master_and_channel_curves() {
        let c = ToneCurve {
            highlights: -25.0,
            shadows: 20.0,
            master: vec![Point::new(0.0, 0.04), Point::new(0.5, 0.56), Point::new(1.0, 0.96)],
            red: vec![Point::new(0.0, 0.0), Point::new(0.4, 0.46), Point::new(1.0, 1.0)],
            blue: vec![Point::new(0.0, 0.0), Point::new(0.6, 0.54), Point::new(1.0, 1.0)],
            ..ToneCurve::default()
        };
        let luts = curve_luts(&c).expect("active curves");
        for lut in &luts {
            assert_eq!(lut.v.len(), 1024);
        }
        let param = crate::curve::ParametricCurve::new(&c).to_lut();
        let master = MonotoneCurve::new(&[(0.0, 0.04), (0.5, 0.56), (1.0, 0.96)]).to_lut(1024);
        let red = MonotoneCurve::new(&[(0.0, 0.0), (0.4, 0.46), (1.0, 1.0)]).to_lut(1024);
        let blue = MonotoneCurve::new(&[(0.0, 0.0), (0.6, 0.54), (1.0, 1.0)]).to_lut(1024);
        let x = 512.0 / 1023.0;
        let base_mid = master.eval(param.eval(x));
        assert!((luts[1].v[512] - base_mid).abs() < 1e-4, "green/master-only mismatch");
        assert!((luts[0].v[512] - red.eval(base_mid)).abs() < 1e-3, "red composition mismatch");
        assert!((luts[2].v[512] - blue.eval(base_mid)).abs() < 1e-3, "blue composition mismatch");
        assert!((luts[0].v[512] - luts[1].v[512]).abs() > 0.01, "red must differ from master");
        assert!((luts[2].v[512] - luts[1].v[512]).abs() > 0.01, "blue must differ from master");
    }

    #[test]
    fn shared_tone_and_finish_match_pinned_legacy_values_at_neutral_highlights_and_channel_edges() {
        let disp = ToneMap::display(0.0, 0.0, 0.0);
        assert_eq!(disp.apply(0.0), 0.0);
        assert!((disp.apply(0.18) - 0.18).abs() < 2e-3);
        assert!((disp.apply(1.0) - 1.0).abs() < 2e-3);

        let roll = ToneMap::rolloff_hdr(20.0, 30.0, -10.0, 1.0);
        let (y_neutral, y_hi1, y_hi4) = (roll.apply(0.18), roll.apply(1.0), roll.apply(4.0));
        assert!(y_neutral.is_finite() && y_hi1 > y_neutral && y_hi4 > y_hi1 && y_hi4 <= 1.0);

        // (upstream's #757 `sharpen_limit` / `sharpen_term` checks left out: the fork does not take that sharpening)

        let (mapped, t) = gamut_map_to([1.6, 0.05, 0.02], [0.2627, 0.6780, 0.0593], 1.0);
        assert!(t < GAMUT_WARN && mapped.iter().all(|&c| (0.0..=1.0).contains(&c)));
        assert!(mapped[0] > mapped[1] && mapped[1] >= mapped[2]);

        // Pinned real render covering neutral (0.18), highlights (4.0), and channel edges.
        let mut src = lightcraft_raster::Rgb32f::filled(8, 8, [0.18, 0.18, 0.18]);
        for x in 0..8 {
            src.data[x] = [4.0, 4.0, 4.0]; // row 0: highlight
            src.data[8 + x] = [1.6, 0.05, 0.02]; // row 1: red edge
            src.data[16 + x] = [0.01, 1.5, 0.02]; // row 2: green edge
            src.data[24 + x] = [0.02, 0.05, 1.8]; // row 3: blue edge
        }
        let mut s = DevelopSettings::default();
        s.light.highlights = -30.0;
        s.light.shadows = 20.0;
        s.curve.master = vec![Point::new(0.0, 0.04), Point::new(0.5, 0.56), Point::new(1.0, 0.96)];
        s.curve.red = vec![Point::new(0.0, 0.0), Point::new(0.4, 0.46), Point::new(1.0, 1.0)];
        s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.6, 0.54), Point::new(1.0, 1.0)];
        s.curve.refine_saturation = 25.0;
        s.vignette.amount = -20.0;
        s.grain.amount = 15.0;
        // (fork, merge of 2026-12-01: the fork's sharpening has no overshoot limit (upstream's #757 left out), and on
        // this 8-pixel image it lifts the 1-pixel green line between the red and blue ones to near white. The
        // channel edges are pinned without sharpening; with it, the relations the fork's sharpening keeps.)
        let src = std::sync::Arc::new(src);
        let render = |s: &DevelopSettings| crate::render(&src, &SourceInfo::default(), s, &crate::RenderRequest::fit(8, 8)).image;
        let rows = |out: &lightcraft_raster::Rgba8| [0, 1, 2, 3, 5].map(|row| out.data[row * 8 + 4]);
        let [hi, r_edge, g_edge, b_edge, neutral] = rows(&render(&s));
        assert!(hi[0] > neutral[0] && hi[1] > neutral[1] && hi[2] > neutral[2]);
        assert!(r_edge[0] > r_edge[1] && r_edge[0] > r_edge[2]);
        assert!(g_edge[1] > g_edge[0] && g_edge[1] > g_edge[2]);
        assert!(b_edge[2] > b_edge[0] && b_edge[2] > b_edge[1]);
        s.detail.sharpen_amount = 40.0;
        let [hi_s, r_s, g_s, b_s, neutral_s] = rows(&render(&s));
        let luma = |p: [u8; 4]| 0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2]);
        assert!(hi_s[0] > neutral_s[0] && hi_s[1] > neutral_s[1] && hi_s[2] > neutral_s[2]);
        assert!(r_s[0] > r_s[1] && r_s[0] > r_s[2], "the red line stays red: {r_s:?}");
        assert!(b_s[2] > b_s[0] && b_s[2] > b_s[1], "the blue line stays blue: {b_s:?}");
        assert!(luma(g_s) > luma(g_edge), "sharpening brightens the bright line between darker ones: {g_s:?} vs {g_edge:?}");
    }

    #[test]
    fn grain_noise_is_finite_for_degenerate_coordinates() {
        for (x, y) in [(f32::NAN, 1.0), (1.0, f32::INFINITY), (f32::NEG_INFINITY, f32::NAN)] {
            assert_eq!(grain_noise(x, y, 7), 0.0);
        }
    }

    #[test]
    fn refine_saturation_restores_the_pre_curve_saturation() {
        let before = [0.5, 0.3, 0.2];
        let after = [0.7, 0.35, 0.15]; // a contrasty curve: more saturated
        assert_eq!(refine_saturation(before, after, 1.0), after);
        let r = refine_saturation(before, after, 0.0);
        let sat = |e: [f32; 3]| (e[0] - e[2]) / (0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2]);
        assert!((sat(r) - sat(before)).abs() < 1e-4, "{r:?}");
        let half = refine_saturation(before, after, 0.5);
        assert!(sat(half) > sat(before) && sat(half) < sat(after));
        // luma is kept
        let y = |e: [f32; 3]| 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
        assert!((y(r) - y(after)).abs() < 1e-5);
    }

    #[test]
    fn srgb_table_matches_the_exact_curve() {
        let lut = srgb_lut();
        let mut worst = 0.0f32;
        for i in 0..=200_000 {
            // dense near black, where the curve bends most
            let v = (i as f32 / 200_000.0).powi(3);
            worst = worst.max((encode_srgb(lut, v) - linear_to_srgb(v)).abs());
        }
        assert!(worst < 2e-5, "{worst}");
        assert_eq!(encode_srgb(lut, -1.0), 0.0);
        assert!((encode_srgb(lut, 2.0) - 1.0).abs() < 1e-6);
    }

    /// Verifies 8x8 Bayer dithering preserves endpoints, exact 8-bit quantization steps, and fractional levels.
    #[test]
    fn bayer_dithering_preserves_extremes_and_dithers_smoothly() {
        for y in 0..8 {
            for x in 0..8 {
                let d = bayer_dither_offset(x, y);
                // Zero is strictly 0 across all dither offsets
                assert_eq!(enc(0.0, d), 0);
                // One is strictly 255 across all dither offsets
                assert_eq!(enc(1.0, d), 255);
                // Exact 8-bit quantization steps have zero spatial noise
                for k in 0..=255 {
                    assert_eq!(enc(k as f32 / 255.0, d), k);
                }
            }
        }

        // Fractional level: 128.5 / 255.0 should dither equally between 128 and 129
        let v = 128.5 / 255.0;
        let mut sum = 0u32;
        let mut count_128 = 0;
        let mut count_129 = 0;
        for y in 0..8 {
            for x in 0..8 {
                let val = enc(v, bayer_dither_offset(x, y));
                sum += val as u32;
                if val == 128 {
                    count_128 += 1;
                } else if val == 129 {
                    count_129 += 1;
                }
            }
        }
        assert_eq!(count_128, 32);
        assert_eq!(count_129, 32);
        assert_eq!(sum, 32 * 128 + 32 * 129);

        // Fractional highlight level: 254.5 / 255.0 should dither equally between 254 and 255
        let v = 254.5 / 255.0;
        let mut sum_hl = 0u32;
        let mut count_254 = 0;
        let mut count_255 = 0;
        for y in 0..8 {
            for x in 0..8 {
                let val = enc(v, bayer_dither_offset(x, y));
                sum_hl += val as u32;
                if val == 254 {
                    count_254 += 1;
                } else if val == 255 {
                    count_255 += 1;
                }
            }
        }
        assert_eq!(count_254, 32);
        assert_eq!(count_255, 32);
        assert_eq!(sum_hl, 32 * 254 + 32 * 255);
    }
}
