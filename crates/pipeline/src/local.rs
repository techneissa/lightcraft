//! Scene-linear preparation: white balance + exposure, and the spatial planes the per-pixel stage
//! needs (edge-aware base layer for highlights/shadows, clarity/texture bands, dehaze veil),
//! backed by `craft_develop::local`.

use std::sync::Arc;

use lightcraft_color::Xy;
use lightcraft_develop::{DevelopSettings, Process};
use lightcraft_raster::blur::gaussian;
use lightcraft_raster::{Plane, Rgb32f, par_join};

use crate::geometry::{Frame, ViewWindow};
use crate::{Plan, Prepared, Quality, SourceInfo, for_rows, masks, timed};

// Fork (`fork/slider-strength.md`): `sharpen_sigma(radius, detail_scale)` is the process V3 sharpening band at the
// Radius slider's scale (`SHARPEN_RADIUS_SCALE`), and `nr_keep` is Noise Reduction Contrast; upstream's #757
// pixel sharpening (`SharpenKey`, `sharpen_gain`, `SHARPEN_SIGMA_MIN` / `MAX`) is not taken.
pub use craft_develop::local::{
    AIRLIGHT_STEP, BASE_COARSE_STEP, BASE_DETAIL, BASE_DETAIL_MAX, BASE_EPS, BaseKey, CHROMA_SIGMA, CLARITY_EPS, NRC_SAMPLES, NrColor, NrLum,
    NrcNoise, NrcParams, NrcPass, SHARPEN_RADIUS_SCALE, airlight_of, base_detail_radius, dark_of, detail_scale, fit_nonneg_line, guided_fast_step,
    log_lum, nr_keep, plane_at, sharpen_sigma, texture_sigma,
};

/// White balance (relative to the source's as-shot white) and exposure, in place.
pub fn scene_linear_pre(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings) {
    wb_gain(img, info, s, 2f32.powf(s.light.exposure as f32), false);
}

/// White balance only (exposure is applied by the per-pixel stage, see [`crate::Prepared`]).
pub fn white_balance(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings) {
    wb_gain(img, info, s, 1.0, false);
}

/// Keep the negative half of the sensor noise until the joint colour filter has averaged it.
pub(crate) fn white_balance_for_nr(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings, retain_signed: bool) {
    if retain_signed {
        wb_gain(img, info, s, 1.0, true);
    } else {
        white_balance(img, info, s);
    }
}

/// The colour filter operates on signed samples, but stages after it still take nonnegative RGB.
pub(crate) fn clamp_after_nr(img: &mut Rgb32f) {
    let w = img.width;
    crate::for_rows(&mut img.data, w, |_, row| {
        for p in row {
            *p = p.map(|v| v.max(0.0));
        }
    });
}

fn wb_gain(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings, gain: f32, retain_signed: bool) {
    let m = wb_matrix_for(info, s);
    let w = img.width;
    crate::for_rows(&mut img.data, w, |_, row| {
        for p in row.iter_mut() {
            let mut c = *p;
            if let Some(m) = &m {
                c = [
                    m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
                    m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
                    m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
                ];
            }
            *p = if retain_signed { c.map(|v| v * gain) } else { c.map(|v| (v * gain).max(0.0)) };
        }
    });
}

/// Whether `s` uses the checked Bradford white-balance adaptation (`Process::V10` on) instead
/// of the legacy matrix (V1 to V9, which stay frozen).
pub fn checked_wb(s: &DevelopSettings) -> bool {
    craft_develop::local::checked_wb(&crate::bridge::to_craft_settings(s))
}

/// Whether Bradford white balance bounds the cone responses before adapting the white point.
pub(crate) fn smooth_wb_tint(s: &DevelopSettings) -> bool {
    s.process.process() >= Process::V26
}

/// The white-balance matrix (linear Rec.2020) for the settings, or `None` when the as-shot white
/// is kept.
pub fn wb_matrix_for(info: &SourceInfo, s: &DevelopSettings) -> Option<[[f32; 3]; 3]> {
    let rebalance = |target: craft_color_transform::Xy| {
        let cc = info.camera_color.as_deref()?;
        lightcraft_raw::color::rebalance(&cc.tags, cc.developed_for, crate::bridge::from_craft_xy(target)).map(crate::bridge::to_craft_mat3)
    };
    let cb: Option<&dyn Fn(craft_color_transform::Xy) -> Option<craft_color_transform::Mat3>> =
        (info.camera_color.is_some() && info.raw && !info.relative_wb).then_some(&rebalance);
    let source = crate::bridge::to_craft_wb_source_for(info, s);
    let settings = crate::bridge::to_craft_settings(s);
    if smooth_wb_tint(s) {
        craft_develop::local::wb_matrix_for_with_smooth_tint(&source, &settings, cb)
    } else {
        craft_develop::local::wb_matrix_for_with(&source, &settings, cb)
    }
}

