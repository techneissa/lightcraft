//! The LightCraft develop pipeline (CPU reference implementation).
//!
//! Input: a scene-referred, linear Rec.2020 source image (already EXIF-oriented) at any resolution
//! (full size or a proxy), plus [`DevelopSettings`]. Output: a display-encoded sRGB image at the
//! requested size, and its histogram.
//!
//! Stage order (see `docs/pipeline.md`):
//! 1. geometry — user orientation, lens corrections (distortion, CA, vignetting), perspective, crop +
//!    straighten, flips; one resample at output resolution; then defringe
//! 2. scene-linear — Convert Negative (a film scan to a positive, [`negative`]), white balance, exposure, dehaze, local tone (highlights/shadows), texture,
//!    clarity, local adjustments (masks)
//! 3. tone map — contrast / whites / blacks filmic curve on luminance, highlight desaturation
//! 4. colour — colour mixer, Point Color, vibrance, saturation, local hue, B&W, colour grading (OkLCh)
//! 5. display — gamut map to the output space (sRGB unless [`RenderRequest::space`] says otherwise), encode, tone curves (parametric + point), vignette, grain
//!    (from process V18 the colour mixer, then the tone curves and Whites, run between 3 and 4 instead:
//!    [`mixer_stage`], [`curve_stage`])
//!
//! Spatial parameters are specified relative to the image's long edge, so a 400 px preview and a
//! 60 MP export look alike.
//!
//! Exposure is a gain, so the spatial stages run on the un-exposed image and the per-pixel stage
//! applies it (filters on log luminance are shift-equivariant: identical result). With
//! [`render_cached`] each stage's output is reused while its inputs are unchanged ([`StageCache`]):
//! dragging a tone, colour or exposure slider re-runs only the per-pixel stage.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod auto;
pub mod blemish;
mod bridge;
pub mod color_table;
pub mod colorops;
pub mod crystal;
pub mod cull;
pub mod curve;
pub mod curve_input;
pub mod curve_stage;
pub mod decontam;
#[rustfmt::skip]
mod curve_stage_model;
pub mod default_tone;
#[rustfmt::skip]
mod default_tone_model;
pub mod dust;
pub mod find;
pub mod finish;
pub mod geometry;
pub mod grading_stage;
#[rustfmt::skip]
mod grading_stage_model;
pub mod hs_range;
pub mod imported;
pub mod learned_fill;
mod learned_resample;
pub mod lens_blur;
pub mod light_v3;
// generated (`light_v3_params.rs`), kept in its own compact layout
#[rustfmt::skip]
pub mod light_v3_params;
pub mod color_match;
pub mod color_swap;
pub mod keep_color;
pub mod local;
pub mod local_tone;
pub mod lut;
pub mod mask_space;
pub mod masks;
pub mod mixer_stage;
#[rustfmt::skip]
mod mixer_stage_model;
pub mod negative;
pub mod nrc_joint;
pub mod official_stages;
pub mod optics;
pub mod output;
pub mod profiles;
pub mod proraw;
pub mod recolor;
pub mod redeye;
/// Fork (issue #288, `fork/relight.md`): Relight's light in the render.
pub mod relight;
mod relight_drawn;
pub mod relight_sky;
pub mod reshape_step;
pub mod residual_look;
pub mod retouch_effect;
pub mod retouch_step;
// fork: `fork/perf-portrait-draft.md`
pub mod kept_budget;
pub mod spot_area;
pub mod spot_lasso;
pub mod spots;
pub mod spots_keep;
pub mod spots_learned;
pub mod spots_scale;
pub mod straighten;
pub mod tone;
pub mod transform;
pub mod upright;
pub mod visualize;

pub use curve::{PARAM_AMOUNTS, PARAM_LUT, ParametricCurve};
pub use curve_stage::ParametricGraph;
pub use output::{DeepImage, DeepSamples, DisplaySpace, OutputDepth, OutputSpace, OutputTrc, Proof, ProofLut, proof_profile, register_proof_profile};
pub use visualize::{MaskView, Overlay};

use lightcraft_develop::DevelopSettings;
use std::any::Any;
use std::borrow::Cow;
use std::sync::{Arc, Mutex, Weak};

use lightcraft_raster::{Histogram, Plane, Rgb32f, Rgba8, par_rows};

pub use tone::ToneMap;

/// A raw source's own colour model, for white balance: like Lightroom, a white balance
/// re-evaluates the camera's colour matrices at the chosen white (camera-space white balance, DNG
/// spec ch. 6) instead of adapting the as-shot rendering ([`local::wb_matrix_for`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CameraColor {
    /// The file's colour tags (its profile look left out: it is applied at load).
    pub tags: lightcraft_raw::ColorData,
    /// The white the source pixels were developed for.
    pub developed_for: lightcraft_color::Xy,
}

impl CameraColor {
    /// Retained camera model and heap tables, including spare vector capacity. Charge shared
    /// models conservatively to each cached source so independent decodes cannot evade eviction.
    pub fn bytes(&self) -> usize {
        let p = &self.tags.profile;
        let tables = p
            .hue_sat_map
            .iter()
            .flatten()
            .chain(p.look_table.iter())
            .fold(0_usize, |n, t| n.saturating_add(t.data.capacity().saturating_mul(std::mem::size_of::<[f32; 3]>())));
        std::mem::size_of::<Self>()
            .saturating_add(tables)
            .saturating_add(p.tone_curve.as_ref().map_or(0, |t| t.points.capacity().saturating_mul(std::mem::size_of::<[f32; 2]>())))
            .saturating_add(p.gain_table_map.as_ref().map_or(0, |m| m.gains.capacity().saturating_mul(std::mem::size_of::<f32>())))
            .saturating_add(self.tags.kelvin_presets.as_ref().map_or(0, |p| p.bytes()))
    }
}

/// Facts about the source the settings are interpreted against.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceInfo {
    /// Lens corrections embedded in the file (DNG opcodes), relative to the EXIF-oriented source.
    pub lens: Option<lightcraft_develop::EmbeddedLens>,
    /// Raw sources use absolute Kelvin white balance; rendered sources use a relative scale around
    /// their as-shot white.
    pub raw: bool,
    pub as_shot_temp: f64,
    pub as_shot_tint: f64,
    /// No measured camera illuminant: WB adjustments are relative to the camera's rendered look.
    pub relative_wb: bool,
    /// The Kelvin scale comes from matrices measured for the camera model, not from the file: before those were
    /// used for white balance, this source was edited on the relative scale (6500 K / 0 = as shot), so settings
    /// without a [`lightcraft_develop::WbScale`] are read that way ([`local::legacy_to_kelvin`]).
    pub legacy_relative_wb: bool,
    /// The camera's colour model (raw files with a colour matrix); `None`: white balance adapts
    /// the developed pixels (Bradford, linear Rec.2020).
    pub camera_color: Option<Arc<CameraColor>>,
    pub camera_tone: Option<tone::CameraTone>,
    /// `camera_tone` is an imported DNG camera profile's (`.dcp`) `ProfileToneCurve`: the tone map
    /// then runs per channel in linear ProPhoto RGB, as Adobe applies a profile's curve (DNG SDK
    /// `RefBaselineRGBTone`), instead of on luminance (issue #5147, [`default_tone::rgb_tone`]).
    pub camera_tone_rgb: bool,
    /// The raw is rendered through a camera profile without a tone curve of its own (a DCP without
    /// `ProfileToneCurve`, such as Adobe Standard): from process V18 its base tone is the fitted default curve,
    /// with the scene shifted by this many stops, the camera's measured exposure offset
    /// ([`default_tone`]; 0 for a camera not measured). `None`: the profile has its own curve, or no profile.
    pub default_tone: Option<f32>,
    /// Segmentation mattes stored in the file (DNG semantic masks): AI masks use them.
    pub mattes: Option<Arc<masks::Mattes>>,
    /// The raw's own local tone mapping (DNG `ProfileGainTableMap`), rendered only when the
    /// photo's Profile option asks for it ([`local_tone`]).
    pub local_tone: Option<Arc<local_tone::LocalTone>>,
    /// Apple ProRAW's profile tone curve and the file facts Lightroom's tone chain needs: the one
    /// camera that chain was measured on, so the only source that takes it ([`proraw::active`]).
    pub proraw: Option<Arc<proraw::ProRawTone>>,
    /// Long edge (px) of the original photo, when the source handed to the renderer is a smaller
    /// copy of it (the app's thumbnail and preview levels); `None`: the source is the original.
    /// Noise reduction sizes its radii in the original's pixels ([`Plan::detail_scale`]), so a
    /// preview looks like the full-size render scaled down (issue #960).
    pub native_long: Option<usize>,
    /// The faces (boxes, landmarks, persons, part masks) portrait retouching works on (fork,
    /// `fork/retouch-foundation.md`); `None`: not found yet, or none.
    pub retouch: Option<retouch_step::Faces>,
    /// The raw has no colour matrices of its own, but its camera model has matrices from measured
    /// spectral sensitivities, so the photo's Profile option can start from them instead of the
    /// look fitted to its JPEG (`lightcraft_develop::CameraColour`).
    pub colorimetric: bool,
    /// The photo chose a local camera profile that its source could not use, so it was decoded as Camera Matching: what
    /// the Edit panel says under the Profile picker, for as long as it is so (the panel words and translates it).
    pub colour_note: Option<ColourNote>,
    /// macOS Colour can be offered for this source on this computer: a raw whose Profile option is offered
    /// (`colorimetric`), on a Mac whose raw decoder lists its camera and has not failed to read it.
    pub macos_offered: bool,
    /// The photo chose macOS Colour but this source was decoded as Camera Matching: why. The choice is kept; the Edit
    /// panel says so for as long as it is so.
    pub macos_note: Option<MacosUnavailable>,
    /// Fork (issue #288, `fork/relight.md`): the photo's Relight field (its depth, made once); `None`: not made yet, or
    /// Relight is off.
    pub relight: Option<relight::Input>,
    /// Exact `(w, h)` (px) of the original photo when the source is a smaller copy (so mask
    /// limits match the original export without aspect-ratio rounding, #5527).
    pub native_size: Option<(usize, usize)>,
    /// The imported creative profiles a render can resolve a profile id to: the session's
    /// catalogue as it was when the render job was built ([`imported`]). The render reads an
    /// imported profile's LUT and look only from here, so what the session holds later (another
    /// library, the profile imported again) changes neither the job's pixels nor its cache keys.
    pub profiles: imported::ImportedProfiles,
}

/// Why a photo set to macOS Colour renders as Camera Matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacosUnavailable {
    /// Not a Mac, macOS older than 12, or its raw decoder lacks a setting the recipe needs.
    System,
    /// macOS does not list the camera, or LightCraft has no verified type for its raw format.
    Camera,
    /// macOS reads the raw at a size more than 2 % away from LightCraft's.
    Size,
    /// macOS could not read the raw.
    Unreadable,
    /// AI Denoise is on and the photo's colours could not be carried over to macOS's (too little colour variety, or
    /// the fit did not reproduce macOS's picture): both the plain and the denoised picture use Camera Matching. The
    /// Edit panel's line: "AI Denoise uses Camera Matching colours on this photo".
    Transfer,
}

/// Why a photo cannot use its local camera profile, and so renders as Camera Matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalUnavailable {
    /// No file of that name in the folder (the folder is empty, on another computer, or the file was renamed).
    Missing,
    /// The file is not a usable profile.
    Invalid,
    /// The file is a profile for another camera.
    OtherCamera,
}

/// The permanent note under the Profile picker for a local profile the photo cannot use (the setting stays as it is).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColourNote {
    pub why: LocalUnavailable,
    /// The profile's id (its file name without `.json`), as the photo stores it.
    pub profile: String,
}

impl Default for SourceInfo {
    fn default() -> Self {
        Self {
            raw: false,
            as_shot_temp: 6500.0,
            as_shot_tint: 0.0,
            lens: None,
            relative_wb: false,
            legacy_relative_wb: false,
            camera_color: None,
            camera_tone: None,
            camera_tone_rgb: false,
            default_tone: None,
            mattes: None,
            local_tone: None,
            proraw: None,
            native_long: None,
            retouch: None,
            colorimetric: false,
            colour_note: None,
            macos_offered: false,
            macos_note: None,
            relight: None,
            native_size: None,
            profiles: Default::default(),
        }
    }
}