pub fn effective_wb(info: &SourceInfo, s: &DevelopSettings) -> (f64, f64) {
    craft_develop::local::effective_wb(&crate::bridge::to_craft_wb_source_for(info, s), &crate::bridge::to_craft_settings(s))
}

pub fn legacy_white(temp: f64, tint: f64, as_shot: (f64, f64)) -> Option<Xy> {
    craft_develop::local::legacy_white(temp, tint, as_shot).map(crate::bridge::from_craft_xy)
}

pub fn legacy_to_kelvin(temp: f64, tint: f64, as_shot: (f64, f64)) -> (f64, f64) {
    craft_develop::local::legacy_to_kelvin(temp, tint, as_shot)
}

pub fn kelvin_to_legacy(temp: f64, tint: f64, as_shot: (f64, f64)) -> Option<(f64, f64)> {
    craft_develop::local::kelvin_to_legacy(temp, tint, as_shot)
}

/// Move the white balance of `d`, a photo leaving macOS Colour for a source edited on the relative scale, off the
/// Kelvin scale: a white set in Kelvin against macOS's as-shot white `as_shot` becomes the relative white that renders
/// the same ([`kelvin_to_legacy`]; a preset becomes that Custom value, Auto keeps its mode). As Shot, and values already
/// on the relative scale (never edited on macOS Colour), are left as they are.
pub fn leave_kelvin(d: &mut DevelopSettings, as_shot: (f64, f64)) {
    use lightcraft_develop::{WbMode, WbScale};
    if d.wb.scale != WbScale::Kelvin || d.wb.mode == WbMode::AsShot {
        return;
    }
    let (t, tint) = d.wb.mode.preset().unwrap_or((d.wb.temp, d.wb.tint));
    // nowhere to go (a non-finite value, an as-shot white outside the plane): leave it
    let Some((t, tint)) = kelvin_to_legacy(t, tint, as_shot) else { return };
    d.wb.temp = t;
    d.wb.tint = tint;
    if d.wb.mode != WbMode::Auto {
        d.wb.mode = WbMode::Custom;
    }
    d.wb.scale = WbScale::Legacy;
}

pub fn normalize_wb(d: &mut DevelopSettings, info: &SourceInfo) {
    let mut craft = crate::bridge::to_craft_settings(d);
    craft_develop::local::normalize_wb(&mut craft, &crate::bridge::to_craft_wb_source(info));
    d.wb.mode = crate::bridge::from_craft_wb_mode(craft.wb.mode);
    d.wb.temp = craft.wb.temp;
    d.wb.tint = craft.wb.tint;
    d.wb.scale = crate::bridge::from_craft_wb_scale(craft.wb.scale);
}

pub fn guided(p: &Plane, sigma: f32, eps: f32) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::guided(&crate::bridge::to_craft_plane(p), sigma, eps))
}

pub fn guided_fast(p: &Plane, sigma: f32, eps: f32) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::guided_fast(&crate::bridge::to_craft_plane(p), sigma, eps))
}

pub fn median_hv(p: &Plane, r: usize) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::median_hv(&crate::bridge::to_craft_plane(p), r))
}

pub fn tone_base_detail(s: &DevelopSettings, px_per_long: f64) -> usize {
    craft_develop::local::tone_base_detail(&crate::bridge::to_craft_settings(s), px_per_long)
}

pub fn tone_base(l: &Plane, sigma: f32, detail: usize, keeps_gaps: bool) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::tone_base(&crate::bridge::to_craft_plane(l), sigma, detail, keeps_gaps))
}

pub fn detail_free(l: &Plane, r: usize) -> Plane {
    crate::bridge::from_craft_plane(craft_develop::local::detail_free(&crate::bridge::to_craft_plane(l), r))
}

pub fn nr_params(s: &DevelopSettings, scale: f32) -> (Option<NrLum>, Option<NrColor>) {
    craft_develop::local::nr_params(&crate::bridge::to_craft_settings(s), scale)
}

/// Luminance noise reduction with its Contrast ([`nr_keep`], the fork's).
///
/// The guide is the log luminance of the pixel clamped to black, and a pixel whose luminance is at
/// or below zero keeps a gain of 1: both only matter for the signed samples process V19 keeps for
/// joint colour noise reduction (`Plan::signed_nr`). On nonnegative pixels (every process before
/// V19, and V19 without joint RAW colour noise reduction) this is the shared developer's filter
/// ([`apply_nr`]), bit for bit. With the signed log luminance as the guide, a pixel at or below zero
/// read as about 21 stops below black (a pixel just above zero almost as far), the filter pulled it
/// toward its neighbours, and a gain of many stops multiplied whatever channel was positive into a
/// bright speck (#2598).
fn apply_luminance(img: &mut Rgb32f, nr: NrLum) {
    let w = img.width;
    let l = img.map(|p| log_lum(p.map(|v| v.max(0.0))));
    let f = guided(&l, nr.sigma, nr.eps);
    crate::for_rows(&mut img.data, w, |y, row| {
        for (x, p) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let change = f.data[i] - l.data[i];
            let d = change * (1.0 - nr_keep(nr.contrast, change)) * nr.k;
            let g = d.exp2();
            // (no gain where the signed luminance is at or below zero: there is no level to move)
            if lightcraft_color::luminance_2020(*p) > 0.0 {
                *p = p.map(|v| v * g);
            }
        }
    });
}
pub fn denoise(img: &mut Rgb32f, s: &DevelopSettings, scale: f32, colour_noise: Option<&crate::nrc_joint::JointNoise>) {
    // The shared developer's blend with its luminance step here ([`apply_luminance`]: the same filter, which also
    // keeps V19's signed samples from turning into specks), then its colour step, unchanged, including joint colour NR.
    let (lum, _) = nr_params(s, scale);
    if let Some(nr) = lum {
        apply_luminance(img, nr);
    }
    let mut rest = s.clone();
    rest.detail.nr_luminance = 0.0;
    let mut craft = crate::bridge::take_craft_rgb32f(img);
    craft_develop::local::denoise(&mut craft, &crate::bridge::to_craft_settings(&rest), scale, colour_noise);
    crate::bridge::put_craft_rgb32f(img, craft);
}

/// Luminance noise reduction for the colour-noise model ([`apply_luminance`]).
pub(crate) fn apply_luminance_nr(img: &mut Rgb32f, lum: Option<NrLum>) {
    if let Some(nr) = lum {
        apply_luminance(img, nr);
    }
}
pub fn apply_nr(img: &mut Rgb32f, lum: Option<NrLum>, col: Option<NrColor>) {
    let mut craft = crate::bridge::take_craft_rgb32f(img);
    craft_develop::local::apply_nr(&mut craft, lum, col);
    crate::bridge::put_craft_rgb32f(img, craft);
}

pub fn nrc_params(s: &DevelopSettings, scale: f32) -> Option<NrcParams> {
    craft_develop::local::nrc_params(&crate::bridge::to_craft_settings(s), scale)
}

pub fn joint_colour_nr(s: &DevelopSettings) -> bool {
    craft_develop::local::joint_colour_nr(&crate::bridge::to_craft_settings(s))
}

#[derive(Clone, Default)]
pub(crate) struct Planes {
    pub key: u64,
    pub pre_nr: u64,
    pub log_l: Option<Arc<Plane>>,
    pub base: Option<(BaseKey, Arc<Plane>)>,
    pub clarity: Option<(u32, Arc<Plane>)>,
    pub texture: Option<(u32, Arc<Plane>)>,
    /// Process V3: the sharpening band, blurred at the Radius slider's scale.
    pub sharpen: Option<(u32, Arc<Plane>)>,
    pub dark: Option<(u32, Arc<Plane>, f32)>,
    pub chroma: Option<(u32, Arc<Rgb32f>)>,
}

impl Planes {
    pub fn for_other_nr(self) -> Planes {
        Planes { key: 0, pre_nr: self.pre_nr, log_l: None, texture: None, sharpen: None, ..self }
    }
}

pub fn base_keeps_gaps(s: &DevelopSettings) -> bool {
    craft_develop::local::base_keeps_gaps(&crate::bridge::to_craft_settings(s))
}

pub fn base_key(s: &DevelopSettings, sigma: f32, detail: usize) -> BaseKey {
    craft_develop::local::base_key(&crate::bridge::to_craft_settings(s), sigma, detail)
}