/// How a render shrinks its source to the output size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Downscale {
    /// Mitchell–Netravali: soft, no visible ringing. Previews and thumbnails.
    #[default]
    Smooth,
    /// Lanczos-3: keeps the detail a smaller output can hold, as a dedicated downscale does
    /// (exports, #2970). Its slight overshoot at hard edges stays below the output sharpening's.
    Sharp,
}

impl Downscale {
    pub fn filter(self) -> lightcraft_raster::resample::Filter {
        match self {
            Downscale::Smooth => lightcraft_raster::resample::Filter::Mitchell,
            Downscale::Sharp => lightcraft_raster::resample::Filter::Lanczos3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Quality {
    /// Interactive drags: skips the most expensive refinements.
    Draft,
    #[default]
    Full,
}

#[derive(Clone, Copy, Debug)]
pub struct RenderRequest {
    /// Output must fit in `max_w × max_h` (aspect preserved).
    pub max_w: usize,
    pub max_h: usize,
    /// The box is the final export size, already fitted against the full-resolution photo.
    /// Reduced decode proxies must not fit it a second time.
    pub exact_size: bool,
    pub quality: Quality,
    /// Show the crop frame's content only (true) or the whole uncropped image (crop tool active).
    pub apply_crop: bool,
    /// A diagnostic view drawn over the result (e.g. Point Color's "visualize range").
    pub overlay: Overlay,
    /// Colour space of the result (exports; previews stay sRGB).
    pub space: OutputSpace,
    /// Sample format: 8-bit only, or also a 16-bit / linear float [`Rendered::deep`] (exports).
    pub depth: OutputDepth,
    /// Soft proofing (a proof against an output-device profile renders on the CPU; see [`Proof`]).
    pub proof: Option<Proof>,
    /// Render only this window of the output that `max_w × max_h` describes (a zoomed view):
    /// the result is that window's pixels, as in the whole render. See [`PixelWindow`].
    pub window: Option<PixelWindow>,
    /// Previews for a monitor with a display profile: render 8-bit into its primaries instead of
    /// `space` (see [`DisplaySpace`]; ignored by deep renders).
    pub display: Option<DisplaySpace>,
    /// Filter of the downscale to the output size.
    pub downscale: Downscale,
}

/// A window of the (virtual) full output, in its pixels: what a zoomed view needs, rendered
/// without materializing the whole frame. The output frame is the one `max_w × max_h` fits, after
/// crop, straighten and flips, as drawn. Out-of-range windows are clamped into it. Spatial stages
/// (clarity, dehaze, sharpening…) read their neighbours, so ask for a margin around what is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelWindow {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl PixelWindow {
    /// This window inside a `full_w × full_h` frame: at least one pixel, wholly inside.
    pub fn clamped(self, full_w: usize, full_h: usize) -> PixelWindow {
        let (fw, fh) = (full_w.max(1), full_h.max(1));
        let x = self.x.min(fw - 1);
        let y = self.y.min(fh - 1);
        PixelWindow { x, y, w: self.w.clamp(1, fw - x), h: self.h.clamp(1, fh - y) }
    }
}

/// The longest output side a render may be asked for (TIFF/PNG/JPEG all fit within it).
pub const MAX_OUTPUT_SIDE: usize = 65_535;
/// The most output pixels a render may be asked for (the box it fits into, ≈ 1.07 Gpx).
pub const MAX_OUTPUT_PIXELS: usize = 1 << 30;

/// Rejects an output box past [`MAX_OUTPUT_SIDE`] or [`MAX_OUTPUT_PIXELS`] before anything is
/// sized from it.
pub fn check_output_size(max_w: usize, max_h: usize) -> Result<(), String> {
    let pixels = max_w.checked_mul(max_h);
    if max_w > MAX_OUTPUT_SIDE || max_h > MAX_OUTPUT_SIDE || pixels.is_none_or(|n| n > MAX_OUTPUT_PIXELS) {
        return Err(format!("output size {max_w}×{max_h} is too large (at most {MAX_OUTPUT_SIDE} px per side and {MAX_OUTPUT_PIXELS} pixels)"));
    }
    Ok(())
}

/// Fails when a visible brush mask holds more dabs than its budget ([`masks::MAX_STROKE_DABS`]) at this render's
/// output size: the render would otherwise skip its later strokes and show a wrong mask.
pub fn check_brush_budget(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Result<(), String> {
    let brush =
        |m: &lightcraft_develop::Mask| m.visible && m.components.iter().any(|c| matches!(c.shape, lightcraft_develop::MaskShape::Brush { .. }));
    if !s.masks.iter().any(brush) {
        return Ok(());
    }
    let p = plan(src, info, s, req);
    for m in s.masks.iter().filter(|m| brush(m)) {
        for c in &m.components {
            if let lightcraft_develop::MaskShape::Brush { strokes } = &c.shape
                && masks::brush_over_budget(strokes, &p.frame.for_mask(m.on_photo), p.w, p.h)
            {
                return Err(format!("mask \"{}\": the brush strokes hold more than {} dabs at this size", m.name, masks::MAX_STROKE_DABS));
            }
        }
    }
    Ok(())
}

impl RenderRequest {
    pub fn fit(max_w: usize, max_h: usize) -> Self {
        Self {
            max_w,
            max_h,
            exact_size: false,
            quality: Quality::Full,
            apply_crop: true,
            overlay: Overlay::None,
            space: OutputSpace::Srgb,
            depth: OutputDepth::U8,
            proof: None,
            window: None,
            display: None,
            downscale: Downscale::Smooth,
        }
    }

    /// Render to a final size calculated from the original photo, even from a rounded proxy.
    pub fn exact(width: usize, height: usize) -> Self {
        Self { exact_size: true, ..Self::fit(width, height) }
    }

    /// The output size for `frame`. An exact box stands against a proxy that only rounds the photo's
    /// shape differently; a source of another shape (a raw's embedded preview) is fitted, not stretched.
    fn size(&self, frame: &geometry::Frame) -> (usize, usize) {
        let fitted = frame.fit(self.max_w, self.max_h);
        let exact = (self.max_w.max(1), self.max_h.max(1));
        let near = |a: usize, b: usize| a.abs_diff(b) <= b / 64 + 1;
        if self.exact_size && near(fitted.0, exact.0) && near(fitted.1, exact.1) { exact } else { fitted }
    }
}

pub struct Rendered {
    /// The result, 8-bit (for deep renders: `deep` reduced to 8 bits, display-encoded).
    pub image: Rgba8,
    pub histogram: Histogram,
    /// The high-bit-depth result when [`RenderRequest::depth`] asks for one.
    pub deep: Option<DeepImage>,
}

/// Everything the per-pixel stage needs, precomputed at output resolution.
///
/// The image and planes are computed *before exposure* (so they can be reused while exposure is
/// dragged): the per-pixel stage multiplies the image by `gain` and shifts log planes by `ev`.
/// Spatial filters on log luminance are shift-equivariant, so this equals filtering after exposure.
#[non_exhaustive]
pub struct Prepared {
    pub img: Arc<Rgb32f>,
    /// Log2 luminance relative to middle grey (before exposure: add `ev`).
    pub log_l: Arc<Plane>,
    pub base: Arc<Plane>,
    pub clarity_blur: Option<Arc<Plane>>,
    pub texture_blur: Option<Arc<Plane>>,
    /// Process V3: the sharpening band at the Radius slider's scale (V1 / V2 sharpen on `texture_blur`).
    pub sharpen_blur: Option<Arc<Plane>>,
    pub dark: Option<Arc<Plane>>,
    /// Blurred chromaticity (`rgb / Y`) for local Moiré / Noise.
    pub chroma_blur: Option<Arc<Rgb32f>>,
    /// Airlight of `dark` (before exposure).
    pub air: f32,
    /// The whole frame's tonal range for process V18's Highlights (before exposure; [`Plan::hs_range`]).
    pub hs_range: Option<hs_range::FrameRange>,
    pub masks: Vec<masks::Evaluated>,
    /// Output pixels per unit of the source long edge.
    pub px_per_long: f64,
    /// The recolored masks' references ([`Plan::recolor`]).
    pub recolor: Vec<(u32, recolor::Reference)>,
    /// Fork (`fork/decontaminate.md`): each decontaminated mask's edge colours ([`decontam::Split`]).
    pub split: Vec<decontam::Split>,
}

/// Output size for a source of `src_w × src_h` under `s`, fitting `max_w × max_h`.
pub fn output_size(src_w: usize, src_h: usize, s: &DevelopSettings, req: &RenderRequest) -> (usize, usize) {
    req.size(&geometry::Frame::new(src_w, src_h, s, req.apply_crop))
}

/// Size of the cropped output of a `src_w × src_h` source under `s` at the source's own resolution
/// (what a full-size export produces).
pub fn native_output_size(src_w: usize, src_h: usize, s: &DevelopSettings) -> (f64, f64) {
    geometry::Frame::new(src_w, src_h, s, true).native_size()
}

/// The geometric frame `render` uses for `src` (lens data, automatic CA estimate included).
pub fn frame_for(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, apply_crop: bool) -> geometry::Frame {
    let mut frame = geometry::Frame::with_lens(src.width, src.height, s, apply_crop, info.lens.as_ref());
    frame.native_size = info.native_size.or_else(|| {
        let src_long = src.width.max(src.height);
        let nl = info.native_long.filter(|&n| n > src_long && src_long > 0)?;
        let scale = nl as f64 / src_long as f64;
        Some((((src.width as f64 * scale).round() as usize).max(1), ((src.height as f64 * scale).round() as usize).max(1)))
    });
    if s.optics.remove_ca && s.section_enabled("optics") {
        frame.add_lateral_ca(optics::estimate_lateral_ca(src));
        if apply_crop {
            // The estimated CA moves the colour planes too: keep the crop inside every one of them.
            frame.constrain_to_image(s.geometry.constrain_crop);
        }
    }
    // (fork, `fork/retouch-reshape.md`: Face Reshape moves the photo before its lens corrections)
    if let Some(field) = reshape_step::field(info, s, &frame) {
        frame.set_reshape(field);
    }
    frame
}

/// Intermediate results of recent renders of one view, reused by [`render_cached`].
///
/// Each stage is keyed by exactly the inputs it depends on: the resampled source by the source
/// buffer, framing and output size; the white-balanced, retouched, denoised image by those plus
/// white balance, spots and noise reduction; each spatial plane by that plus its own radius. So a
/// tone or colour slider drag (or exposure) re-runs only the per-pixel stage, a clarity drag skips
/// resampling and noise reduction, and so on. Holds the last few output sizes (a draft-size and a
/// full-size render of the same view both stay warm).
pub struct StageCache {
    entries: Mutex<Vec<CacheEntry>>,
    capacity: usize,
    /// Another renderer's per-view state (the GPU renderer keeps its device-resident stages here).
    ext: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
    /// The sources made for this view's renders that nothing else keeps (AI Defringe's corrected
    /// picture, and the reflection-corrected one before it): held here so the view's renders keep finding their stages; counted by
    /// [`Self::bytes`], dropped by [`Self::clear`].
    kept: Mutex<Vec<Arc<Rgb32f>>>,
    /// The spots of the last renders (`spots_keep`): a spot edit draws only what it reaches.
    spots: spots_keep::KeptStore<spots_keep::CpuKept>,
    /// The spots finished at the zoom's scale (`spots_scale`): every window of it pastes them (issue #176).
    spot_finals: Arc<spots_scale::FinalsStore>,
    /// The whole frame's noise model, for every window of it (issue #176).
    pub noise: NoiseMemo,
}

impl Default for StageCache {
    fn default() -> Self {
        StageCache {
            entries: Mutex::new(Vec::new()),
            capacity: 2,
            ext: Mutex::new(None),
            kept: Mutex::new(Vec::new()),
            spots: Default::default(),
            spot_finals: spots_scale::shared(),
            noise: Default::default(),
        }
    }
}

impl StageCache {
    /// A cache whose finished spots and LaMa fills are its own, not the store views share (a test counts its work).
    pub fn isolated() -> Self {
        StageCache { spot_finals: Arc::default(), ..Default::default() }
    }

    /// The finished spots and LaMa fills this view uses (`spots_scale`).
    pub fn spot_finals(&self) -> &Arc<spots_scale::FinalsStore> {
        &self.spot_finals
    }

    /// Drop everything (e.g. when memory is needed).
    pub fn clear(&self) {
        self.lock().clear();
        *self.ext.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.spots.clear();
        self.noise.clear();
        self.kept.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Keep `source` alive with this view (replacing the one kept before), or keep none. For a
    /// source made per render that only weak memos point at, so it lives as long as the view shows it.
    pub fn keep_source(&self, source: Option<Arc<Rgb32f>>) {
        self.keep_sources(source.into_iter().collect());
    }

    /// [`Self::keep_source`] for a render whose source was made in steps (each remembered by the picture it was made from,
    /// held weakly): all of them live as long as the view shows the last.
    pub fn keep_sources(&self, sources: Vec<Arc<Rgb32f>>) {
        *self.kept.lock().unwrap_or_else(|e| e.into_inner()) = sources;
    }

    /// Per-view state of type `T` kept alongside this cache (created on first use). Lets another
    /// renderer of the same view (e.g. `lightcraft-gpu`) keep its own stage cache with this one.
    pub fn extension<T: Any + Send + Sync + Default>(&self) -> Arc<T> {
        let mut g = self.ext.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.as_ref()
            && let Ok(t) = e.clone().downcast::<T>()
        {
            return t;
        }
        let t = Arc::new(T::default());
        *g = Some(t.clone());
        t
    }

    /// The per-view state of type `T` if there is one (unlike [`Self::extension`], never creates it).
    pub fn peek_extension<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.ext.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|e| e.clone().downcast::<T>().ok())
    }

    /// Bytes of the intermediate images held (each buffer counted once). The sources they were
    /// made from are not held, so they are not counted, except one kept with [`Self::keep_source`].
    pub fn bytes(&self) -> usize {
        fn size<T>(i: &lightcraft_raster::Image<T>) -> usize {
            i.data.len() * std::mem::size_of::<T>()
        }
        let mut seen: Vec<usize> = Vec::new();
        let mut total = 0;
        let mut masks_bytes = 0;
        let mut add = |p: usize, n: usize| {
            if !seen.contains(&p) {
                seen.push(p);
                total += n;
            }
        };
        for k in self.kept.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            add(Arc::as_ptr(k) as usize, size(k));
        }
        for e in self.lock().iter() {
            add(Arc::as_ptr(&e.sampled) as usize, size(&e.sampled));
            if let Some((_, l)) = &e.lin {
                add(Arc::as_ptr(l) as usize, size(l));
            }
            if let Some(l) = e.pre_retouch.as_ref().and_then(|(_, k)| k.peek()) {
                add(Arc::as_ptr(&l) as usize, size(&l));
            }
            let pl = &e.planes;
            let planes = pl.log_l.iter().chain(pl.base.iter().map(|x| &x.1)).chain(pl.clarity.iter().map(|x| &x.1));
            for p in planes.chain(pl.texture.iter().map(|x| &x.1)).chain(pl.sharpen.iter().map(|x| &x.1)).chain(pl.dark.iter().map(|x| &x.1)) {
                add(Arc::as_ptr(p) as usize, size(p));
            }
            // the chroma plane of a Moiré or Noise mask is a whole colour image (#6007)
            if let Some((_, c)) = &pl.chroma {
                add(Arc::as_ptr(c) as usize, size(c));
            }
            // (the alphas and brush planes, and the spots' patches: each held once by its cache)
            // (an alpha kept by several entries, one per window or scale, is counted once)
            masks_bytes += e.masks.other_bytes();
            e.masks.each_alpha(&mut add);
            for (_, edge) in &e.split {
                add(Arc::as_ptr(edge) as usize, edge.bytes());
            }
        }
        masks_bytes += self.spots.bytes() + self.noise.bytes();
        total + masks_bytes
    }

    /// Number of cached output sizes.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<CacheEntry>> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|e| e.src.strong_count() > 0); // entries of a freed source can never hit
        g
    }