/// Radii (px) of the spatial planes the settings need (`None` = not needed).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlaneSigmas {
    /// Edge-aware base for highlights/shadows ([`tone_base`]: fast guided filter, [`BASE_EPS`]; from
    /// process V2 of a median at [`BASE_DETAIL`], from V8 of a detail-free plane), or with
    /// `base_gaussian` the Gaussian neighbourhood Lightroom's Highlights / Shadows read on Apple
    /// ProRAW ([`crate::proraw::LR_CONTEXT_SIGMA`]).
    pub base: Option<f32>,
    pub base_gaussian: bool,
    /// Median radius (px) of that base ([`tone_base_detail`]: 0 under V1).
    pub base_detail: usize,
    /// Clarity band (fast guided filter, [`CLARITY_EPS`]).
    pub clarity: Option<f32>,
    /// Texture / sharpening band (Gaussian).
    pub texture: Option<f32>,
    /// Sharpening blur (exact Gaussian, see [`sharpen_sigma`]).
    pub sharpen: Option<f32>,
    /// Dehaze dark channel (Gaussian).
    pub dark: Option<f32>,
    /// Chromaticity blur for local Moiré / colour noise (Gaussian).
    pub chroma: Option<f32>,
}

impl PlaneSigmas {
    /// The [`BaseKey`] of the base plane of `s`: its σ, negated for the Gaussian kind.
    pub fn base_key(&self, s: &DevelopSettings) -> Option<BaseKey> {
        self.base.map(|sg| base_key(s, if self.base_gaussian { -sg } else { sg }, self.base_detail))
    }
}

/// The planes `s` needs at `px_per_long` output pixels per long edge; `detail_scale`: output pixels per original
/// pixel ([`detail_scale`]), which sets the process V3 sharpening band. A mask that does not render
/// ([`lightcraft_develop::Mask::renders`]: hidden, empty, or an AI part still being found) asks for no plane.
/// `lr_tone`: the tone sliders run as Lightroom applies them on Apple ProRAW ([`crate::proraw::active`]).
pub fn plane_sigmas(s: &DevelopSettings, px_per_long: f64, detail_scale: f32, q: Quality, lr_tone: bool) -> PlaneSigmas {
    let mut craft = crate::bridge::to_craft_settings(s);
    if s.masks.iter().any(|m| !m.renders()) {
        let mut renders = s.masks.iter().map(|m| m.renders());
        craft.masks.retain(|_| renders.next().unwrap_or(true));
    }
    let inner = craft_develop::local::plane_sigmas(&craft, px_per_long, detail_scale, crate::bridge::to_craft_quality(q));
    let base = if lr_tone && inner.base.is_some() { Some((crate::proraw::LR_CONTEXT_SIGMA * px_per_long as f32).max(1.0)) } else { inner.base };
    PlaneSigmas {
        base,
        base_gaussian: lr_tone,
        base_detail: if lr_tone { 0 } else { inner.base_detail },
        clarity: inner.clarity,
        texture: inner.texture,
        sharpen: inner.sharpen,
        dark: inner.dark,
        chroma: inner.chroma,
    }
}

/// What [`prepare`] reads of a render (fork: a measurement on a proxy has no [`Plan`], `recolor::measure`).
pub(crate) struct PrepareFrom<'a> {
    pub s: &'a DevelopSettings,
    pub frame: &'a Frame,
    pub px_per_long: f64,
    pub detail_scale: f32,
    pub lr_tone: bool,
    pub frame_context: Option<&'a Plane>,
    pub mattes: Option<&'a Arc<masks::Mattes>>,
    pub depth: Option<&'a lightcraft_relight::Field>,
}

impl<'a> From<&'a Plan<'_>> for PrepareFrom<'a> {
    fn from(p: &'a Plan<'_>) -> Self {
        PrepareFrom {
            s: &p.settings,
            frame: &p.frame,
            px_per_long: p.px_per_long,
            detail_scale: p.detail_scale,
            lr_tone: p.lr_tone,
            frame_context: p.frame_context.as_ref(),
            mattes: p.mattes.as_ref(),
            depth: p.depth.as_ref().map(|d| d.field.as_ref()),
        }
    }
}

/// The spatial planes the per-pixel stage needs for `img` (white-balanced, before exposure),
/// reusing whatever `planes` already holds for it. Missing planes are computed side by side (each
/// one alone scales poorly: the guided filters work on small subsampled grids). On Apple ProRAW a
/// windowed render reads Highlights / Shadows' neighbourhood from the whole frame
/// ([`Plan::frame_context`]).
///
/// `alphas`: the masks kept from the view's last render, and the keys they are found by.
pub(crate) fn prepare(
    img: Arc<Rgb32f>,
    from: &PrepareFrom<'_>,
    q: Quality,
    planes: &mut Planes,
    alphas: (&mut masks::AlphaCache, masks::AlphaKeys),
) -> Prepared {
    let PrepareFrom { s, frame, px_per_long, mattes, depth, .. } = *from;
    let log_l = planes.log_l.get_or_insert_with(|| Arc::new(timed("log_l", || img.map(log_lum)))).clone();
    let sigmas = plane_sigmas(s, px_per_long, from.detail_scale, q, from.lr_tone);
    let base_key = sigmas.base_key(s);
    let PlaneSigmas {
        base: base_sigma,
        base_gaussian,
        base_detail,
        clarity: clarity_sigma,
        texture: texture_sigma,
        sharpen: sharpen_sigma,
        dark: dark_sigma,
        chroma: chroma_sigma,
    } = sigmas;
    let whole = from.frame_context.zip(frame.view).filter(|_| base_gaussian);

    let Planes { base: sb, clarity: sc, texture: st, sharpen: ssh, dark: sd, chroma: sch, .. } = planes;
    let chroma_blur = chroma_sigma.map(|sg| match sch {
        Some((k, c)) if *k == sg.to_bits() => c.clone(),
        _ => {
            let c = timed("chroma", || Arc::new(gaussian(&img.map(masks::chromaticity), sg)));
            *sch = Some((sg.to_bits(), c.clone()));
            c
        }
    });
    let l = &log_l;
    let (base, (clarity_blur, (texture_blur, (sharpen_blur, dark)))) = par_join(
        || {
            base_sigma.zip(base_key).map(|(sg, key)| {
                plane_at(sb, key, || {
                    timed("base", || match whole {
                        Some((ctx, view)) => context_window(ctx, view, img.width, img.height),
                        None if base_gaussian => gaussian(l, sg),
                        None => tone_base(l, sg, base_detail, base_keeps_gaps(s)),
                    })
                })
            })
        },
        || {
            par_join(
                || clarity_sigma.map(|sg| plane_at(sc, sg.to_bits(), || timed("clarity", || guided_fast(l, sg, CLARITY_EPS)))),
                || {
                    par_join(
                        || texture_sigma.map(|sg| plane_at(st, sg.to_bits(), || timed("texture", || gaussian(l, sg)))),
                        || {
                            par_join(
                                || sharpen_sigma.map(|sg| plane_at(ssh, sg.to_bits(), || timed("sharpen", || gaussian(l, sg)))),
                                || {
                                    dark_sigma.map(|sg| match sd {
                                        Some((k, d, air)) if *k == sg.to_bits() => (d.clone(), *air),
                                        _ => {
                                            let d = timed("dehaze", || Arc::new(gaussian(&img.map(dark_of), sg)));
                                            let air = airlight(&d);
                                            *sd = Some((sg.to_bits(), d.clone(), air));
                                            (d, air)
                                        }
                                    })
                                },
                            )
                        },
                    )
                },
            )
        },
    );
    let base = base.unwrap_or_else(|| log_l.clone());
    let (dark, air) = match dark {
        Some((d, air)) => (Some(d), air),
        None => (None, 1.0),
    };
    let ev = s.light.exposure as f32;
    let (cache, keys) = alphas;
    let masks =
        timed("masks", || masks::evaluate_cached_with_depth(&s.masks, frame, img.width, img.height, &img, &log_l, ev, mattes, depth, keys, cache));
    let (recolor, split) = (Vec::new(), Vec::new());
    Prepared {
        img,
        log_l,
        base,
        clarity_blur,
        texture_blur,
        sharpen_blur,
        dark,
        chroma_blur,
        air,
        hs_range: None,
        masks,
        px_per_long,
        recolor,
        split,
    }
}

/// The airlight of the whole output frame, estimated on a small render of it (`proxy_w` px wide).
pub(crate) fn frame_airlight(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, frame: &Frame, proxy_w: usize, proxy_h: usize) -> f32 {
    let mut img = Rgb32f::clone(&frame_proxy(src, frame, proxy_w, proxy_h));
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    white_balance(&mut img, info, s);
    let sigma = (0.02 * frame.px_per_long(proxy_w)).max(1.0) as f32;
    airlight(&gaussian(&img.map(dark_of), sigma))
}