    /// The mask cache of the last entry made from `src` (of any frame).
    fn latest_masks(&self, src: &Arc<Rgb32f>) -> Option<masks::AlphaCache> {
        self.lock().iter().rev().find(|e| std::ptr::eq(e.src.as_ptr(), Arc::as_ptr(src))).map(|e| e.masks.clone())
    }

    fn get(&self, src: &Arc<Rgb32f>, geo: u64) -> Option<CacheEntry> {
        self.lock().iter().find(|e| e.geo == geo && std::ptr::eq(e.src.as_ptr(), Arc::as_ptr(src))).cloned()
    }

    fn put(&self, e: CacheEntry) {
        let mut v = self.lock();
        v.retain(|o| !(o.geo == e.geo && std::ptr::eq(o.src.as_ptr(), e.src.as_ptr())));
        // (another photo's image before its retouching is of no use to this one's sliders)
        let mut left = false;
        for o in v.iter_mut().filter(|o| !std::ptr::eq(o.src.as_ptr(), e.src.as_ptr())) {
            left |= o.pre_retouch.take().is_some();
        }
        v.push(e);
        while v.len() > self.capacity {
            v.remove(0);
        }
        drop(v);
        // Fork (#234): nor is the work Skin and Blemishes kept for its sliders
        if left {
            lightcraft_develop::retouch::forget_kept();
        }
    }
}

#[derive(Clone)]
struct CacheEntry {
    /// Identifies the source without keeping it alive (a source its owner evicted is freed, and its entries go the next time the cache is looked at).
    src: Weak<Rgb32f>,
    geo: u64,
    sampled: Arc<Rgb32f>,
    lin: Option<(u64, Arc<Rgb32f>)>,
    /// Fork (`fork/perf-portrait-draft.md`): the image before the retouch step, by [`Plan::pre_retouch_key`], kept
    /// while retouching is on, so a Portrait slider redoes only the step and what follows (under
    /// [`kept_budget::HOST`], which may let it go).
    pre_retouch: Option<(u64, kept_budget::Kept<Rgb32f>)>,
    /// The joint colour NR's noise model of the whole frame ([`colour_noise`]), keyed by [`Plan::noise_key`].
    colour_noise: Option<(u64, nrc_joint::JointNoise)>,
    planes: local::Planes,
    /// Alphas of the last render's masks, and the brush parts they were built from (kept across
    /// changes to the image: those of masks that don't read it stay valid).
    masks: masks::AlphaCache,
    /// Fork (`fork/decontaminate.md`): the decontaminated masks' edges of the last render, by what they are estimated from.
    split: decontam::Kept,
}

pub(crate) fn hash_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(parts)
}

/// What a render resolves to before any pixel work: the effective settings (profile and Upright
/// applied), the geometric frame, the output size and the stage-cache keys. Shared by the CPU
/// renderer and the GPU renderer (`lightcraft-gpu`), so both key their caches identically.
pub struct Plan<'a> {
    pub settings: Cow<'a, DevelopSettings>,
    /// The profile's imported look put something of its own in [`Self::settings`] ([`profiles::resolve`]): render-only
    /// state of this resolution, which can't be read from the resolved settings (a look's point curve applies only
    /// where the photo has none of its own, and the photo's own may equal it).
    pub profile_look_applied: bool,
    pub frame: geometry::Frame,
    pub w: usize,
    pub h: usize,
    /// Output pixels per unit of the oriented source's long edge.
    pub px_per_long: f64,
    /// Long edge of the source buffer (px).
    pub src_long: usize,
    /// Long edge of the original photo, shared by sharpening and noise reduction.
    pub native_long: usize,
    /// Output pixels per pixel of the original photo ([`SourceInfo::native_long`], else the source
    /// buffer), at most 1: the scale of noise reduction, whose radii are in the original's pixels.
    pub detail_scale: f32,
    /// The joint colour filter sees signed sensor noise before the render clamps to black (process V19).
    pub signed_nr: bool,
    /// The whole frame's noise at black, which the spots heal in while [`Self::signed_nr`] ([`black_noise`]); `None`
    /// without spots or a measurement: they heal clamped at black, as before V19.
    pub black: Option<f32>,
    /// Key of the resampled source (together with the source buffer's identity).
    pub geo: u64,
    /// Key of the white-balanced, retouched, denoised image (and of the planes computed from it).
    pub lin_key: u64,
    /// [`Self::lin_key`] without the portrait retouching (fork, `fork/perf-decontam-gpu.md`): the image a decontaminated
    /// edge is estimated from, apart from where the retouch step wrote.
    pub edge_lin_key: u64,
    /// [`Self::lin_key`] without the noise-reduction settings: draft renders reuse the smooth
    /// planes of an image that differs from this one only in its noise reduction.
    pub pre_nr_key: u64,
    /// [`Self::pre_nr_key`] without the portrait retouching (fork, `fork/perf-portrait-draft.md`): the key of the
    /// image before the retouch step, which a Portrait slider leaves alone.
    pub pre_retouch_key: u64,
    /// Key of the whole frame's noise model for the joint colour NR ([`colour_noise`]): what it is
    /// measured after (everything before the colour NR), not the colour NR's own settings.
    pub noise_key: u64,
    /// Red eye / pet eye corrections with their detected pupils, in output pixels.
    pub eyes: Vec<redeye::EyeK>,
    /// The whole frame's dehaze airlight, for a windowed render (which can't see the whole frame).
    pub fixed_air: Option<f32>,
    /// Highlights where it follows the frame ([`official_stages::hs_range`]): the whole frame's tonal range ([`hs_range`]), from a small render of it so that
    /// every render of the photo (a window, a preview, an export) shares it.
    pub hs_range: Option<hs_range::FrameRange>,
    /// A windowed render works on a larger window when spots reach into it (see
    /// [`spots::window_for_reads`]); this is the requested window inside the rendered one, which
    /// the result is cut to.
    pub keep: Option<PixelWindow>,
    /// The source's segmentation mattes ([`SourceInfo::mattes`]).
    pub mattes: Option<Arc<masks::Mattes>>,
    /// A render that follows a slider drag ([`Quality::Draft`]): LaMa spots take a fill that is already known and start
    /// no run ([`learned_fill::LearnedFill::fill`]).
    pub draft: bool,
    /// The references of the masks whose Recolor is on, by mask id ([`recolor::measure::references`]): measured on the whole
    /// frame, the same for every render of the edit.
    pub recolor: Vec<(u32, recolor::Reference)>,
    /// The whole photo's subject estimate a lens blur focuses on ([`lens_blur::subject_estimate`]).
    pub lens_subject: Option<Arc<lens_blur::SubjectEstimate>>,
    /// The whole frame and its output size (a windowed render's [`Self::frame`] is part of it).
    pub full: (geometry::Frame, usize, usize),
    /// Fork (`fork/retouch-background.md`): Background's analysis image of the whole frame before the retouch step
    /// ([`retouch_step::analysis`]); `None` while Background is off.
    pub retouch_analysis: Option<Arc<lightcraft_develop::retouch::background::Analysis>>,
    /// The view's spots finished at this scale (issue #176, [`spots_scale`]): kept by a window that draws them, pasted
    /// by one whose spots are all kept.
    pub spots_at: spots_scale::At,
    /// The Classic spots are drawn after the white balance, defringe and the local tone mapping, as before issue #184
    /// ([`spots_keep::spots_after_wb`] when the plan was made); otherwise on the resampled source, with the LaMa spots.
    pub spots_after_wb: bool,
    /// Fork (issue #288, `fork/relight.md`): Relight's light over the photo ([`relight::lit`]); `None` while it is off.
    pub relight: Option<relight::Lit>,
    /// The photo's depth field (`SourceInfo::relight`), for Depth Range masks and the Depth Map overlay.
    pub depth: Option<relight::Input>,
    /// The keys of the linear stage a full-quality render of this plan has ([`Self::lin_key`] and the rest are a draft's
    /// own: they differ while a LaMa spot is drawn). A draft may take a full render's image (issue #372).
    pub full_keys: LinKeys,
    /// Of a whole-frame render ([`None`] for a window): the key of [`Self::full_keys`]' linear image at any output size,
    /// so a draft at another size can be made from the one a full render kept (issue #372).
    pub shape: Option<u64>,
    /// Tone sliders as Lightroom applies them on Apple ProRAW ([`proraw::active`]).
    pub lr_tone: bool,
    /// The whole frame's neighbourhood for Lightroom's Highlights / Shadows on Apple ProRAW, at
    /// reduced size, for a windowed render (whose pixels hold a small part of it; see
    /// [`local::frame_context`]).
    pub frame_context: Option<Plane>,
}

/// The keys of a render's linear stage ([`Plan::lin_key`], [`Plan::edge_lin_key`], [`Plan::pre_nr_key`],
/// [`Plan::pre_retouch_key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinKeys {
    pub lin: u64,
    pub edge_lin: u64,
    pub pre_nr: u64,
    pub pre_retouch: u64,
}

impl LinKeys {
    /// The keys of an image made from this one's for a draft alone (issue #372: resampled from another size), never
    /// taken by a full render.
    pub fn for_draft(self) -> LinKeys {
        let k = |v: u64| hash_of(("draft from another size", v));
        LinKeys { lin: k(self.lin), edge_lin: k(self.edge_lin), pre_nr: k(self.pre_nr), pre_retouch: k(self.pre_retouch) }
    }
}

impl Plan<'_> {
    /// Render with the linear stage `k` names (a draft taking a full render's image, or one made for drafts).
    pub fn use_keys(&mut self, k: LinKeys) {
        (self.lin_key, self.edge_lin_key, self.pre_nr_key, self.pre_retouch_key) = (k.lin, k.edge_lin, k.pre_nr, k.pre_retouch);
    }

    /// Keys for mask alpha caching ([`masks::AlphaKeys`]).
    pub fn alpha_keys(&self) -> masks::AlphaKeys {
        masks::AlphaKeys { geo: self.geo, image: self.lin_key, depth: self.depth.as_ref().map_or(0, |d| d.key) }
    }
}

/// The original's long edge in pixels (an original reported smaller than the source is the source).
pub(crate) fn native_long(info: &SourceInfo, src_long: usize) -> usize {
    info.native_long.unwrap_or(0).max(src_long).max(1)
}

/// `work` (a window of the `full_w × full_h` output of `frame`) grown by what the lens blur, joint colour noise
/// reduction, edge decontamination and portrait retouching read around it.
fn window_halos(
    s: &DevelopSettings,
    info: &SourceInfo,
    frame: &geometry::Frame,
    (full_w, full_h): (usize, usize),
    detail_scale: f32,
    px_per_long: f64,
    work: PixelWindow,
) -> PixelWindow {
    // the lens blur reads around the window at every depth (after the spots' growth, before the halos below)
    let mut work = lens_blur::window_for_reads(s, masks::max_masks(frame, full_w, full_h), full_w, full_h, px_per_long, work);
    if local::joint_colour_nr(s)
        && let Some(params) = local::nrc_params(s, detail_scale)
    {
        // The joint diffusion reads a chain of neighbours across its scales. Keep
        // those reads outside the requested zoom window, just as spot reads are, at every depth.
        let halo = params.passes.last().map_or(0, |p| (6.0 * p.sigma).ceil() as usize).saturating_add(4);
        let x = work.x.saturating_sub(halo);
        let y = work.y.saturating_sub(halo);
        let right = work.x.saturating_add(work.w).saturating_add(halo).min(full_w);
        let bottom = work.y.saturating_add(work.h).saturating_add(halo).min(full_h);
        work = PixelWindow { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) }.clamped(full_w, full_h);
    }
    if s.masks.iter().any(decontam::applies) {
        // (fork, `fork/decontaminate.md`: a decontaminated edge's colours are read from windows around it)
        let halo = decontam::reach(px_per_long);
        let x = work.x.saturating_sub(halo);
        let y = work.y.saturating_sub(halo);
        let right = work.x.saturating_add(work.w).saturating_add(halo).min(full_w);
        let bottom = work.y.saturating_add(work.h).saturating_add(halo).min(full_h);
        work = PixelWindow { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) }.clamped(full_w, full_h);
    }
    // (fork, `fork/retouch-eyes.md`: portrait retouching reads around a face; the window holds all of it)
    retouch_step::window_for_reads(s, info, frame, full_w, full_h, work)
}

/// Long edge of the small render a windowed render estimates the whole frame's airlight from.
const AIRLIGHT_PROXY_EDGE: usize = 384;
/// Long edge of the small render a windowed render on Apple ProRAW reads Lightroom's Highlights /
/// Shadows neighbourhood from ([`local::frame_context`]).
const CONTEXT_PROXY_EDGE: usize = 512;

/// Resolve `s` against `src` for `req` (see [`Plan`]).
pub fn plan<'a>(src: &Rgb32f, info: &SourceInfo, s: &'a DevelopSettings, req: &RenderRequest) -> Plan<'a> {
    plan_kept(src, info, s, req, None)
}

/// [`plan`] for a view that keeps its spots' finished pixels in `kept` ([`spots_scale`]): a window whose spots are all
/// kept does not grow for them and pastes them; any other window of an 8-bit render keeps what it draws.
pub fn plan_kept<'a>(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &'a DevelopSettings,
    req: &RenderRequest,
    kept: Option<&Arc<spots_scale::FinalsStore>>,
) -> Plan<'a> {
    let (resolved, profile_look_applied) = profiles::resolve(s, info);
    let mut settings: Cow<'a, DevelopSettings> = match resolved {
        Cow::Borrowed(b) => upright::resolve(src, info, b),
        Cow::Owned(o) => Cow::Owned(upright::resolve(src, info, &o).into_owned()),
    };
    visualize::adjust_settings(req.overlay, &mut settings);
    // a window must not choose a spot's source from the pixels it happens to hold: fix them
    // from a fixed-size render of the whole frame first (once per spot, kept for every window and scale; a spot that
    // reads no source is never searched: issue #176)
    if req.window.is_some() && settings.spots.iter().any(|sp| sp.source_offset.is_none() && spots_scale::reads_source(sp)) {
        let source = spots_scale::fingerprint(src);
        // (one small render for all of them, made for the first one searched)
        let proxy = std::cell::OnceCell::new();
        let picked: Vec<Option<lightcraft_geom::Point>> = settings
            .spots
            .iter()
            .map(|sp| match sp.source_offset {
                Some(o) => Some(o),
                None if !spots_scale::reads_source(sp) => None,
                None => spots_scale::picked(spots_scale::pick_key(source, &settings, info, sp), || {
                    proxy.get_or_init(|| spots::SourceProxy::new(src, info, &settings)).as_ref()?.pick(sp, None)
                }),
            })
            .collect();
        for (sp, o) in settings.to_mut().spots.iter_mut().zip(picked) {
            sp.source_offset = o;
        }
    }
    let s = &*settings;
    // (read once: every stage of this render draws its spots in one order)
    let spots_after_wb = spots_keep::spots_after_wb();
    let mut frame = frame_for(src, info, s, req.apply_crop);
    frame.downscale = req.downscale.filter();
    let recolor =
        recolor::measure::references(src, info, s, &frame, req.space, native_long(info, src.width.max(src.height)), req.quality == Quality::Draft);
    let (full_w, full_h) = req.size(&frame);
    // sizes and scale are those of the whole output; a window only narrows what is drawn
    let px_per_long = frame.px_per_long(full_w);
    let src_long = src.width.max(src.height);
    // (an original reported smaller than the source is the source)
    let native_long = native_long(info, src_long);
    let detail_scale = local::detail_scale(px_per_long, native_long);
    let lr_tone = proraw::active(s, info).is_some();
    let mut fixed_air = None;
    let mut frame_context = None;
    let mut keep = None;
    // a proxy of one fixed size whatever the output's, so a thumbnail, a preview, a window and an export share the range
    let hs_range = hs_range::wanted(s).then(|| {
        let (pw, ph) = RenderRequest::fit(hs_range::PROXY_EDGE, hs_range::PROXY_EDGE).size(&frame);
        local::frame_range(src, info, s, &frame, pw.max(1), ph.max(1))
    });
    let hs_range = hs_range.flatten();
    // (portrait retouching reads plain light, so with it on the samples are clamped after the white balance, as before V19)
    let signed_nr = info.raw
        && s.process.process() >= lightcraft_develop::Process::V19
        && local::nr_params(s, detail_scale).1.is_some()
        && local::nrc_params(s, detail_scale).is_some()
        && !retouch_step::active(s);
    let black = (signed_nr && !s.spots.is_empty()).then(|| black_noise(src, info, s, (&frame, full_w, full_h), spots_after_wb)).flatten();
    let mut spots_at = spots_scale::At::default();
    // (issue #176: a view keeps its spots' finished pixels per scale, and its LaMa fills for every scale)
    let spotted = req.depth == OutputDepth::U8 && !s.spots.is_empty();
    let store = kept.filter(|_| spotted);
    if let Some(store) = store {
        spots_at.store = Some(store.clone());
        // (the source's fingerprint keeps photos apart: views share the store)
        let source = spots_scale::fingerprint(src);
        let at_scale = spots_scale::key(info, s, &frame, (full_w, full_h), px_per_long, (src_long, native_long), (spots_after_wb, black));
        spots_at.key = hash_of((at_scale, source));
        if s.spots.iter().any(spots_learned::is_learned) {
            spots_at.fill_base = spots_scale::fill_base(source, s, native_long);
        }
    }
    let full = (frame.clone(), full_w, full_h);
    let (frame, w, h) = match req.window {
        Some(win) => {
            let win = win.clamped(full_w, full_h);
            let proxy = |edge: usize| {
                let k = (edge as f64 / full_w.max(full_h) as f64).min(1.0);
                (((full_w as f64 * k).round() as usize).max(1), ((full_h as f64 * k).round() as usize).max(1))
            };
            if s.section_enabled("effects") && (s.effects.dehaze != 0.0 || s.masks.iter().any(|m| m.adjust.dehaze != 0.0)) {
                let (pw, ph) = proxy(AIRLIGHT_PROXY_EDGE);
                fixed_air = Some(local::frame_airlight(src, info, s, &frame, pw, ph));
            }
            if lr_tone && local::plane_sigmas(s, px_per_long, detail_scale, req.quality, true).base.is_some() {
                let (pw, ph) = proxy(CONTEXT_PROXY_EDGE);
                frame_context = Some(local::frame_context(src, info, s, &frame, pw, ph));
            }
            // (spots grow the rendered window of 8-bit renders; a grown window is cut back to the request; a window
            // whose spots are kept at this scale pastes them instead, issue #176)
            if spotted {
                spots_at.reach = Arc::new(spots_scale::reach(s, &frame, full_w, full_h, px_per_long));
            }
            let finals = store.and_then(|st| st.get(spots_at.key));
            let pasted = finals.as_ref().and_then(|f| {
                // (Auto Mask strokes still grow the window for what they read)
                let unspotted = DevelopSettings { spots: Vec::new(), ..s.clone() };
                let work = window_halos(
                    &unspotted,
                    info,
                    &frame,
                    (full_w, full_h),
                    detail_scale,
                    px_per_long,
                    spots::window_for_reads(&unspotted, &frame, full_w, full_h, px_per_long, win),
                );
                f.covers(&spots_scale::rect(&work)).then_some(work)
            });
            let work = match pasted {
                Some(work) => {
                    spots_at.paste = finals;
                    work
                }
                None => {
                    let grown = if req.depth == OutputDepth::U8 { spots::window_for_reads(s, &frame, full_w, full_h, px_per_long, win) } else { win };
                    // (and to the spots' whole reach, a few pixels more for a source read between pixels: what it
                    // draws is then the whole frame's, and a store keeps it)
                    let grown = if spotted { spots_scale::grow(&spots_at.reach, &grown, spots::MAX_SPOT_SPAN) } else { grown };
                    window_halos(s, info, &frame, (full_w, full_h), detail_scale, px_per_long, grown)
                }
            };
            if store.is_some() {
                spots_at.origin = Some((work.x, work.y));
            }
            if work != win {
                keep = Some(PixelWindow { x: win.x - work.x, y: win.y - work.y, ..win });
            }
            (frame.window(full_w, full_h, work), work.w, work.h)
        }
        None => (frame, full_w, full_h),
    };
    let geo = hash_of((format!("{frame:?}"), w, h));
    let (wb_t, wb_tint) = local::effective_wb(info, s);
    let eyes = redeye::resolve(src, s, &frame, w, h, px_per_long);
    let d = &s.detail;
    let learned = s.spots.iter().any(spots_learned::is_learned);
    // the keys of the linear stage for the image `place` names (the frame and size, or for `shape` the frame alone),
    // with red eye as `eyes` gives it, noise reduction at `nr_scale`, a draft's LaMa spots (`draft_lama`),
    // and a draft's fast chroma-Gaussian colour NR approximation (`draft_nr`).
    let keys = |place: u64, eyes: String, nr_scale: u32, draft_lama: bool, draft_nr: bool| {
        let pre_retouch_key = hash_of((
            place,
            [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
            // the process picks legacy, checked or bounded Bradford WB and how spots heal (Update to Current Process, undo)
            (local::checked_wb(s), local::smooth_wb_tint(s), (!s.spots.is_empty()).then(|| spots::HealMethod::of(s))),
            format!("{:?}", s.spots),
            eyes,
            // defringe runs in this stage (and stops when the Optics eye is off), and Convert Negative
            format!("{:?}", s.optics),
            spots_keep::pre_spot_sections(s),
            // and the local tone mapping
            local_tone::enabled(info, s),
            src_long,
            // a draft render may show a LaMa spot with the Classic fill; the full render must not reuse that image
            draft_lama,
            // and the size a learned fill sees its crops at
            learned.then_some(native_long),
            // and the order of the Classic spots and the white balance (issue #184), and whether it keeps signed noise
            (spots_after_wb && !s.spots.is_empty(), signed_nr),
        ));
        let pre_nr_key = hash_of((pre_retouch_key, retouch_step::key(s, info)));
        let nr_key = hash_of((
            [d.nr_luminance, d.nr_detail, d.nr_contrast, d.nr_color, d.nr_color_detail, d.nr_color_smoothness].map(f64::to_bits),
            nr_scale,
            // the process picks the colour filter (Update to Current Process, undo)
            local::joint_colour_nr(s),
            // a draft render approximates joint colour NR with the faster chroma blur; the full render must not reuse it
            draft_nr,
            // and the lens blur, which runs right after noise reduction (in the image both `lin_key` and `edge_lin_key`
            // name; left out of `pre_retouch_key`, so a Lens Blur slider keeps the image before the retouching)
            lens_blur::key(s, masks::max_masks(&frame, w, h)),
        ));
        LinKeys { lin: hash_of((pre_nr_key, nr_key)), edge_lin: hash_of((pre_retouch_key, nr_key)), pre_nr: pre_nr_key, pre_retouch: pre_retouch_key }
    };
    let draft = req.quality == Quality::Draft;
    let draft_nr = draft && local::joint_colour_nr(s) && local::nr_params(s, detail_scale).1.is_some();
    let LinKeys { lin: lin_key, edge_lin: edge_lin_key, pre_nr: pre_nr_key, pre_retouch: pre_retouch_key } =
        keys(geo, format!("{eyes:?}"), detail_scale.to_bits(), draft && learned, draft_nr);
    let full_keys = keys(geo, format!("{eyes:?}"), detail_scale.to_bits(), false, false);
    // (issue #372: the whole frame at any size, so a draft can tell the image a full render kept at another size)
    let shape = (req.window.is_none()).then(|| keys(hash_of(("shape", format!("{:?}", full.0))), format!("{:?}", s.red_eye), 0, false, false).lin);
    // (the noise model leaves the retouching out: a Portrait slider never measures it again; but whether a one-tile
    // frame is measured apart from the retouching, `colour_noise`, is part of it)
    // (issue #176: and it leaves the spots, red eye and the window out, as [`colour_noise`] does: it measures tiles of the
    // whole frame before them, so a spot edit or a pan never measures it again; a one-tile frame measured on the
    // image itself, spots and all, is never kept under this key: `colour_noise` gives `None` there)
    let noise_key = hash_of((
        hash_of((
            // (the photo itself: a view renders one photo after another, review F4)
            spots_scale::fingerprint(src),
            format!("{:?}", full.0),
            full.1,
            full.2,
            [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
            (local::checked_wb(s), local::smooth_wb_tint(s), signed_nr),
            format!("{:?}", s.optics),
            spots_keep::pre_spot_sections(s),
            local_tone::enabled(info, s),
            src_long,
        )),
        [d.nr_luminance, d.nr_detail, d.nr_contrast].map(f64::to_bits),
        detail_scale.to_bits(),
        retouch_step::touches(s, info),
        // (the whole frame may be measured on itself, a window never is)
        (w, h) == (full.1, full.2),
    ));
    let lens_subject = lens_blur::subject_estimate(src, s, info.mattes.as_deref()).map(Arc::new);
    // (a drag's render takes the light on a field of half the size, a small picture too, and keeps nothing; an export never)
    let tier = relight::Tier::of(req.quality == Quality::Draft, req.max_w.max(req.max_h), req.exact_size);
    let relight = relight::lit_for(info, s, tier);
    let mut plan = Plan {
        settings,
        profile_look_applied,
        frame,
        w,
        h,
        px_per_long,
        src_long,
        native_long,
        detail_scale,
        signed_nr,
        black,
        geo,
        lin_key,
        edge_lin_key,
        pre_nr_key,
        pre_retouch_key,
        full_keys,
        shape,
        noise_key,
        eyes,
        fixed_air,
        hs_range,
        keep,
        mattes: info.mattes.clone(),
        draft: req.quality == Quality::Draft,
        recolor,
        lens_subject,
        full,
        retouch_analysis: None,
        spots_at,
        spots_after_wb,
        relight,
        depth: info.relight.clone(),
        lr_tone,
        frame_context,
    };
    plan.retouch_analysis = retouch_step::analysis(src, info, &plan);
    plan
}

thread_local! {
    static NOISE_MEASURED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Noise models [`colour_noise`] measured on this thread so far (a test counts them).
pub fn noise_measured() -> usize {
    NOISE_MEASURED.with(std::cell::Cell::get)
}

/// Record that a colour noise model was measured on this thread (for GPU-accelerated measurement).
pub fn note_noise_measured() {
    NOISE_MEASURED.with(|c| c.set(c.get().wrapping_add(1)));
}

/// The last noise model ([`colour_noise`]) a view measured, by [`Plan::noise_key`]: the key holds nothing of the window,
/// so every window and pan of a frame takes it (issue #176: each new window measured it again). Also holds the
/// pre-white-balance sampled tiles of the last frame so Temperature / Tint edits reuse them without resampling.
#[derive(Debug, Default)]
pub struct NoiseMemo {
    model: Mutex<Option<(u64, nrc_joint::JointNoise)>>,
    tiles: Mutex<Option<(u64, Arc<Vec<Rgb32f>>)>>,
}

impl NoiseMemo {
    /// The model kept under `key`.
    pub fn get(&self, key: u64) -> Option<(u64, nrc_joint::JointNoise)> {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).filter(|(k, _)| *k == key)
    }

    /// Keep `model` (with its key).
    pub fn put(&self, model: (u64, nrc_joint::JointNoise)) {
        *self.model.lock().unwrap_or_else(|e| e.into_inner()) = Some(model);
    }

    /// The pre-WB sampled tiles kept under `key`.
    pub fn get_tiles(&self, key: u64) -> Option<Arc<Vec<Rgb32f>>> {
        self.tiles.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(k, _)| *k == key).map(|(_, t)| t.clone())
    }

    /// Keep pre-WB sampled `tiles` (with their geometry key).
    pub fn put_tiles(&self, key: u64, tiles: Arc<Vec<Rgb32f>>) {
        *self.tiles.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, tiles));
    }

    /// Forget both the model and the kept tiles.
    pub fn clear(&self) {
        *self.model.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.tiles.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Host bytes held by the cached pre-white-balance sampled tiles.
    pub fn bytes(&self) -> usize {
        self.tiles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |(_, tiles)| tiles.iter().map(|t| t.data.len() * std::mem::size_of::<[f32; 3]>()).sum())
    }
}