/// The tonal range of the whole output frame for process V18's Highlights ([`crate::hs_range`]): the base layer's
/// percentiles on a small render of it (`proxy_w` px wide), so that a window, a preview and an export of one photo
/// share it. Before exposure, like [`Prepared::base`](crate::Prepared), and after the same stages before it that
/// change tone: Convert Negative when it is on, the camera's local tone mapping when it is on, then the white balance (as
/// `lin_cpu`).
///
/// Cached on what it depends on (the source, frame and proxy size, the process, the base layer's detail settings, the
/// white balance, the local tone map and Convert Negative), so the renders of one slider drag measure it once (review on #4100).
pub(crate) fn frame_range(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    frame: &Frame,
    proxy_w: usize,
    proxy_h: usize,
) -> Option<crate::hs_range::FrameRange> {
    type Key = (u64, Frame, usize, usize, lightcraft_develop::Process, usize, bool, Option<[[u32; 3]; 3]>, Option<usize>, Option<String>);
    type Entry = (Key, Option<crate::hs_range::FrameRange>);
    static CACHE: std::sync::Mutex<Vec<Entry>> = std::sync::Mutex::new(Vec::new());
    let ppl = frame.px_per_long(proxy_w);
    let local_tone = info.local_tone.as_ref().filter(|_| crate::local_tone::enabled(info, s)).map(|lt| Arc::as_ptr(lt) as usize);
    let key: Key = (
        crate::optics::fingerprint(src),
        frame.clone(),
        proxy_w,
        proxy_h,
        s.process.process(),
        tone_base_detail(s, ppl),
        base_keeps_gaps(s),
        wb_matrix_for(info, s).map(|m| m.map(|r| r.map(f32::to_bits))),
        local_tone,
        crate::negative::enabled(s).then(|| format!("{:?}", s.negative)),
    );
    if let Some(e) = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|e| e.0 == key) {
        return e.1;
    }
    let range = frame_range_uncached(src, info, s, frame, proxy_w, proxy_h);
    let mut c = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    c.push((key, range));
    if c.len() > FRAME_RANGES_KEPT {
        c.remove(0);
    }
    range
}

/// How many frame ranges [`frame_range`] keeps (a few bytes each).
const FRAME_RANGES_KEPT: usize = 16;

/// [`frame_range`], measured.
fn frame_range_uncached(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    frame: &Frame,
    proxy_w: usize,
    proxy_h: usize,
) -> Option<crate::hs_range::FrameRange> {
    let mut img = Rgb32f::clone(&frame_proxy(src, frame, proxy_w, proxy_h));
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    crate::local_tone::apply_in(&mut img, info, s, frame);
    white_balance(&mut img, info, s);
    let ppl = frame.px_per_long(proxy_w);
    let base = tone_base(&img.map(log_lum), (0.015 * ppl as f32).max(1.0), tone_base_detail(s, ppl), base_keeps_gaps(s));
    crate::hs_range::FrameRange::of(&base.data, 0.0)
}

/// The whole output frame's neighbourhood for Lightroom's Highlights / Shadows on Apple ProRAW
/// (log luminance blurred by [`crate::proraw::LR_CONTEXT_SIGMA`] of the long edge, as the base plane
/// of a whole render), estimated on a small render of it (`proxy_w` × `proxy_h`): its σ spans far
/// more than a zoomed window holds, so a windowed render reads it from here ([`context_window`]).
pub(crate) fn frame_context(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, frame: &Frame, proxy_w: usize, proxy_h: usize) -> Plane {
    let mut img = Rgb32f::clone(&frame_proxy(src, frame, proxy_w, proxy_h));
    // (the positive of a negative, as the render it stands in for sees it)
    crate::negative::apply_in(&mut img, s, Some(frame));
    // (with the camera's local tone mapping, as the whole render's source has it)
    crate::local_tone::apply_in(&mut img, info, s, frame);
    white_balance(&mut img, info, s);
    let sigma = (crate::proraw::LR_CONTEXT_SIGMA as f64 * frame.px_per_long(proxy_w)).max(1.0) as f32;
    gaussian(&img.map(log_lum), sigma)
}