/// Whether `plan` approximates joint colour NR with the faster chroma-Gaussian blur during an
/// interactive drag (`Quality::Draft`). Full renders always run the exact joint colour NR.
pub fn draft_fast_colour_nr(plan: &Plan<'_>) -> bool {
    plan.draft && local::joint_colour_nr(&plan.settings) && local::nr_params(&plan.settings, plan.detail_scale).1.is_some()
}

/// The joint colour NR's noise model of the whole frame, measured on fixed tiles of it
/// ([`nrc_joint::tiles`]) so that every window of it is filtered alike. The tiles are resampled,
/// tone-mapped, white-balanced and luminance-denoised like the frame; the retouching and defringing
/// are left out. `None` when the joint colour NR is off, or when the render is the whole frame and
/// that is a single tile: the noise is then measured on the image itself, as the CPU and the GPU do.
/// With portrait retouching on and a face to retouch ([`retouch_step::touches`]), a single tile is measured here too
/// (fork, `fork/perf-portrait-draft.md`): the retouching then changes no pixel's noise reduction away from the faces,
/// and a Portrait slider never measures the noise again. [`Plan::noise_key`] holds which way it was measured.
pub fn colour_noise(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<nrc_joint::JointNoise> {
    colour_noise_memo(src, info, p, None)
}

/// [`colour_noise`], reusing pre-white-balance sampled tiles in `memo` across Temperature / Tint
/// changes and sampling only the strided pixels when no per-tile spatial pass (local tone / lum NR)
/// is active.
pub fn colour_noise_memo(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>, memo: Option<&NoiseMemo>) -> Option<nrc_joint::JointNoise> {
    let s = &*p.settings;
    if !local::joint_colour_nr(s) || local::nrc_params(s, p.detail_scale).is_none() {
        return None;
    }
    let (full, fw, fh) = &p.full;
    let windows = nrc_joint::tiles(*fw, *fh);
    if (p.w, p.h) == (*fw, *fh) && windows.len() == 1 && !retouch_step::touches(s, info) {
        return None;
    }
    note_noise_measured();
    let t = profiling().then(std::time::Instant::now);
    let (lum, _) = local::nr_params(s, p.detail_scale);
    let tiles_key = hash_of((spots_scale::fingerprint(src), format!("{full:?}"), *fw, *fh));
    let sampled = match memo.and_then(|m| m.get_tiles(tiles_key)) {
        Some(cached) => cached,
        None => {
            let built = Arc::new(full.sample_windows(src, *fw, *fh, &windows));
            if let Some(m) = memo {
                m.put_tiles(tiles_key, built.clone());
            }
            built
        }
    };
    let noise = if lum.is_none() && !lin_needs_cpu_stage(info, s) {
        noise_from_wb_tiles(&sampled, local::wb_matrix_for(info, s), p.signed_nr)
    } else {
        use rayon::prelude::*;
        let tiles: Vec<Rgb32f> = windows
            .into_par_iter()
            .zip(sampled.par_iter().cloned())
            .map(|(t, mut img)| {
                let frame = if (t.w, t.h) == (*fw, *fh) { full.clone() } else { full.window(*fw, *fh, t) };
                let tile = Plan {
                    settings: Cow::Borrowed(s),
                    frame,
                    w: t.w,
                    h: t.h,
                    eyes: Vec::new(),
                    fixed_air: None,
                    hs_range: None,
                    keep: None,
                    mattes: None,
                    recolor: Vec::new(),
                    lens_subject: None,
                    full: p.full.clone(),
                    retouch_analysis: None,
                    spots_at: spots_scale::At::default(),
                    relight: None,
                    depth: None,
                    frame_context: None,
                    ..*p
                };
                negative::apply_in(&mut img, s, Some(&tile.frame));
                local_tone::apply(&mut img, info, &tile);
                local::white_balance_for_nr(&mut img, info, s, p.signed_nr);
                local::apply_luminance_nr(&mut img, lum);
                img
            })
            .collect();
        nrc_joint::noise_of_owned_tiles(tiles)
    };
    if let Some(t) = t {
        eprintln!("    nr colour noise model ({} tiles): {:.0} ms", sampled.len(), t.elapsed().as_secs_f64() * 1e3);
    }
    Some(noise)
}

/// The noise at black of the whole frame, linear: the scale of the signed log the spot heal works in under process
/// V19 ([`Plan::signed_nr`], [`spots::apply_signed`]), kept in [`Plan::black`]. Measured like [`colour_noise`], on the
/// same fixed tiles of the frame (resampled), as the image the Classic spots are drawn on: the positive of a negative,
/// before the white balance, or after it and the local tone mapping when `after_wb` ([`Plan::spots_after_wb`]). So every
/// window of the frame heals alike, and in the default order Temperature and Tint leave it alone. It is the per-channel
/// deviation of the fitted noise model (Y plus the mean of
/// R−Y and B−Y) at the level where the signal equals its own noise, `c² = V(c)`. The intercept at
/// black alone is often zero (shot noise dominates, the fit is a line through the origin), which
/// would collapse the scale to the log floor while the shadows are really noisy; with a positive
/// intercept and no slope this is that intercept's deviation. `None` when no tile gave samples to measure.
///
/// The last few are kept: a plan asks for it on every render.
fn black_noise(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    (full, fw, fh): (&geometry::Frame, usize, usize),
    after_wb: bool,
) -> Option<f32> {
    static KEPT: Mutex<Vec<(u64, Option<f32>)>> = Mutex::new(Vec::new());
    const MOST: usize = 32;
    let wb = after_wb.then(|| (local::checked_wb(s), local::smooth_wb_tint(s)));
    let key = hash_of((
        spots_scale::fingerprint(src),
        format!("{full:?}"),
        (fw, fh),
        spots_keep::pre_spot_sections(s).1,
        (spots_keep::before_spots(info, s, after_wb), wb),
    ));
    if let Some((_, black)) = KEPT.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key) {
        return *black;
    }
    let black = black_noise_of(src, info, s, (full, fw, fh), after_wb);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|(k, _)| *k != key);
    kept.push((key, black));
    if kept.len() > MOST {
        kept.remove(0);
    }
    black
}

/// [`black_noise`], measured.
fn black_noise_of(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    (full, fw, fh): (&geometry::Frame, usize, usize),
    after_wb: bool,
) -> Option<f32> {
    let windows = nrc_joint::tiles(fw, fh);
    let sampled = full.sample_windows(src, fw, fh, &windows);
    let tiles: Vec<Rgb32f> = windows
        .into_iter()
        .zip(sampled)
        .map(|(t, mut img)| {
            let frame = if (t.w, t.h) == (fw, fh) { full.clone() } else { full.window(fw, fh, t) };
            negative::apply_in(&mut img, s, Some(&frame));
            if after_wb {
                local_tone::apply_in(&mut img, info, s, &frame);
                local::white_balance_for_nr(&mut img, info, s, true);
            }
            img
        })
        .collect();
    let n = nrc_joint::noise_of_tiles(&tiles);
    if n.ymax.iter().all(|y| *y <= 0.0) {
        return None;
    }
    // (V is non-decreasing and affine up to `ymax`, so the fixed-point iteration settles)
    let var = |y: f32| n.var(0, y) + 0.5 * (n.var(1, y) + n.var(2, y));
    let c = (0..64).fold(var(0.0).sqrt().max(1e-6), |c, _| var(c).sqrt());
    Some(c).filter(|c| c.is_finite() && *c > 0.0)
}

/// Evaluate white balance + YUV + high-pass noise residuals directly on the strided sample pixels
/// of `tiles` (bit-identical to `local::white_balance` + `nrc_joint::noise_of_tiles`, without
/// cloning or transforming the ~95 % of pixels the stride skips). `signed`: keep the negative half of the noise
/// ([`Plan::signed_nr`], `local::white_balance_for_nr`).
fn noise_from_wb_tiles(tiles: &[Rgb32f], wb: Option<[[f32; 3]; 3]>, signed: bool) -> nrc_joint::JointNoise {
    let total: usize = tiles.iter().map(Rgb32f::len).sum();
    let stride = nrc_joint::noise_sample_stride(total);
    let yuv_at = |tile: &Rgb32f, idx: usize| -> [f32; 3] {
        let Some(&p) = tile.data.get(idx) else { return [0.0; 3] };
        let c = match &wb {
            Some(m) => [
                m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
                m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
                m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
            ],
            None => p,
        };
        let c = if signed { c } else { c.map(|v| v.max(0.0)) };
        let y = lightcraft_color::luminance_2020(c);
        [y, c[0] - y, c[2] - y]
    };
    let sample_tile = |tile: &Rgb32f| -> Vec<nrc_joint::NoiseSample> {
        let mut out = Vec::new();
        if tile.width < 3 || tile.height < 3 {
            return out;
        }
        let w = tile.width;
        let h = tile.height;
        out.reserve(tile.len().div_ceil(stride));
        for index in (0..tile.len()).step_by(stride) {
            let (x, y) = (index % w, index / w);
            if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
                continue;
            }
            let c = yuv_at(tile, index);
            let mut residual = [[0.0f32; 3]; 3];
            let mut brightness = 0.0;
            let mut valid = true;
            for (scale, delta) in [1usize, 2, 4].into_iter().enumerate() {
                let d = delta.min(x).min(y).min(w - x - 1).min(h - y - 1);
                let ns = [yuv_at(tile, index - d), yuv_at(tile, index + d), yuv_at(tile, index - d * w), yuv_at(tile, index + d * w)];
                let mut m = [0.0f32; 3];
                for p in ns {
                    for i in 0..3 {
                        m[i] += 0.25 * p[i];
                    }
                }
                for i in 0..3 {
                    let diff = c[i] - m[i];
                    residual[scale][i] = diff * diff;
                }
                brightness += m[0] / 3.0;
                valid &= c.iter().chain(m.iter()).all(|v| v.is_finite());
            }
            if valid {
                out.push((brightness.max(0.0), residual));
            }
        }
        out
    };
    use rayon::prelude::*;
    let per_tile: Vec<Vec<nrc_joint::NoiseSample>> = tiles.par_iter().map(sample_tile).collect();
    let count: usize = per_tile.iter().map(Vec::len).sum();
    if count == 0 {
        return nrc_joint::noise_of_tiles(&[]);
    }
    let mut samples = Vec::with_capacity(count);
    for mut chunk in per_tile {
        samples.append(&mut chunk);
    }
    nrc_joint::noise_from_samples(samples)
}

/// Whether the scene-linear stage needs work only the CPU does (defringe, spot removal, Convert Negative).
pub fn lin_needs_cpu(s: &DevelopSettings, info: &SourceInfo) -> bool {
    let o = &s.optics;
    let defringe = s.section_enabled("optics") && (o.defringe_purple_amount > 0.0 || o.defringe_green_amount > 0.0);
    defringe || !s.spots.is_empty() || lin_needs_cpu_stage(info, s) || retouch_step::active(s)
}

/// Whether a GPU render runs the whole scene-linear stage through [`lin_cpu`]: the camera's local
/// tone mapping and Convert Negative are CPU-only and come before the white balance, so the
/// stages after them cannot be split between the two.
pub fn lin_needs_cpu_stage(info: &SourceInfo, s: &DevelopSettings) -> bool {
    local_tone::enabled(info, s) || negative::enabled(s)
}

/// The white-balanced, defringed, retouched image (before noise reduction): the CPU part of the
/// scene-linear stage, in place.
pub fn lin_cpu(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    lin_cpu_pre_retouch(img, info, p);
    retouch_step::apply(img, info, p);
}

/// [`lin_cpu`] up to the portrait retouching: the white-balanced, defringed image with its spots and red eye (the
/// image keyed by [`Plan::pre_retouch_key`]).
pub fn lin_cpu_pre_retouch(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    retouch_step::note_pre_retouch_run();
    let s = &*p.settings;
    if p.spots_at.paste.is_some() {
        // (a window whose spots are kept pastes them, issue #176)
        spots_keep::lin_cpu_pre_retouch(img, info, p, None);
        return;
    }
    if !p.spots_after_wb {
        // (which turns a negative into the positive first)
        spots_on_source(img, info, p);
        // (before the white balance: the gain's input is the as-shot development, as in the file)
        spots_keep::before_classic(img, info, p);
    } else {
        negative::apply_in(img, s, Some(&p.frame));
        let done = learned_spots(img, info, p);
        spots_keep::before_classic(img, info, p);
        spots::apply_except(img, &s.spots, &done, &p.frame, p.px_per_long, spots::HealMethod::of(s), p.black);
    }
    redeye::apply(img, &p.eyes);
}

/// The LaMa spots on the resampled source, before the white balance (the learned fill then depends on the picture
/// alone); which of them drew.
fn learned_spots(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Vec<bool> {
    let s = &*p.settings;
    let learned = learned_fill::current().filter(|_| s.spots.iter().any(spots_learned::is_learned));
    learned
        .map(|l| spots_learned::apply(img, &s.spots, &p.frame, p.px_per_long, native_long(info, p.src_long) as f64, &*l, p.draft))
        .unwrap_or_default()
}

/// Every spot on the resampled source (issue #184's order): the LaMa ones, then the Classic ones on what they left.
/// A negative becomes the positive before them.
pub(crate) fn spots_on_source(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    negative::apply_in(img, &p.settings, Some(&p.frame));
    let done = learned_spots(img, info, p);
    spots::apply_except(img, &p.settings.spots, &done, &p.frame, p.px_per_long, spots::HealMethod::of(&p.settings), p.black);
}

/// The picture the AI Defringe model reads ([`lightcraft_denoise::defringe`], docs/ai-defringe.md): `s` rendered for
/// `req` up to the Defringe stage (resampled, white balance, exposure, lateral chromatic aberration corrected), with
/// the Defringe sliders left out; and the frame it was sampled through, whose [`geometry::Frame::source_map`] says which
/// source pixel each plane of each of its pixels came from.
pub fn defringe_tap(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> (Rgb32f, geometry::Frame) {
    let effective = s.effective();
    let mut rendition = settings_for(&effective, req).into_owned();
    rendition.optics.defringe_purple_amount = 0.0;
    rendition.optics.defringe_green_amount = 0.0;
    rendition.optics.remove_ca = true;
    let plan = plan(src, info, &rendition, req);
    let mut img = plan.frame.sample(src, plan.w, plan.h);
    // `lin_cpu` up to the Defringe stage: retouching and red-eye come after it
    negative::apply_in(&mut img, &plan.settings, Some(&plan.frame));
    local_tone::apply(&mut img, info, &plan);
    local::white_balance(&mut img, info, &plan.settings);
    (img, plan.frame)
}

/// The settings a render of `s` for `req` uses: the HDR edit for an [`OutputDepth::F32Hdr`]
/// render, otherwise its SDR rendition (see [`DevelopSettings::sdr_rendition`]). Every renderer
/// (CPU and GPU) goes through this, so an SDR render of an HDR edit looks the same everywhere.
pub fn settings_for<'a>(s: &'a DevelopSettings, req: &RenderRequest) -> std::borrow::Cow<'a, DevelopSettings> {
    if req.depth == OutputDepth::F32Hdr { std::borrow::Cow::Borrowed(s) } else { s.sdr_rendition() }
}

/// Long edge (pixels) of the small HDR render [`hdr_histogram`] measures.
pub const HDR_HISTOGRAM_EDGE: usize = 384;

/// Long edge of the render that gives a slider drag its live HDR histogram (drafts have none: a
/// second render per tick would slow them down), run beside the drafts by the UI.
pub const HDR_HISTOGRAM_DRAG_EDGE: usize = 192;