/// [`frame_context`] at the pixels of a `w` × `h` window at `view` of the whole output (bilinear,
/// clamped to the frame).
pub fn context_window(ctx: &Plane, view: ViewWindow, w: usize, h: usize) -> Plane {
    let (cw, ch) = (ctx.width, ctx.height);
    if cw == 0 || ch == 0 || ctx.data.len() < cw * ch {
        return Plane { width: w, height: h, data: vec![0.0; w * h] };
    }
    let (kx, ky) = (cw as f64 / view.full_w.max(1.0), ch as f64 / view.full_h.max(1.0));
    // proxy coordinate of a window pixel: its integer part and fraction
    let at = |o: f64, i: usize, k: f64, n: usize| {
        let f = ((o + i as f64 + 0.5) * k - 0.5).clamp(0.0, (n - 1) as f64);
        let i0 = (f as usize).min(n - 1);
        (i0, (i0 + 1).min(n - 1), (f - i0 as f64) as f32)
    };
    let cols: Vec<(usize, usize, f32)> = (0..w).map(|x| at(view.x, x, kx, cw)).collect();
    let mut data = vec![0.0f32; w * h];
    let px = |r: usize, c: usize| ctx.data.get(r * cw + c).copied().unwrap_or(0.0);
    for_rows(&mut data, w, |y, row| {
        let (y0, y1, ty) = at(view.y, y, ky, ch);
        for (o, &(x0, x1, tx)) in row.iter_mut().zip(&cols) {
            let top = px(y0, x0) + (px(y0, x1) - px(y0, x0)) * tx;
            let bottom = px(y1, x0) + (px(y1, x1) - px(y1, x0)) * tx;
            *o = top + (bottom - top) * ty;
        }
    });
    Plane { width: w, height: h, data }
}

/// How many airlight proxies [`frame_proxy`] keeps (one per photo and frame being zoomed into; each ≤ 1.8 MB).
const FRAME_PROXIES_KEPT: usize = 4;

/// `frame.sample(src, w, h)`, kept for the last few (source, frame, size): sampling a 64 MP original down to the
/// airlight proxy reads all of it (~190 ms of CPU), and every window of a zoomed view with Dehaze asked for it again,
/// on each pan and slider tick. The proxy is taken before white balance, so a WB change still hits.
pub(crate) fn frame_proxy(src: &Rgb32f, frame: &Frame, w: usize, h: usize) -> Arc<Rgb32f> {
    type Entry = (u64, Frame, usize, usize, Arc<Rgb32f>);
    static CACHE: std::sync::Mutex<Vec<Entry>> = std::sync::Mutex::new(Vec::new());
    let key = crate::optics::fingerprint(src);
    let found = |c: &[Entry]| c.iter().find(|e| e.0 == key && e.1 == *frame && (e.2, e.3) == (w, h)).map(|e| e.4.clone());
    if let Some(img) = found(&CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)) {
        return img;
    }
    let img = Arc::new(frame.sample(src, w, h));
    let mut c = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    c.push((key, frame.clone(), w, h, img.clone()));
    if c.len() > FRAME_PROXIES_KEPT {
        c.remove(0);
    }
    img
}