/// The histogram of an HDR edit's HDR rendition for a preview request `req`: a small float HDR
/// render of the same framing ([`HDR_HISTOGRAM_EDGE`]), binned with SDR on the left half and the
/// whole HDR range ([`Hdr::MAX_EV_LIMIT`](lightcraft_develop::Hdr::MAX_EV_LIMIT) stops above SDR
/// white, whatever the headroom limit, so the scale stays put) on the right ([`Histogram::of_hdr`]). A preview of
/// an HDR edit shows its SDR rendition; this says how far its highlights go. `None` for SDR edits,
/// high-bit-depth, windowed and proofed requests (their histogram stays the image's).
pub fn hdr_histogram(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Option<Histogram> {
    // a drag's drafts keep their own histogram: a second render per tick would slow them down
    if !s.hdr.enabled || req.depth != OutputDepth::U8 || req.window.is_some() || req.proof.is_some() || req.quality == Quality::Draft {
        return None;
    }
    let k = (HDR_HISTOGRAM_EDGE as f64 / req.max_w.max(req.max_h).max(1) as f64).min(1.0);
    let size = |v: usize| ((v as f64 * k).round() as usize).max(1);
    let hreq = RenderRequest {
        max_w: size(req.max_w),
        max_h: size(req.max_h),
        depth: OutputDepth::F32Hdr,
        overlay: Overlay::None,
        proof: None,
        window: None,
        display: None,
        ..*req
    };
    let deep = render(src, info, s, &hreq).deep?;
    let DeepSamples::F32(v) = &deep.samples else { return None };
    Some(Histogram::of_hdr(v.as_chunks::<3>().0, lightcraft_develop::Hdr::MAX_EV_LIMIT as f32))
}

/// Render `src` with settings `s`.
pub fn render(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Rendered {
    render_impl(Src::Borrowed(src), info, s, req, None, None, None)
}

/// [`render`], reusing (and refreshing) the intermediate results in `cache`. The output is
/// identical to [`render`]'s.
pub fn render_cached(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, cache: &StageCache) -> Rendered {
    render_impl(Src::Shared(src), info, s, req, Some(cache), None, None)
}

/// The planes `ask` names, as the render for `req` evaluates the masks (each with its Amount applied), without finishing the
/// photo: the masks' own work only, reusing `cache` as [`render_cached`] does. When the asker already holds them
/// ([`masks::PlanesAsk::known`] is the signature) none are made. The planes are the render's size (the window's for a windowed
/// request).
pub fn mask_planes(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    cache: Option<&StageCache>,
    ask: &masks::PlanesAsk,
) -> masks::PlanesOut {
    let mut job = PlanesJob { ask, out: None };
    render_impl(Src::Shared(src), info, s, req, cache, None, Some(&mut job));
    job.out.unwrap_or(masks::PlanesOut { signature: 0, planes: Some(Vec::new()) })
}

/// A request for mask planes handed to [`render_impl`], and its answer.
struct PlanesJob<'a> {
    ask: &'a masks::PlanesAsk,
    out: Option<masks::PlanesOut>,
}

enum Src<'a> {
    Borrowed(&'a Rgb32f),
    Shared(&'a Arc<Rgb32f>),
}

impl Src<'_> {
    fn image(&self) -> &Rgb32f {
        match self {
            Src::Borrowed(r) => r,
            Src::Shared(a) => a,
        }
    }
}

// `Instant::now()` panics on wasm32-unknown-unknown: only read the clock when profiling.
fn lap(what: &str, t: &mut Option<std::time::Instant>) {
    if let Some(t) = t {
        eprintln!("  {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        *t = std::time::Instant::now();
    }
}

/// Run the whole-frame CPU stages of an existing render plan, including mask
/// evaluation. A GPU finish can then consume arbitrary rows without halos.
pub fn prepare_for_finish(src_img: &Rgb32f, info: &SourceInfo, plan: &Plan<'_>, req: &RenderRequest) -> Prepared {
    prepare_cpu(&Src::Borrowed(src_img), info, plan, req, None, false, &mut None).prep
}

/// [`prepare_cpu`]'s result.
struct PreparedCpu {
    prep: Prepared,
    /// The image before the retouch step, for a Portrait slider's ⌥-drag map (`retouch_effect`).
    overlay_pre: Option<Arc<Rgb32f>>,
}

/// Every stage ahead of the per-pixel one. `planes_only`: the masks alone are wanted ([`mask_planes`]), so no edge is
/// decontaminated.
fn prepare_cpu(
    src: &Src<'_>,
    info: &SourceInfo,
    plan: &Plan<'_>,
    req: &RenderRequest,
    cache: Option<&StageCache>,
    planes_only: bool,
    t: &mut Option<std::time::Instant>,
) -> PreparedCpu {
    let src_img = src.image();
    let Plan { ref frame, w, h, px_per_long, detail_scale, geo, lin_key, .. } = *plan;
    let s = &*plan.settings;

    let shared = match (src, cache) {
        (Src::Shared(a), Some(c)) => Some((*a, c)),
        _ => None,
    };
    let cached = shared.and_then(|(a, c)| c.get(a, geo));
    let sampled = match &cached {
        Some(e) => e.sampled.clone(),
        None => Arc::new(frame.sample(src_img, w, h)),
    };
    lap("sample", t);

    let mut colour_noise = cached
        .as_ref()
        .and_then(|e| e.colour_noise)
        .filter(|(k, _)| *k == plan.noise_key)
        .or_else(|| cache.and_then(|c| c.noise.get(plan.noise_key)));
    // (with retouching on, the image before it is kept: a Portrait slider starts from it, fork
    // `fork/perf-portrait-draft.md`)
    let kept_pre_retouch = cached
        .as_ref()
        .and_then(|e| e.pre_retouch.clone())
        .filter(|(k, _)| retouch_step::active(s) && *k == plan.pre_retouch_key)
        .and_then(|(k, kept)| kept.get().map(|img| (k, kept, img)));
    let mut pre_retouch = None;
    // (a Portrait slider's ⌥-drag map retouches the image before the step again, `retouch_effect`)
    let wants_pre = matches!(req.overlay, Overlay::RetouchEffect { .. });
    let mut overlay_pre: Option<Arc<Rgb32f>> = None;
    let (lin, lin_key) = match cached.as_ref().and_then(|e| e.lin.clone()).filter(|(k, _)| *k == lin_key || (plan.draft && *k == plan.full_keys.lin))
    {
        Some((k, img)) => {
            if wants_pre {
                overlay_pre = kept_pre_retouch.as_ref().map(|(_, _, img)| img.clone());
            }
            pre_retouch = kept_pre_retouch.map(|(k, kept, _)| (k, kept));
            (img, k)
        }
        None => {
            let mut img = match (shared, &kept_pre_retouch) {
                (Some(_), Some((_, _, pre))) => (**pre).clone(),
                (Some((a, c)), None) => {
                    let mut img = (*sampled).clone();
                    let kept = spots_keep::lin_cpu_pre_retouch(&mut img, info, plan, c.spots.get(a, geo).as_deref());
                    let bytes = kept.as_ref().map_or(0, |k| k.bytes());
                    c.spots.put(a, geo, kept, bytes);
                    img
                }
                // Without a cache the resampled buffer is ours: work on it in place.
                (None, _) => {
                    let mut img = Arc::unwrap_or_clone(sampled.clone());
                    lin_cpu_pre_retouch(&mut img, info, plan);
                    img
                }
            };
            if shared.is_some() && retouch_step::active(s) {
                pre_retouch = Some(match kept_pre_retouch {
                    Some((k, kept, _)) => (k, kept),
                    None => {
                        let bytes = img.data.len() * std::mem::size_of::<[f32; 3]>();
                        (plan.pre_retouch_key, kept_budget::Kept::new(Arc::new(img.clone()), &[(&kept_budget::HOST, bytes)]))
                    }
                });
            }
            if wants_pre {
                overlay_pre = Some(Arc::new(img.clone()));
            }
            retouch_step::apply(&mut img, info, plan);
            if draft_fast_colour_nr(plan) {
                // (the quick blur works on each pixel's own chromaticity, which noise below black has none of)
                if plan.signed_nr {
                    local::clamp_after_nr(&mut img);
                }
                let (lum, col) = local::nr_params(s, detail_scale);
                local::apply_nr(&mut img, lum, col);
            } else {
                if colour_noise.is_none() {
                    colour_noise = self::colour_noise_memo(src_img, info, plan, cache.map(|c| &c.noise)).map(|n| (plan.noise_key, n));
                    if let (Some(c), Some(n)) = (cache, colour_noise) {
                        c.noise.put(n);
                    }
                }
                local::denoise(&mut img, s, detail_scale, colour_noise.as_ref().map(|c| &c.1));
            }
            if plan.signed_nr {
                local::clamp_after_nr(&mut img);
            }
            lens_blur::apply_with(&mut img, s, frame, px_per_long, plan.mattes.as_deref(), plan.lens_subject.as_deref());
            (Arc::new(img), lin_key)
        }
    };
    lap("wb/spots/nr", t);
    // (the masks of the view's last render, whatever its window or scale: they hold the earlier windows' and scales' too, so a
    // pan back or a zoom to a scale seen before finds them; the alpha key holds the frame, issue #175)
    let mut alphas = shared.and_then(|(a, c)| c.latest_masks(a)).or_else(|| cached.as_ref().map(|e| e.masks.clone())).unwrap_or_default();
    let kept_split = cached.as_ref().map(|e| e.split.clone()).unwrap_or_default();
    let mut planes = match cached.map(|e| e.planes) {
        Some(p) if p.key == lin_key => p,
        // A draft while noise reduction changes (a slider drag): the wide, edge-aware planes of the
        // image before the change stand in (noise reduction barely moves a blur that wide); the
        // per-pixel log luminance and the fine texture band are redone. Keyed so a full-quality
        // render never takes them.
        Some(p) if req.quality == Quality::Draft && p.pre_nr == plan.pre_nr_key => p.for_other_nr(),
        _ => local::Planes { key: lin_key, pre_nr: plan.pre_nr_key, ..Default::default() },
    };
    let keys = plan.alpha_keys();
    // (a stored selection's edges follow the resampled photo: a later edit builds no AI mask again, issue #175)
    alphas.guide_from(geo, &sampled);
    let mut prep = local::prepare(lin.clone(), &plan.into(), req.quality, &mut planes, (&mut alphas, keys));
    // (fork, issue #288: Relight's light, as local adjustments after the masks)
    prep.masks.extend(relight::masks(plan));
    if let Some(a) = plan.fixed_air {
        prep.air = a;
    }
    prep.hs_range = plan.hs_range;
    prep.recolor.clone_from(&plan.recolor);
    let ev = s.light.exposure as f32;
    let split_key = |m: &lightcraft_develop::Mask| decontam::split_key(lin_key, masks::alpha_key(m, keys, ev), px_per_long);
    // (a request for mask planes draws nothing: it keeps the edges for the next render)
    let split = if planes_only {
        kept_split
    } else {
        let (split, used) = decontam::splits(&prep, &s.masks, split_key, &kept_split);
        prep.split = split;
        used
    };
    lap("prepare", t);
    if let Some((a, c)) = shared {
        c.put(CacheEntry {
            src: Arc::downgrade(a),
            geo,
            sampled,
            lin: Some((lin_key, lin)),
            pre_retouch,
            colour_noise,
            planes,
            masks: alphas,
            split,
        });
    }
    PreparedCpu { prep, overlay_pre }
}

/// `input`: stop at the selected Tone Curve's input ([`curve_input`]). `alphas_out`: stop after the masks and answer the
/// request for their planes instead of finishing the photo (the returned [`Rendered`] is then empty; see [`mask_planes`]).
fn render_impl(
    src: Src<'_>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    cache: Option<&StageCache>,
    input: Option<curve_input::CurveInput>,
    alphas_out: Option<&mut PlanesJob<'_>>,
) -> Rendered {
    // sections switched off with their eye render as if at their defaults (issue #316)
    let effective = s.effective();
    let edit: &DevelopSettings = &effective;
    let rendition = settings_for(edit, req);
    let s: &DevelopSettings = &rendition;
    let mut t = profiling().then(std::time::Instant::now);
    let src_img = src.image();
    let plan = plan_kept(src_img, info, s, req, cache.map(|c| &c.spot_finals));
    let PreparedCpu { prep, overlay_pre } = prepare_cpu(&src, info, &plan, req, cache, alphas_out.is_some(), &mut t);
    let depth_field = plan.depth.as_ref().map(|d| d.field.as_ref());
    if let Some(job) = alphas_out {
        let signature = masks::planes_signature(&plan, src_img as *const Rgb32f as usize, job.ask.want);
        let planes = (job.ask.known != Some(signature)).then(|| {
            let ev = plan.settings.light.exposure as f32;
            masks::wanted(&plan.settings.masks, job.ask.want)
                .map(|m| {
                    // (a hidden mask is not in the render's masks: evaluated here, as the overlay always did)
                    let p = match prep.masks.iter().find(|e| e.id == m.id) {
                        Some(e) => e.plane(),
                        None => {
                            let mut p = masks::evaluate_one_with_depth(
                                m,
                                &plan.frame,
                                plan.w,
                                plan.h,
                                &prep.img,
                                &prep.log_l,
                                ev,
                                plan.mattes.as_deref(),
                                depth_field,
                            );
                            let amount = (m.adjust.amount / 100.0) as f32;
                            if (amount - 1.0).abs() > 1e-6 {
                                p.data.iter_mut().for_each(|v| *v *= amount);
                            }
                            p
                        }
                    };
                    (m.id, plan.keep.map_or(p.clone(), |k| p.crop(k.x, k.y, k.w, k.h)))
                })
                .collect()
        });
        job.out = Some(masks::PlanesOut { signature, planes });
        let none = Rgba8 { width: 0, height: 0, data: Vec::new() };
        return Rendered { histogram: Histogram::of_srgb8(&none), image: none, deep: None };
    }
    if let Some(input) = input {
        return curve_input::finish(&prep, &plan, info, req, input);
    }
    if req.depth != OutputDepth::U8 {
        let deep = finish::finish_deep(&prep, &plan, info, req);
        let deep = match plan.keep {
            Some(k) => deep.crop(k.x, k.y, k.w, k.h),
            None => deep,
        };
        let image = deep.to_rgba8();
        let histogram = Histogram::of_srgb8(&image);
        lap("finish (deep)", &mut t);
        return Rendered { image, histogram, deep: Some(deep) };
    }
    let image = finish::finish(&prep, &plan, info, req);
    lap("finish", &mut t);
    let cut = |i: &Rgba8| match plan.keep {
        Some(k) => i.crop(k.x, k.y, k.w, k.h),
        None => i.clone(),
    };
    let histogram = match plan.keep {
        Some(_) => Histogram::of_srgb8(&cut(&image)),
        None => Histogram::of_srgb8(&image),
    };
    lap("histogram", &mut t);
    let mut image = image;
    let mask = overlay_alpha(req.overlay, &plan, &prep, info, (src_img, overlay_pre.as_deref()));
    let masks = overlay_alphas_all(req.overlay, &plan, &prep);
    let refs: Option<Vec<&Plane>> = masks.as_ref().map(|m| m.iter().map(|c| c.as_ref()).collect());
    visualize::apply_borrowed(&mut image, req.overlay, &plan, mask.as_ref(), refs.as_deref());
    let mut image = if plan.keep.is_some() { cut(&image) } else { image };
    if req.overlay == Overlay::HdrRange && edit.hdr.enabled {
        // the HDR rendition of the same request says how far above SDR white each pixel goes
        let hreq = RenderRequest { depth: OutputDepth::F32Hdr, overlay: Overlay::None, proof: None, ..*req };
        if let Some(hdr) = render(src_img, info, edit, &hreq).deep {
            visualize::hdr_range(&mut image, &hdr, req.space.luma());
        }
        lap("visualize hdr", &mut t);
    }
    Rendered { image, histogram, deep: None }
}

/// A render fitting `req` in the space a colour-range mask compares in (OkLab of the exposed scene colours through
/// [`masks::tonemap_for_select`]), its size, and normalized image points `pts` in its pixels.
fn color_range_space(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    pts: &[lightcraft_geom::Point],
) -> (usize, usize, Vec<[f32; 3]>, Vec<lightcraft_geom::Point>) {
    // Pick from the same settings as the render: disabled panels contribute nothing, and an
    // SDR preview of an HDR edit includes the SDR rendition's exposure offset.
    let effective = s.effective();
    let rendition = settings_for(&effective, req);
    let plan = plan(src, info, &rendition, req);
    let mut img = plan.frame.sample(src, plan.w, plan.h);
    lin_cpu(&mut img, info, &plan);
    if plan.signed_nr {
        // Signed samples are clamped to black only after noise reduction, as the render does: clamped first, the
        // noise of a dark area no longer averages out and tints the picked colour (#5639).
        local::denoise(&mut img, &plan.settings, plan.detail_scale, colour_noise(src, info, &plan).as_ref());
        local::clamp_after_nr(&mut img);
    }
    let to_out = plan.frame.norm_to_out(plan.w, plan.h);
    let gain = (plan.settings.light.exposure as f32).exp2();
    let labs = img.data.iter().map(|c| lightcraft_color::perceptual::oklab_from_2020(masks::tonemap_for_select(c.map(|v| v * gain)))).collect();
    (plan.w, plan.h, labs, pts.iter().map(|p| to_out.apply(*p)).collect())
}

/// The colours of the pixels `x0..x1 × y0..y1` of a `w`-wide plane of `labs`.
fn labs_in(labs: &[[f32; 3]], w: usize, (x0, x1): (usize, usize), (y0, y1): (usize, usize)) -> Vec<[f32; 3]> {
    (y0..y1).flat_map(|y| (x0..x1).filter_map(move |x| labs.get(y * w + x).copied())).collect()
}

/// The colour a colour-range mask would sample at normalized image point `p` (OkLab of the
/// exposed scene colours, as [`MaskShape::ColorRange`](lightcraft_develop::MaskShape) compares
/// them): the median of a small neighbourhood of a render fitting `req` (0.6 % of its long edge around the point, so
/// noise, texture or a stray pixel do not decide it). `None` outside the image.
pub fn color_range_sample(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, p: lightcraft_geom::Point) -> Option<[f64; 3]> {
    let (w, h, labs, at) = color_range_space(src, info, s, req, &[p]);
    let o = at.first()?;
    let (cx, cy) = (o.x.floor(), o.y.floor());
    if !(cx >= 0.0 && cy >= 0.0 && cx < w as f64 && cy < h as f64) {
        return None;
    }
    let (cx, cy, r) = (cx as usize, cy as usize, masks::color_range::pick_radius(w, h));
    let near = labs_in(&labs, w, (cx.saturating_sub(r), (cx + r + 1).min(w)), (cy.saturating_sub(r), (cy + r + 1).min(h)));
    masks::color_range::median(&near)
}

/// The colours (at most `max`) a colour-range mask would sample from the box between normalized image points `a` and
/// `b` (a drag with the eyedropper): enough to cover the colours in it ([`masks::color_range::representatives`]).
/// `None` when the box misses the image.
pub fn color_range_box(
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    (a, b): (lightcraft_geom::Point, lightcraft_geom::Point),
    max: usize,
) -> Option<Vec<[f64; 3]>> {
    let (w, h, labs, at) = color_range_space(src, info, s, req, &[a, b]);
    let (p, q) = (at.first()?, at.get(1)?);
    let span = |u: f64, v: f64, n: usize| -> Option<(usize, usize)> {
        // (a box wholly left of or above the photo, in the margin around it, misses it: not its edge pixels)
        if u.max(v) <= 0.0 {
            return None;
        }
        let (lo, hi) = (u.min(v).floor().max(0.0), u.max(v).ceil().min(n as f64));
        // (at least the pixel under a box thinner than one)
        let hi = if hi <= lo { lo + 1.0 } else { hi };
        (lo.is_finite() && hi.is_finite() && lo < n as f64).then(|| (lo as usize, (hi as usize).min(n)))
    };
    let (xs, ys) = (span(p.x, q.x, w)?, span(p.y, q.y, h)?);
    let reps = masks::color_range::representatives(&labs_in(&labs, w, xs, ys), max);
    (!reps.is_empty()).then_some(reps)
}

/// The plane an overlay shows: a sharpening view's detail plane, the alpha of a mask overlay
/// (the one the render evaluated, or for a hidden mask a fresh evaluation), or what a Portrait slider changes (from the
/// source and the image before the retouch step, `pre`, when the render has it).
fn overlay_alpha(o: Overlay, plan: &Plan<'_>, prep: &Prepared, info: &SourceInfo, (src, pre): (&Rgb32f, Option<&Rgb32f>)) -> Option<Plane> {
    if let Overlay::RetouchEffect { feature, control, face } = o {
        return retouch_effect::effect(src, pre, info, plan, feature, control, face);
    }
    if o.reads_detail() {
        let v3 = plan.settings.process >= lightcraft_develop::Process::V3.version();
        let band = if v3 { prep.sharpen_blur.as_deref() } else { prep.texture_blur.as_deref() };
        return visualize::sharpen_plane(o, &plan.settings, &prep.log_l, band, plan.px_per_long, plan.detail_scale);
    }
    let m = o.mask(&plan.settings)?;
    if let Some(e) = prep.masks.iter().find(|e| e.id == m.id) {
        return Some(e.plane());
    }
    let ev = plan.settings.light.exposure as f32;
    let depth = plan.depth.as_ref().map(|d| d.field.as_ref());
    Some(masks::evaluate_one_with_depth(m, &plan.frame, plan.w, plan.h, &prep.img, &prep.log_l, ev, plan.mattes.as_deref(), depth))
}

/// The alpha planes an `Overlay::AllMasks` shows: one per visible mask that has components,
/// borrowing the render's own evaluation where available (a fresh evaluation otherwise), so no plane is copied twice.
fn overlay_alphas_all<'a>(o: Overlay, plan: &Plan<'_>, prep: &'a Prepared) -> Option<Vec<Cow<'a, Plane>>> {
    if !matches!(o, Overlay::AllMasks { .. }) {
        return None;
    }
    let ev = plan.settings.light.exposure as f32;
    let depth = plan.depth.as_ref().map(|d| d.field.as_ref());
    let mut out = Vec::new();
    // the same first `max_masks` the render evaluates, so an over-cap document shows the same masks on every backend
    for m in masks::evaluated(&plan.settings.masks, &plan.frame, prep.img.width, prep.img.height) {
        if let Some(e) = prep.masks.iter().find(|e| e.id == m.id) {
            out.push(Cow::Owned(e.plane()));
        } else {
            out.push(Cow::Owned(masks::evaluate_one_with_depth(
                m,
                &plan.frame,
                plan.w,
                plan.h,
                &prep.img,
                &prep.log_l,
                ev,
                plan.mattes.as_deref(),
                depth,
            )));
        }
    }
    Some(out)
}

/// Convenience: render a before/after pair side by side is up to the UI; this renders "before"
/// (default look, keeping the crop so framing matches, under the photo's own rendering process).
pub fn before_settings(s: &DevelopSettings) -> DevelopSettings {
    let mut b = DevelopSettings { crop: s.crop, orientation: s.orientation, process: s.process, ..DevelopSettings::default() };
    b.wb = lightcraft_develop::WhiteBalance { mode: lightcraft_develop::WbMode::AsShot, ..b.wb };
    b
}

/// `LIGHTCRAFT_PROFILE` is set: print per-stage timings to stderr.
pub fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIGHTCRAFT_PROFILE").is_some())
}

/// Run `f`, printing its duration under `LIGHTCRAFT_PROFILE`.
pub(crate) fn timed<R>(what: &str, f: impl FnOnce() -> R) -> R {
    if !profiling() {
        return f();
    }
    let t = std::time::Instant::now();
    let r = f();
    eprintln!("    {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    r
}

pub(crate) fn for_rows<T: Send>(data: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync + Send) {
    par_rows(data, w, f)
}

/// `plan` must keep the output box the caller (export) already decided instead of
/// re-fitting it: `Frame::fit` passes a box through unchanged only when it matches
/// the *decoded* frame's aspect within rounding slack (geometry.rs:189-191), so a
/// reduced source whose aspect rounds differently (a 149 x 100 proxy of a 240 x 160
/// photo) makes `plan` return a size a pixel off from the box (issue #1042).
#[cfg(test)]
#[test]
fn plan_preserves_matching_box_size() {
    let src = Rgb32f::from_fn(149, 100, |_, _| [0.5; 3]);
    let info = SourceInfo { native_long: Some(240), ..SourceInfo::default() };
    let s = DevelopSettings::default();
    let fitted = plan(&src, &info, &s, &RenderRequest::fit(240, 160));
    assert_eq!((fitted.w, fitted.h), (238, 160));
    let req = RenderRequest::exact(240, 160);
    let p = plan(&src, &info, &s, &req);
    assert_eq!((p.w, p.h), (240, 160));
    // an embedded preview of another shape keeps its shape: an exact box must not stretch it
    let preview = Rgb32f::from_fn(120, 100, |_, _| [0.5; 3]);
    let p = plan(&preview, &info, &s, &req);
    assert_eq!((p.w, p.h), (192, 160));
}

#[cfg(test)]
mod color_table_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_color_swap_render;
#[cfg(test)]
mod tests_decontam;
#[cfg(test)]
mod tests_geometry;
#[cfg(test)]
mod tests_grain;
#[cfg(test)]
mod tests_hdr;
#[cfg(test)]
mod tests_learned_fill;
#[cfg(test)]
mod tests_legacy;
#[cfg(test)]
mod tests_light;
#[cfg(test)]
mod tests_local;
#[cfg(test)]
mod tests_macos_wb;
#[cfg(test)]
mod tests_mask_geometry;
#[cfg(test)]
mod tests_nr_scale;
#[cfg(test)]
mod tests_proraw;
#[cfg(test)]
mod tests_recolor_render;
#[cfg(test)]
mod tests_relight;
#[cfg(test)]
mod tests_relight_presets;
#[cfg(test)]
mod tests_relight_sky;
#[cfg(test)]
mod tests_relight_water;
#[cfg(test)]
mod tests_retouch_blemish;
#[cfg(test)]
mod tests_retouch_cache;
#[cfg(test)]
mod tests_retouch_glare;
#[cfg(test)]
mod tests_retouch_refine;
#[cfg(test)]
mod tests_retouch_teeth_lips;
#[cfg(test)]
mod tests_sharpen;
#[cfg(test)]
mod tests_sharpen_mask;
#[cfg(test)]
mod tests_signed_retouch;
#[cfg(test)]
mod tests_slider_strength;
#[cfg(test)]
mod tests_spot_hidden;
#[cfg(test)]
mod tests_spot_order;
#[cfg(test)]
mod tests_spot_reuse;
#[cfg(test)]
mod tests_tone;
#[cfg(test)]
mod tests_tone_sliders;
#[cfg(test)]
mod tests_window;