/// Airlight estimate: bright end of the dark channel.
pub fn airlight(dark: &Plane) -> f32 {
    craft_develop::local::airlight(&crate::bridge::to_craft_plane(dark))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Highlights' range is measured on the tones it adjusts: with the camera's local tone mapping on, the range proxy
    /// gets the same gain as the render before its base (review on #4100).
    #[test]
    fn the_range_is_measured_after_the_local_tone_map() {
        use lightcraft_develop::{DevelopSettings, Process};
        use lightcraft_raw::gaintable::{GainTableMap, SourcePlacement};
        let src = Rgb32f::from_fn(192, 128, |x, y| {
            let t = 0.02 + 0.2 * ((x * 5 + y * 3) % 192) as f32 / 192.0;
            [t, t, t]
        });
        // a gain rising from 1 at the left of the frame to 4 at the right
        let local_tone = crate::local_tone::LocalTone {
            map: GainTableMap {
                points_v: 1,
                points_h: 2,
                points_n: 1,
                spacing_v: 1.0,
                spacing_h: 1.0,
                origin_v: 0.0,
                origin_h: 0.0,
                weights: [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0, 0.0],
                gamma: 1.0,
                gains: vec![1.0, 4.0],
            },
            placement: SourcePlacement { rect: [0.0, 0.0, 1.0, 1.0], orientation: lightcraft_geom::Orientation::Normal },
        };
        let info = SourceInfo { raw: true, local_tone: Some(Arc::new(local_tone)), ..Default::default() };
        let mut s = DevelopSettings { process: Process::V18.version(), ..Default::default() };
        s.light.highlights = -60.0;
        let range = |on: bool| {
            let mut s = s.clone();
            s.profile.camera_local_tone = on;
            let frame = crate::frame_for(&src, &info, &s, true);
            frame_range(&src, &info, &s, &frame, 96, 64).expect("a range")
        };
        let (off, on) = (range(false), range(true));
        // the brightened right lifts the top of the range by up to log2(4) = 2 stops, the dark end by less
        assert!(on.hi - off.hi > 1.0, "{off:?} -> {on:?}");
        assert!(on.hi - off.hi > on.lo - off.lo, "{off:?} -> {on:?}");
    }

    /// The cached frame range is always the one the settings would measure: a white balance or crop change measures
    /// again, an exposure change (which the range does not depend on) reuses it.
    #[test]
    fn the_cached_range_follows_what_it_depends_on() {
        use lightcraft_develop::{DevelopSettings, Process};
        let src = Rgb32f::from_fn(192, 128, |x, y| {
            let t = 0.01 + 0.4 * ((x * 7 + y * 5) % 192) as f32 / 192.0;
            [t, t * 0.8, t * 0.5]
        });
        let info = SourceInfo { raw: true, ..Default::default() };
        let base = DevelopSettings { process: Process::V18.version(), ..Default::default() };
        let mut variants = vec![base.clone()];
        for change in [
            (|s: &mut DevelopSettings| s.light.exposure = 1.5) as fn(&mut DevelopSettings),
            |s| s.wb.temp = 3200.0,
            |s| s.wb.tint = 40.0,
            |s| s.crop.flip_h = true,
        ] {
            let mut s = base.clone();
            change(&mut s);
            variants.push(s);
        }
        for s in variants.iter().chain(variants.iter()) {
            let frame = crate::frame_for(&src, &info, s, true);
            assert_eq!(frame_range(&src, &info, s, &frame, 96, 64), frame_range_uncached(&src, &info, s, &frame, 96, 64));
        }
    }

    /// A zoomed window of a converted negative estimates the airlight from the positive, as the
    /// whole-frame render it stands in for does.
    #[test]
    fn the_airlight_proxy_of_a_negative_is_the_positive() {
        let info = SourceInfo::default();
        let scan = Rgb32f::from_fn(300, 200, |x, _| {
            let t = 0.08 + 0.5 * x as f32 / 300.0;
            [t, t * 0.6, t * 0.3]
        });
        let mut s = DevelopSettings::default();
        let frame = crate::frame_for(&scan, &info, &s, true);
        let plain = frame_airlight(&scan, &info, &s, &frame, 48, 32);
        s.negative.enabled = true;
        let converted = frame_airlight(&scan, &info, &s, &frame, 48, 32);
        let mut positive = frame.sample(&scan, 48, 32);
        crate::negative::apply_in(&mut positive, &s, Some(&frame));
        white_balance(&mut positive, &info, &s);
        let want = airlight(&gaussian(&positive.map(dark_of), (0.02 * frame.px_per_long(48)).max(1.0) as f32));
        assert_eq!(converted.to_bits(), want.to_bits());
        assert_ne!(converted.to_bits(), plain.to_bits());
    }

    /// The frame context of a converted negative is read from the positive, as the whole-frame
    /// render it stands in for does.
    #[test]
    fn the_context_proxy_of_a_negative_is_the_positive() {
        let info = SourceInfo::default();
        let scan = Rgb32f::from_fn(300, 200, |x, _| {
            let t = 0.08 + 0.5 * x as f32 / 300.0;
            [t, t * 0.6, t * 0.3]
        });
        let mut s = DevelopSettings::default();
        let frame = crate::frame_for(&scan, &info, &s, true);
        let plain = frame_context(&scan, &info, &s, &frame, 48, 32);
        s.negative.enabled = true;
        let converted = frame_context(&scan, &info, &s, &frame, 48, 32);
        let mut positive = frame.sample(&scan, 48, 32);
        crate::negative::apply_in(&mut positive, &s, Some(&frame));
        white_balance(&mut positive, &info, &s);
        let want = gaussian(&positive.map(log_lum), (crate::proraw::LR_CONTEXT_SIGMA as f64 * frame.px_per_long(48)).max(1.0) as f32);
        assert!(converted.data.iter().zip(&want.data).all(|(a, b)| a.to_bits() == b.to_bits()));
        assert!(converted.data.iter().zip(&plain.data).any(|(a, b)| a.to_bits() != b.to_bits()));
    }
}
