//! CPU ↔ GPU equivalence: the same settings rendered by the CPU pipeline (the reference) and by
//! `lightcraft_gpu::render`, compared in 8-bit sRGB.
//!
//! Bounds (documented in `docs/gpu-pipeline.md`): mean |Δ| < 0.5 LSB and max |Δ| ≤ 3 LSB per
//! channel for every case. Skips (passes with a note) when no GPU adapter exists;
//! `LIGHTCRAFT_GPU_ALLOW_SOFTWARE=1` runs them on a software adapter (lavapipe, WARP) instead.

use std::sync::Arc;

use lightcraft_develop::{
    BrushStroke, DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, Process, Spot, Treatment, VignetteStyle, WbMode, Wheel,
};
use lightcraft_geom::{Orientation, Point, Rect};
use lightcraft_pipeline::{Quality, RenderRequest, SourceInfo, StageCache, render};
use lightcraft_raster::{Rgb32f, Rgba8};

const MEAN_LSB: f64 = 0.5;
const MAX_LSB: u8 = 3;
/// Float renders have no dither to allow for: the bounds of [`check_hdr`], in 8-bit steps.
const HDR_MEAN_STEPS: f64 = 0.02;
const HDR_MAX_STEPS: f64 = 1.0;

fn gpu() -> bool {
    let ok = lightcraft_gpu::available();
    if !ok {
        let why = lightcraft_gpu::unavailable_reason().unwrap_or_default();
        // no adapter (CI) skips; an adapter whose kernels don't build is a bug in them
        assert!(!why.contains("kernels failed to build"), "{why}");
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
    }
    // which card the comparisons ran on (`LIGHTCRAFT_GPU_ADAPTER` picks one on a machine with two)
    static NAMED: std::sync::Once = std::sync::Once::new();
    NAMED.call_once(|| eprintln!("GPU equivalence tests on {}", lightcraft_gpu::adapter_name().unwrap_or_default()));
    ok
}

fn check_v3_luminance_cutoff(chroma: f32, pixel: [f32; 3], expected: [u8; 4]) {
    if !gpu() {
        return;
    }
    // These uniform nonnegative sources expose cancellation after camera chroma scaling
    // and Contrast, just below the positive Blacks luminance cutoff.
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = (i + 1) as f32 / 33.0;
        [x, x]
    }))
    .unwrap()
    .with_chroma([chroma; 8])
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let src = Arc::new(Rgb32f::filled(64, 64, pixel));
    let mut s = DevelopSettings { process: Process::V4.version(), ..Default::default() };
    s.light.contrast = 100.0;
    s.light.blacks = 80.0;
    let req = RenderRequest::fit(64, 64);
    let cpu = render(&src, &info, &s, &req).image;
    let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("GPU render without CPU fallback").image;
    for image in [&cpu, &gpu] {
        // (8-bit output is dithered: a flat source varies by a level)
        assert!(image.data.iter().all(|p| p.iter().zip(image.data[0]).all(|(a, b)| a.abs_diff(b) <= 1)));
        for (actual, expected) in image.data[0].into_iter().zip(expected) {
            assert!(actual.abs_diff(expected) <= 1, "chroma {chroma}: {:?}, expected {expected}", image.data[0]);
        }
    }
    let (_, max, _) = diff(&cpu, &gpu);
    assert!(max <= 1, "chroma {chroma}: CPU {:?}, GPU {:?}", cpu.data[0], gpu.data[0]);
}

#[test]
fn v3_luminance_cutoff_chroma_2() {
    check_v3_luminance_cutoff(2.0, [0.023_433_316, 0.000_071_107_73, 0.005_175_675], [27, 0, 8, 255]);
}

#[test]
fn v3_luminance_cutoff_chroma_4() {
    check_v3_luminance_cutoff(4.0, [0.035_338_085, 0.000_048_468_723, 0.010_193_758], [47, 0, 19, 255]);
}

#[test]
fn warm_green_wb_zero_crossing_gpu_matches_cpu_on_v10() {
    if !gpu() {
        return;
    }
    let src = scene(2, 160, 120);
    let info = SourceInfo { as_shot_temp: 5500.0, as_shot_tint: 0.0, ..Default::default() };
    let req = RenderRequest::fit(160, 120);
    // Test normal WB, positive s[2] > 0, and negative s[2] <= 0 across the zero crossing on Process::V10.
    for (temp, tint) in [(5500.0, 10.0), (2000.0, 0.0), (2000.0, 30.0), (3000.0, 100.0)] {
        let mut s = DevelopSettings { process: Process::V10.version(), ..Default::default() };
        assert_eq!(s.process.process(), Process::V10);
        (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, temp, tint);
        let cpu = render(&src, &info, &s, &req).image;
        let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("GPU render without CPU fallback").image;
        let (mean, max, _) = diff(&cpu, &gpu);
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "{temp} K tint {tint}: mean {mean:.3}, max {max}");
    }
}

#[test]
fn tone_curves_1024_lut_gpu_matches_cpu_without_fallback() {
    if !gpu() {
        return;
    }
    let src = scene(2, 160, 120);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let mut s = DevelopSettings::default();
    s.curve.highlights = -30.0;
    s.curve.shadows = 25.0;
    s.curve.master = vec![Point::new(0.0, 0.05), Point::new(0.5, 0.58), Point::new(1.0, 0.95)];
    s.curve.red = vec![Point::new(0.0, 0.0), Point::new(0.4, 0.45), Point::new(1.0, 1.0)];
    s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.42), Point::new(1.0, 1.0)];
    s.curve.refine_saturation = 25.0;
    let req = RenderRequest::fit(160, 120);
    let cpu = render(&src, &info, &s, &req).image;
    let gpu = lightcraft_gpu::try_render(&src, &info, &s, &req, None).expect("1024-entry tone curves must run on GPU without CPU fallback").image;
    let (mean, max, _) = diff(&cpu, &gpu);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "mean {mean:.3}, max {max}");
}

#[test]
fn camera_tone_and_relative_wb() {
    if !gpu() {
        return;
    }
    let src = scene(2, 320, 240);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, relative_wb: true, camera_tone: Some(curve), ..Default::default() };
    let mut s = DevelopSettings::default();
    check("camera tone neutral", &src, &info, &s, &RenderRequest::fit(320, 240));
    s.light.exposure = 1.0;
    s.light.contrast = 40.0;
    s.wb.mode = WbMode::Custom;
    s.wb.temp = 8000.0;
    check("camera tone edited", &src, &info, &s, &RenderRequest::fit(320, 240));
    // each process's shoulder past the last knot, with highlights lifted into it (issue #1632)
    for p in Process::ALL {
        let mut lifted = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
        lifted.light.exposure = 2.0;
        check(&format!("camera tone {p:?} exposure +2"), &src, &info, &lifted, &RenderRequest::fit(320, 240));
    }
    // Apple ProRAW's profile tone curve in Lightroom's chain: per channel, hue-preserving
    let proraw = SourceInfo { proraw: Some(proraw_tone()), relative_wb: false, ..info.clone() };
    let mut lr = DevelopSettings { process: Process::V17.version(), ..s.clone() };
    assert!(lightcraft_pipeline::proraw::active(&lr, &proraw).is_some());
    check("ProRAW edited", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    let neutral = DevelopSettings { process: Process::V17.version(), ..DevelopSettings::default() };
    check("ProRAW neutral", &src, &proraw, &neutral, &RenderRequest::fit(320, 240));
    (lr.light.highlights, lr.light.shadows, lr.light.whites, lr.light.blacks) = (-36.0, 39.0, -28.0, 22.0);
    check("ProRAW tone sliders", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    (lr.light.contrast, lr.light.whites, lr.light.blacks) = (0.0, 0.0, 0.0);
    check("ProRAW highlights / shadows", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    (lr.light.contrast, lr.light.whites) = (40.0, 30.0);
    check("ProRAW highlights / shadows with contrast", &src, &proraw, &lr, &RenderRequest::fit(320, 240));
    // a camera chroma curve: richer shadows, highlights bleached toward white
    let curve = curve.with_chroma([1.4, 1.3, 1.1, 1.0, 0.7, 0.4, 0.25, 0.2]).unwrap();
    let info = SourceInfo { camera_tone: Some(curve), ..info };
    check("camera chroma curve", &src, &info, &DevelopSettings::default(), &RenderRequest::fit(320, 240));
    check("camera chroma curve edited", &src, &info, &s, &RenderRequest::fit(320, 240));
}

/// An Apple ProRAW-like profile tone curve for Lightroom's chain (`lightcraft_pipeline::proraw`).
fn proraw_tone() -> Arc<lightcraft_pipeline::proraw::ProRawTone> {
    let n = lightcraft_pipeline::proraw::PRORAW_TONE_KNOTS;
    let knots = (0..n)
        .map(|i| {
            let x = 2f32.powf(-12.0 + 12.0 * i as f32 / (n - 1) as f32);
            [x, (x.powf(0.6) * 0.98).min(0.9995)]
        })
        .collect();
    Arc::new(lightcraft_pipeline::proraw::ProRawTone::new(knots, -0.3, Some(-4.0)).unwrap())
}

fn scene(i: usize, w: usize, h: usize) -> Arc<Rgb32f> {
    Arc::new(lightcraft_scenes::demo_library()[i].render(w, h))
}

/// (mean |Δ|, max |Δ|, share of channels with |Δ| > 1).
fn diff(a: &Rgba8, b: &Rgba8) -> (f64, u8, f64) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let (mut sum, mut max, mut over) = (0u64, 0u8, 0u64);
    for (p, q) in a.data.iter().zip(&b.data) {
        for c in 0..3 {
            let d = p[c].abs_diff(q[c]);
            sum += d as u64;
            max = max.max(d);
            over += (d > 1) as u64;
        }
    }
    let n = (a.data.len() * 3) as f64;
    (sum as f64 / n, max, over as f64 / n)
}

fn check(name: &str, src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> (f64, u8) {
    let cpu = render(src, info, s, req).image;
    let gpu = lightcraft_gpu::render(src, info, s, req, None).expect("gpu render");
    let (mean, max, over) = diff(&cpu, &gpu.image);
    eprintln!("{name:<28} {}x{}  mean {mean:.4}  max {max}  >1: {:.4}%", cpu.width, cpu.height, over * 100.0);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "{name}: mean {mean:.4} LSB, max {max} LSB");
    (mean, max)
}

/// [`check`] for gamut-warning renders: a warning is a hard decision at the gamut boundary, so a
/// pixel sitting exactly on it may be painted by one renderer and not the other (float rounding).
/// Such flips are allowed for at most 0.01 % of the pixels; everything else is held to [`check`]'s bounds.
fn check_warned(name: &str, src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) {
    let cpu = render(src, info, s, req).image;
    let gpu = lightcraft_gpu::render(src, info, s, req, None).expect("gpu render");
    let (mean, _, over) = diff(&cpu, &gpu.image);
    let flips = cpu.data.iter().zip(&gpu.image.data).filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > MAX_LSB)).count();
    let share = flips as f64 / cpu.data.len() as f64;
    eprintln!("{name:<28} {}x{}  mean {mean:.4}  >1: {:.4}%  boundary flips {flips}", cpu.width, cpu.height, over * 100.0);
    assert!(mean < MEAN_LSB && share <= 1e-4, "{name}: mean {mean:.4} LSB, {flips} pixels differ by more than {MAX_LSB} LSB");
}

type Edit = fn(&mut DevelopSettings);

#[test]
fn curve_input_matches_the_gpu_prefix_and_keeps_later_operations_out() {
    use lightcraft_pipeline::curve_input::{self, CurveInput};
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::from_fn(128, 64, |x, y| {
        let v = 0.01 + x as f32 / 500.0;
        [v, v * (0.25 + y as f32 / 100.0), v * 0.4]
    }));
    // up to V17 the curves act on the encoded output, so a curve's input is the output of its predecessors; V18 samples
    // where its curve stage reads (`lightcraft_pipeline` `v18_samples_where_the_curve_stage_reads_not_after_the_colour_tools`)
    let mut s = DevelopSettings { process: Process::V17.version(), ..DevelopSettings::default() };
    s.light.exposure = 0.5;
    s.curve.shadows = 45.0;
    s.curve.master = vec![Point::new(0.0, 0.04), Point::new(0.25, 0.65), Point::new(1.0, 0.95)];
    s.curve.red = s.curve.master.clone();
    s.curve.refine_saturation = 25.0;
    s.grain.amount = 60.0;
    let info = SourceInfo::default();
    let req = RenderRequest::fit(128, 64);
    for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red, CurveInput::Green, CurveInput::Blue] {
        let input = curve_input::render(&src, &info, &s, &req, None, ch).unwrap();
        let mut previous = s.clone();
        previous.curve = ch.predecessors(&s.curve);
        previous.grain = Default::default();
        let reference = lightcraft_gpu::render(&src, &info, &previous, &req, None).expect("GPU prefix");
        let (mean, max, _) = diff(&input.image, &reference.image);
        eprintln!("curve input {ch:?}: mean {mean:.4}, max {max} LSB");
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "{ch:?}: mean {mean}, max {max}");
    }
}

fn typical(s: &mut DevelopSettings) {
    s.light.exposure = 0.3;
    s.light.highlights = -40.0;
    s.light.shadows = 30.0;
    s.effects.clarity = 15.0;
    s.effects.texture = 10.0;
    s.effects.dehaze = 10.0;
    s.detail.nr_luminance = 30.0;
    s.detail.nr_color = 25.0;
    s.detail.sharpen_amount = 40.0;
}

/// Issue #960: a preview's noise reduction works in the original's pixels (a smaller radius, a
/// smaller `eps`, faded below one pixel). The GPU takes the same parameters (`local::nr_params`).
#[test]
fn preview_noise_reduction_matches() {
    if !gpu() {
        return;
    }
    let src = scene(3, 640, 480);
    let mut s = DevelopSettings::default();
    s.detail.nr_luminance = 70.0;
    s.detail.nr_detail = 30.0;
    s.detail.nr_color = 60.0;
    s.detail.nr_color_smoothness = 50.0;
    // a preview level of a 6000-px original: loupe-, grid- and tiny-thumbnail-sized outputs
    let info = SourceInfo { raw: true, native_long: Some(6000), ..Default::default() };
    for (name, edge) in [("NR preview 640 of 6000", 640), ("NR preview 320 of 6000", 320), ("NR preview 128 of 6000", 128)] {
        check(name, &src, &info, &s, &RenderRequest::fit(edge, edge));
    }
}

/// A render big enough for the per-pixel stage to run in several bands of rows (and the render
/// in many submissions), with grain (position-dependent) and masks.
#[test]
fn banded_full_size_render_matches() {
    if !gpu() {
        return;
    }
    let (w, h) = (3000, 2000);
    let src = scene(3, w, h);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    s.grain.amount = 30.0;
    s.vignette.amount = -30.0;
    s.masks = vec![Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.9) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: -0.6, ..Default::default() },
        ..Default::default()
    }];
    check("banded 3000×2000", &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
}

/// Where the device's free memory is unknown, the joint colour NR runs in bands of the app's band share
/// (issue #409): banded and whole give the same pixels.
#[test]
fn colour_noise_bands_match_the_whole_frame() {
    if !gpu() {
        return;
    }
    // tall enough for several bands at the smallest share
    let (w, h) = (240, 1600);
    let src = scene(3, w, h);
    let mut s = DevelopSettings::default();
    s.detail.nr_color = 60.0;
    let render = |share| {
        lightcraft_gpu::set_band_budget(share);
        lightcraft_gpu::render(&src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h), None).expect("gpu render").image
    };
    let banded = render(0);
    // (shared with the other tests of this binary, whose pixels it can't change)
    let whole = render(u64::MAX);
    assert!(banded.data == whole.data, "the bands change pixels");
}

/// The crystal grain's tables stay on the GPU between renders: an Amount change reuses them,
/// another pattern (Size, Roughness, seed) replaces them, and going back draws the first again.
#[test]
fn grain_patterns_in_turn_match() {
    if !gpu() {
        return;
    }
    let src = scene(1, 480, 320);
    let info = SourceInfo { raw: true, ..Default::default() };
    let steps: [(&str, f64, f64, f64, u32); 6] = [
        ("grain 50/25/50", 50.0, 25.0, 50.0, 1),
        ("grain 90/25/50 (same pattern)", 90.0, 25.0, 50.0, 1),
        ("grain 50/70/50 (new size)", 50.0, 70.0, 50.0, 1),
        ("grain 50/70/0 (new roughness)", 50.0, 70.0, 0.0, 1),
        ("grain 50/70/0 seed 7", 50.0, 70.0, 0.0, 7),
        ("grain 50/25/50 again", 50.0, 25.0, 50.0, 1),
    ];
    for (name, amount, size, roughness, seed) in steps {
        let mut s = DevelopSettings::default();
        s.grain.amount = amount;
        s.grain.size = size;
        s.grain.roughness = roughness;
        s.grain.seed = seed;
        check(name, &src, &info, &s, &RenderRequest::fit(480, 320));
    }
}

fn cases() -> Vec<(&'static str, Edit)> {
    vec![
        ("default", |_| {}),
        ("typical", typical),
        ("exposure/contrast/whites", |s| {
            s.light.exposure = -0.7;
            s.light.contrast = 45.0;
            s.light.whites = 30.0;
            s.light.blacks = -25.0;
        }),
        ("vibrance/saturation", |s| {
            s.color.vibrance = 40.0;
            s.color.saturation = -20.0;
        }),
        ("colour mixer", |s| {
            s.mixer.blue.sat = -60.0;
            s.mixer.orange.hue = 30.0;
            s.mixer.green.lum = 40.0;
        }),
        ("point color", |s| {
            use lightcraft_develop::PointColor;
            s.point_colors = vec![
                PointColor {
                    lum: 0.62,
                    chroma: 0.09,
                    hue: 60.0,
                    hue_shift: 40.0,
                    sat_shift: -30.0,
                    lum_shift: 20.0,
                    range: 80.0,
                    ..Default::default()
                },
                PointColor { lum: 0.5, chroma: 0.12, hue: 270.0, variance: -60.0, sat_shift: 40.0, hue_range: 80.0, ..Default::default() },
                PointColor { lum: 0.4, chroma: 0.01, hue: 0.0, lum_shift: -30.0, ..Default::default() },
            ];
        }),
        ("b&w mix", |s| {
            s.treatment = Treatment::Bw;
            s.bw_mix.blue = 60.0;
            s.bw_mix.red = -30.0;
        }),
        ("colour grading", |s| {
            s.grading.shadows = Wheel { hue: 220.0, sat: 40.0, lum: -10.0 };
            s.grading.highlights = Wheel { hue: 40.0, sat: 30.0, lum: 10.0 };
            s.grading.global = Wheel { hue: 300.0, sat: 10.0, lum: 0.0 };
            s.grading.blending = 70.0;
            s.grading.balance = 20.0;
        }),
        ("tone curves", |s| {
            s.curve.highlights = -30.0;
            s.curve.shadows = 25.0;
            s.curve.master = vec![Point::new(0.0, 0.05), Point::new(0.5, 0.55), Point::new(1.0, 0.95)];
            s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.45), Point::new(1.0, 1.0)];
        }),
        ("tone curves + refine saturation", |s| {
            s.curve.master = vec![Point::new(0.0, 0.0), Point::new(0.25, 0.15), Point::new(0.75, 0.88), Point::new(1.0, 1.0)];
            s.curve.lights = 30.0;
            s.curve.refine_saturation = 20.0;
        }),
        ("vignette (highlight)", |s| {
            s.vignette.amount = -60.0;
            s.vignette.highlights = 50.0;
            s.vignette.roundness = -40.0;
        }),
        ("vignette (paint, +)", |s| {
            s.vignette.amount = 40.0;
            s.vignette.style = VignetteStyle::PaintOverlay;
        }),
        ("vignette (paint, -)", |s| {
            s.vignette.amount = -40.0;
            s.vignette.style = VignetteStyle::PaintOverlay;
        }),
        ("grain", |s| {
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        // the frozen value-noise grain of the earlier processes (the default is V7's crystals)
        ("grain, process V6", |s| {
            s.process = Process::V6.version();
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("grain, process V1", |s| {
            s.process = Process::V1.version();
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("grain, process V2", |s| {
            s.process = Process::V2.version();
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("dehaze -", |s| s.effects.dehaze = -50.0),
        ("dehaze +", |s| s.effects.dehaze = 60.0),
        ("clarity/texture -", |s| {
            s.effects.clarity = -60.0;
            s.effects.texture = -40.0;
        }),
        ("sharpen radius 2.5 detail 100", |s| {
            s.detail.sharpen_amount = 100.0;
            s.detail.sharpen_radius = 2.5;
            s.detail.sharpen_detail = 100.0;
        }),
        ("sharpen radius 0.6 detail 0", |s| {
            s.detail.sharpen_amount = 80.0;
            s.detail.sharpen_radius = 0.6;
            s.detail.sharpen_detail = 0.0;
        }),
        ("sharpen + texture + masking", |s| {
            s.detail.sharpen_amount = 70.0;
            s.detail.sharpen_masking = 30.0;
            s.effects.texture = 40.0;
        }),
        ("local sharpness", |s| {
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
                }],
                adjust: lightcraft_develop::LocalAdjustments { sharpness: 80.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("sharpen masking", |s| {
            s.detail.sharpen_amount = 90.0;
            s.detail.sharpen_masking = 60.0;
        }),
        ("white balance", |s| {
            s.wb.mode = WbMode::Custom;
            s.wb.temp = 8200.0;
            s.wb.tint = 15.0;
        }),
        ("noise reduction", |s| {
            s.detail.nr_luminance = 70.0;
            s.detail.nr_detail = 30.0;
            s.detail.nr_color = 60.0;
            s.detail.nr_color_smoothness = 50.0;
        }),
        ("crop + straighten + flip", |s| {
            s.crop.geometry.rect = Rect::new(0.1, 0.05, 0.85, 0.9);
            s.crop.geometry.angle = 7.5;
            s.crop.flip_h = true;
        }),
        ("orientation", |s| s.orientation = Orientation::Rotate90),
        ("lens + perspective", |s| {
            s.optics.distortion = 30.0;
            s.optics.vignetting = 40.0;
            s.optics.ca_red = 50.0;
            s.optics.ca_blue = -40.0;
            s.geometry.vertical = 20.0;
        }),
        ("masks (gradients)", |s| {
            s.masks = vec![
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: -0.8, temp: -30.0, saturation: 20.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![
                        MaskComponent {
                            name: None,
                            op: MaskOp::Add,
                            invert: false,
                            shape: MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.25, ry: 0.15, angle: 20.0, feather: 60.0, invert: false },
                        },
                        MaskComponent {
                            name: None,
                            op: MaskOp::Intersect,
                            invert: true,
                            shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 1.0) },
                        },
                    ],
                    adjust: lightcraft_develop::LocalAdjustments {
                        shadows: 40.0,
                        clarity: 30.0,
                        contrast: 20.0,
                        color_hue: 30.0,
                        color_sat: 50.0,
                        hue: 10.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ];
        }),
        ("color swap", |s| {
            // issue #460: a wide swap of a mid colour, then a second that takes what the first made, lightness following,
            // inside an oval
            use lightcraft_develop::ColorSwap;
            s.color_swaps = vec![
                ColorSwap { from: Some([0.62, 0.45, 0.32]), to: Some([0.2, 0.45, 0.85]), range: 75.0, ..Default::default() },
                ColorSwap {
                    from: Some([0.2, 0.45, 0.85]),
                    to: Some([0.85, 0.2, 0.25]),
                    keep_lightness: false,
                    softness: 80.0,
                    intensity: 80.0,
                    // issue #481: limited to a turned oval, so the chain splits along its feathered edge
                    area: Some(lightcraft_develop::SwapArea {
                        center: lightcraft_geom::Point::new(0.4, 0.55),
                        rx: 0.3,
                        ry: 0.18,
                        angle: 25.0,
                        feather: 60.0,
                        invert: false,
                    }),
                    ..Default::default()
                },
                // to a neutral colour: the edge pixels take its chroma too (`SwapK::neutral`)
                ColorSwap { from: Some([0.85, 0.2, 0.25]), to: Some([0.93, 0.93, 0.93]), range: 70.0, ..Default::default() },
            ];
        }),
        ("keep color", |s| {
            // issue #492: keep two colours inside a radial oval, with B&W mix, sepia tint, Amount and Boost
            s.keep_color = lightcraft_develop::KeepColor {
                colors: vec![[0.62, 0.45, 0.32], [0.2, 0.45, 0.85]],
                range: 65.0,
                hue_range: 60.0,
                sat_range: 55.0,
                lum_range: 70.0,
                softness: 45.0,
                amount: 90.0,
                boost: 40.0,
                bw_mix: lightcraft_develop::BwMix { red: 30.0, blue: -40.0, green: 20.0, ..Default::default() },
                tint_color: Some(lightcraft_develop::keep_color::TINT_SEPIA),
                tint_amount: 60.0,
                area: Some(lightcraft_develop::SwapArea {
                    center: lightcraft_geom::Point::new(0.45, 0.5),
                    rx: 0.32,
                    ry: 0.22,
                    angle: -15.0,
                    feather: 50.0,
                    invert: true,
                }),
                view: false,
            };
        }),
        ("masks (recolor)", |s| {
            // issue #83: a coloured area to purple over a grey-ish one to white, overlapping
            let part = |shape| vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }];
            s.masks = vec![
                Mask {
                    id: 1,
                    components: part(MaskShape::Radial {
                        center: Point::new(0.45, 0.55),
                        rx: 0.3,
                        ry: 0.25,
                        angle: 0.0,
                        feather: 50.0,
                        invert: false,
                    }),
                    adjust: lightcraft_develop::LocalAdjustments {
                        recolor: 100.0,
                        recolor_r: 0.48,
                        recolor_g: 0.25,
                        recolor_b: 0.69,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Mask {
                    id: 2,
                    components: part(MaskShape::Linear { start: Point::new(0.0, 0.2), end: Point::new(0.0, 0.5) }),
                    adjust: lightcraft_develop::LocalAdjustments {
                        recolor: 60.0,
                        recolor_r: 0.95,
                        recolor_g: 0.95,
                        recolor_b: 0.95,
                        exposure: -0.3,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Mask {
                    id: 3,
                    components: part(MaskShape::Radial { center: Point::new(0.6, 0.4), rx: 0.35, ry: 0.3, angle: 0.0, feather: 40.0, invert: false }),
                    adjust: lightcraft_develop::LocalAdjustments {
                        recolor: 100.0,
                        recolor_r: 0.2,
                        recolor_g: 0.6,
                        recolor_b: 0.3,
                        recolor_range: 60.0,
                        recolor_from_r: 0.3,
                        recolor_from_g: 0.4,
                        recolor_from_b: 0.8,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ];
        }),
        ("masks (brush, process V15: flow per radius travelled)", |s| {
            s.process = lightcraft_develop::Process::V15.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)].into(),
                size: 0.04,
                flow: 25.0,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V16: a soft stroke feathered as one dab)", |s| {
            s.process = lightcraft_develop::Process::V16.version();
            let stroke = |flow: f64, erase: bool, y: f64| BrushStroke {
                points: vec![Point::new(0.1, y), Point::new(0.5, y + 0.1), Point::new(0.8, y + 0.05)].into(),
                size: 0.06,
                feather: 100.0,
                flow,
                erase,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Brush { strokes: vec![stroke(100.0, false, 0.3), stroke(50.0, false, 0.55), stroke(100.0, true, 0.45)] },
                }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V16: an Auto Mask stroke, one soft edge where colours match)", |s| {
            s.process = lightcraft_develop::Process::V16.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.45), Point::new(0.85, 0.4)].into(),
                size: 0.06,
                feather: 100.0,
                flow: 40.0,
                auto_mask: true,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V15: a soft stroke's dabs accumulated)", |s| {
            s.process = lightcraft_develop::Process::V15.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)].into(),
                size: 0.06,
                feather: 100.0,
                flow: 100.0,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush, process V8: flow per dab)", |s| {
            s.process = lightcraft_develop::Process::V8.version();
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)].into(),
                size: 0.04,
                flow: 25.0,
                ..Default::default()
            };
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush + ranges)", |s| {
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)].into(),
                size: 0.04,
                flow: 60.0,
                ..Default::default()
            };
            let erase = BrushStroke { points: vec![Point::new(0.5, 0.4)].into(), size: 0.03, erase: true, ..Default::default() };
            s.masks = vec![
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::Brush { strokes: vec![stroke, erase] },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: 0.7, whites: 20.0, blacks: -20.0, dehaze: 30.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::LuminanceRange { lo: 0.5, hi: 0.8, lo_feather: 0.1, hi_feather: 0.1 },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { highlights: -50.0, texture: 30.0, sharpness: 40.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::ColorRange { samples: vec![[0.6, -0.05, -0.08]], refine: 50.0, tuning: None },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { saturation: 40.0, tint: 20.0, ..Default::default() },
                    invert: true,
                    ..Default::default()
                },
                Mask {
                    id: 99,
                    components: vec![MaskComponent {
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::ColorRange {
                            samples: vec![[0.6, -0.05, -0.08], [0.5, 0.08, 0.04]],
                            refine: 60.0,
                            tuning: Some(lightcraft_develop::ColorRangeTuning { hue_range: 65.0, sat_range: 40.0, lum_range: 70.0, softness: 35.0 }),
                        },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: 0.4, saturation: -50.0, ..Default::default() },
                    ..Default::default()
                },
            ];
        }),
        ("masks (cpu shapes, ops, amount)", |s| {
            s.masks = vec![
                Mask {
                    components: vec![
                        MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::sky() },
                        MaskComponent {
                            name: None,
                            op: MaskOp::Subtract,
                            invert: false,
                            shape: MaskShape::Radial { center: Point::new(0.7, 0.2), rx: 0.1, ry: 0.1, angle: 0.0, feather: 30.0, invert: false },
                        },
                    ],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: -0.5, dehaze: 40.0, amount: 70.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent { name: None, op: MaskOp::Intersect, invert: false, shape: MaskShape::subject() }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: 0.5, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: true, shape: MaskShape::background() }],
                    adjust: lightcraft_develop::LocalAdjustments { saturation: -60.0, ..Default::default() },
                    invert: true,
                    ..Default::default()
                },
            ];
        }),
        ("masks (local noise, moiré, defringe)", |s| {
            let radial = MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.3, ry: 0.25, angle: 0.0, feather: 50.0, invert: false };
            let linear = MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.7) };
            let m = |shape, adjust| Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }],
                adjust,
                ..Default::default()
            };
            use lightcraft_develop::LocalAdjustments as L;
            s.masks = vec![
                m(radial, L { noise: 80.0, moire: 60.0, defringe: 100.0, ..Default::default() }),
                m(linear, L { noise: -60.0, moire: -40.0, ..Default::default() }),
            ];
        }),
        ("masks (auto mask brush)", |s| {
            let st = |pts: &[(f64, f64)], auto_mask, erase| BrushStroke {
                points: pts.iter().map(|p| Point::new(p.0, p.1)).collect(),
                size: 0.06,
                feather: 40.0,
                flow: 80.0,
                auto_mask,
                erase,
                ..Default::default()
            };
            let strokes = vec![
                st(&[(0.2, 0.55), (0.5, 0.6), (0.8, 0.5)], true, false),
                st(&[(0.3, 0.2), (0.6, 0.25)], false, false),
                st(&[(0.5, 0.58)], true, true),
            ];
            s.masks = vec![Mask {
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: 1.0, saturation: -50.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("calibration", |s| {
            s.calibration.shadows_tint = 40.0;
            s.calibration.red_hue = 50.0;
            s.calibration.red_sat = -30.0;
            s.calibration.green_hue = -40.0;
            s.calibration.blue_sat = 60.0;
            s.calibration.blue_hue = 25.0;
        }),
        ("channel mixer + calibration", |s| {
            // an infrared-style swap with a pulled-down channel, composed with calibration (issue #2158)
            s.channel_mixer.red.red = 0.0;
            s.channel_mixer.red.blue = 100.0;
            s.channel_mixer.blue.blue = 0.0;
            s.channel_mixer.blue.red = 100.0;
            s.channel_mixer.green.green = 70.0;
            s.channel_mixer.green.red = -30.0;
            s.calibration.red_hue = 30.0;
        }),
        ("spots + defringe", |s| {
            s.spots = vec![Spot { points: vec![Point::new(0.3, 0.3)], size: 0.03, source_offset: Some(Point::new(0.1, 0.0)), ..Default::default() }];
            s.optics.defringe_purple_amount = 5.0;
        }),
    ]
}

/// Issue #460: the swaps the equivalence case uses reach a good part of the scene (else matching would prove little),
/// and the GPU draws that change as the CPU does.
#[test]
fn color_swap_reaches_pixels_on_both() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let mut s = DevelopSettings::default();
    if let Some((_, edit)) = cases().into_iter().find(|(n, _)| *n == "color swap") {
        edit(&mut s);
    }
    let plain = render(&src, &raw, &DevelopSettings::default(), &req).image;
    let cpu = render(&src, &raw, &s, &req).image;
    let changed = cpu.data.iter().zip(&plain.data).filter(|(a, b)| a != b).count() as f64 / cpu.data.len() as f64;
    eprintln!("color swap changes {:.1}% of the pixels", changed * 100.0);
    assert!(changed > 0.02, "the swaps reach only {changed} of the scene");
    check("color swap (reaching)", &src, &raw, &s, &req);
}

#[test]
fn gpu_matches_cpu() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let mut worst = (0.0f64, 0u8);
    for (name, edit) in cases() {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        let (m, x) = check(name, &src, &raw, &s, &req);
        worst = (worst.0.max(m), worst.1.max(x));
    }
    eprintln!("worst: mean {:.4} LSB, max {} LSB", worst.0, worst.1);
}

/// Issue #523: a raw's clipped highlights rebuilt as the raw decode does it (fully clipped ones to the neutral of
/// the colour model applied after them, here a look whose rows don't sum to one) stay neutral when darkened, on
/// the GPU as on the CPU, and the two renders agree.
#[test]
fn clipped_highlights_stay_neutral_on_both() {
    if !gpu() {
        return;
    }
    let wb = [2.4f32, 1.0, 1.6];
    let look = lightcraft_color::Mat3([[0.42, 0.548, 0.04], [0.246, 0.728, 0.033], [-0.247, 0.679, 0.447]]);
    let luma = |c: [f64; 3]| (0..3).map(|i| c[i] * f64::from(lightcraft_color::LUMA_2020[i])).sum::<f64>();
    let n = look.inverse().unwrap().apply([1.0; 3]);
    let white = n.map(|v| (v * luma(look.apply([1.0; 3])) / luma(look.apply(n))) as f32);
    // a grey wall with a fully clipped light, a light clipped in green only, and a dark bar with a purple fringe
    // in front of the second
    let mut cam = Rgb32f::from_fn(320, 240, |x, y| {
        let d = |cx: f32| ((x as f32 - cx).powi(2) + (y as f32 - 120.0).powi(2)).sqrt();
        if d(90.0) < 50.0 {
            [1.0; 3]
        } else if (226..232).contains(&x) && (70..170).contains(&y) {
            [0.02, 0.03, 0.02]
        } else if (x == 225 || x == 232) && (70..170).contains(&y) {
            [0.3, 0.25, 0.6]
        } else if d(228.0) < 50.0 {
            [0.6 / wb[0], 1.0, 0.7 / wb[2]]
        } else {
            [0.3 / wb[0], 0.3, 0.3 / wb[2]]
        }
    });
    lightcraft_raw::highlight::reconstruct_with(&mut cam, wb, 0.99, white);
    let m = look.to_f32();
    let src = Arc::new(cam.map(|p| {
        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        std::array::from_fn(|i| (m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]).max(0.0))
    }));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(320, 240);
    let mut h100 = DevelopSettings::default();
    h100.light.highlights = -100.0;
    let mut issue = DevelopSettings::default();
    let l = &mut issue.light;
    (l.exposure, l.contrast, l.highlights, l.shadows, l.whites, l.blacks) = (-0.88, 5.0, -75.0, 52.0, 6.0, -37.0);
    for (name, s) in [("clipped highlights -100", h100), ("clipped highlights #523", issue)] {
        check(name, &src, &info, &s, &req);
        let cpu = render(&src, &info, &s, &req).image;
        let gpu = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu render").image;
        for (who, img) in [("CPU", &cpu), ("GPU", &gpu)] {
            let p = img.get(90, 120);
            assert!(p[1] < 250 && p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) <= 1, "{name} {who}: clipped light {p:?}");
        }
    }
}

/// Black pixels have no hue. The GPU's `atan2(0, 0)` is undefined (NaN on some GPUs), which made
/// every exactly black pixel NaN once a colour tool ran, and a lightening vignette then showed it:
/// the CPU lifted the black corners, the GPU left them black.
#[test]
fn black_pixels_match_under_colour_tools_and_a_light_vignette() {
    if !gpu() {
        return;
    }
    let base = scene(0, 320, 240);
    // black bars across the frame, reaching into the corners the vignette lightens
    let src = Arc::new(Rgb32f::from_fn(320, 240, |x, y| if y % 40 < 8 || x % 64 < 6 { [0.0; 3] } else { base.get(x, y) }));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(320, 240);
    for (name, f) in [
        ("black, light vignette + saturation", (|s: &mut DevelopSettings| s.color.saturation = 40.0) as fn(&mut DevelopSettings)),
        ("black, light vignette + vibrance", |s| s.color.vibrance = 30.0),
        ("black, light vignette + mixer", |s| s.mixer.yellow.hue = 30.0),
    ] {
        let mut s = DevelopSettings::default();
        s.vignette.amount = 25.0;
        s.vignette.style = VignetteStyle::HighlightPriority;
        f(&mut s);
        check(name, &src, &info, &s, &req);
        let gpu = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu render").image;
        assert!(gpu.get(0, 0)[1] > 0, "{name}: the black corner is not lightened on the GPU");
    }
}

#[test]
fn rendered_sources_and_other_scenes() {
    if !gpu() {
        return;
    }
    // A display-referred source (JPEG-like: display tone map) and other scenes / sizes / draft.
    let jpeg = SourceInfo::default();
    for (i, (w, h)) in [(3usize, (800usize, 533usize)), (5, (640, 960)), (7, (1200, 800))] {
        let src = scene(i, w, h);
        let mut s = DevelopSettings::default();
        typical(&mut s);
        s.color.vibrance = 25.0;
        check(&format!("scene {i} display-referred"), &src, &jpeg, &s, &RenderRequest::fit(700, 700));
        let draft = RenderRequest { quality: Quality::Draft, ..RenderRequest::fit(500, 500) };
        check(&format!("scene {i} draft"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &draft);
        check(&format!("scene {i} full size"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
    }
}

#[test]
fn geometry_variants() {
    if !gpu() {
        return;
    }
    let src = scene(2, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    use Orientation::*;
    for o in [Normal, Rotate90, Rotate180, Rotate270, FlipH, Transverse, FlipV, Transpose] {
        for (crop, req) in [(false, RenderRequest::fit(900, 900)), (true, RenderRequest::fit(500, 500))] {
            let mut s = DevelopSettings { orientation: o, ..Default::default() };
            if crop {
                s.crop.geometry.rect = Rect::new(0.2, 0.1, 0.9, 0.8);
                s.crop.geometry.angle = -4.0;
                s.crop.flip_v = true;
            }
            check(&format!("{o:?} crop={crop}"), &src, &raw, &s, &req);
        }
    }
}

#[test]
fn embedded_lens_perspective_edges_match() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, EmbeddedWarp};
    let src = scene(2, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    // The unrotated case includes a position only 0.000035 px outside the edge.
    // f32 classification previously sampled the photo instead of blank canvas.
    // Embedded DNG lens corrections (per-plane warp + vignette) with manual CA.
    let lens = EmbeddedLens {
        warp: Some(EmbeddedWarp {
            planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002], [1.0, -0.028, 0.01, 0.0, 0.001, -0.002], [1.0, -0.026, 0.01, 0.0, 0.001, -0.002]],
            center: Point::new(0.52, 0.48),
            radius: 0.6,
        }),
        vignette: Some(EmbeddedVignette { k: [0.4, -0.1, 0.02, 0.0, 0.0], center: Point::new(0.5, 0.5), radius: 0.6 }),
        stages: Default::default(),
        source: Default::default(),
    };
    let info = SourceInfo { lens: Some(lens), ..raw };
    let mut s = DevelopSettings::default();
    s.optics.lens_profile = true;
    s.optics.ca_red = 30.0;
    s.geometry.horizontal = -15.0;
    check("embedded lens + perspective", &src, &info, &s, &RenderRequest::fit(700, 700));
    s.orientation = Orientation::Rotate270;
    check("embedded lens rotated", &src, &info, &s, &RenderRequest::fit(700, 700));
}

#[test]
fn cached_renders_match_uncached() {
    if !gpu() {
        return;
    }
    // Slider drags reuse device-resident stages: the result must equal a fresh render.
    let src = scene(1, 900, 600);
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(640, 640);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    for k in 0..4 {
        s.light.exposure = 0.1 * k as f64;
        s.effects.clarity = 10.0 + 5.0 * (k / 2) as f64;
        s.detail.nr_luminance = 20.0 + 10.0 * (k % 2) as f64;
        let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
        let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
        assert_eq!(warm.image, fresh.image, "step {k}");
    }
}

/// Calibrated Contrast and Blacks, legacy Whites, combined edits, windows and cache reuse.
#[test]
fn light_v3_operators_match() {
    if !gpu() {
        return;
    }
    let src = scene(0, 960, 640);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap()
    .with_chroma([1.3, 1.2, 1.1, 1.0, 0.9, 0.7, 0.5, 0.4])
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    for id in ["light.contrast", "light.whites", "light.blacks"] {
        for v in [-100.0, -50.0, 50.0, 100.0] {
            let mut s = DevelopSettings { process: Process::V4.version(), ..Default::default() };
            lightcraft_develop::controls::set(&mut s, id, v);
            check(&format!("V4 {id} {v}"), &src, &info, &s, &req);
            if id == "light.whites" {
                // (this fork builds V4 on its V3 tone: Whites behave as V3's, not V2's)
                let mut old = s.clone();
                old.process = Process::V3.version();
                assert_eq!(
                    lightcraft_gpu::render(&src, &info, &s, &req, None).unwrap().image,
                    lightcraft_gpu::render(&src, &info, &old, &req, None).unwrap().image
                );
            }
        }
    }
    let mut s = DevelopSettings { process: Process::V4.version(), ..Default::default() };
    typical(&mut s);
    s.light.contrast = 35.0;
    s.light.whites = 40.0;
    s.light.blacks = -30.0;
    check("V4 combined, typical", &src, &info, &s, &req);
    s.color.vibrance = 30.0;
    s.vignette.amount = -20.0;
    check("V4 combined, colour", &src, &info, &s, &req);
    use lightcraft_pipeline::PixelWindow;
    let win = RenderRequest { window: Some(PixelWindow { x: 1200, y: 800, w: 640, h: 480 }), ..RenderRequest::fit(3000, 2000) };
    check("V4 combined, window", &src, &info, &s, &win);
    s.hdr.enabled = true;
    s.hdr.max_ev = 2.0;
    check("V4 HDR preview", &src, &info, &s, &req);
    // Other high-bit-depth exports use the CPU; the GPU kernel writes 8 bits or the float HDR render.
    let deep_req = RenderRequest { depth: lightcraft_pipeline::OutputDepth::U16, ..req };
    assert_eq!(lightcraft_gpu::try_render(&src, &info, &s, &deep_req, None).err(), Some(lightcraft_gpu::Fallback::NotTried));
    s.hdr.enabled = false;
    let cache = StageCache::default();
    for k in 0..3 {
        s.light.exposure = 0.3 * k as f64;
        let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
        let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
        assert_eq!(warm.image, fresh.image, "exposure step {k}");
        check(&format!("V4 exposure step {k}"), &src, &info, &s, &req);
    }
}

/// Process V18's curve stage: Whites, the parametric curve, the point curves and Refine Saturation, on a camera curve
/// and without one, in SDR and HDR.
#[test]
fn curve_stage_matches() {
    if !gpu() {
        return;
    }
    use lightcraft_geom::Point;
    let src = scene(0, 960, 640);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let raw = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let v18 = || DevelopSettings { process: Process::V18.version(), ..Default::default() };
    for v in [-100.0, -30.0, 40.0, 100.0] {
        let mut s = v18();
        s.light.whites = v;
        check(&format!("V18 Whites {v}"), &src, &raw, &s, &req);
    }
    let mut s = v18();
    s.curve.highlights = -40.0;
    s.curve.lights = 25.0;
    s.curve.darks = -15.0;
    s.curve.shadows = 30.0;
    check("V18 parametric", &src, &raw, &s, &req);
    s.curve.master = vec![Point { x: 0.0, y: 0.05 }, Point { x: 0.5, y: 0.55 }, Point { x: 1.0, y: 0.95 }];
    s.curve.red = vec![Point { x: 0.0, y: 0.0 }, Point { x: 0.4, y: 0.5 }, Point { x: 1.0, y: 1.0 }];
    s.curve.blue = vec![Point { x: 0.0, y: 0.1 }, Point { x: 1.0, y: 0.9 }];
    s.light.whites = -25.0;
    check("V18 curves", &src, &raw, &s, &req);
    s.curve.refine_saturation = 30.0;
    check("V18 Refine Saturation", &src, &raw, &s, &req);
    check("V18 curves, no camera curve", &src, &SourceInfo::default(), &s, &req);
    s.curve.split_mid = 40.0;
    check("V18 other splits", &src, &raw, &s, &req);
    s.curve.split_mid = 50.0;
    s.hdr.enabled = true;
    s.hdr.max_ev = 2.0;
    check("V18 HDR preview", &src, &raw, &s, &req);
}

/// Issue #632: the Highlights / Shadows base of each process (V1: the edge-aware filter of log
/// luminance; V2 to V7: of its fine median, V8 on: of its detail-free plane, a radius that grows with the render) matches the CPU's, and
/// a warm cache never hands one process the other's base.
#[test]
fn highlights_shadows_base_matches_on_every_process() {
    if !gpu() {
        return;
    }
    let raw = SourceInfo { raw: true, ..Default::default() };
    let src = scene(0, 2400, 1600);
    let cache = StageCache::default();
    for &(w, h) in &[(720, 480), (2400, 1600)] {
        let req = RenderRequest::fit(w, h);
        for p in Process::ALL {
            let mut s = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
            s.light.highlights = -100.0;
            s.light.shadows = 60.0;
            check(&format!("{p:?} highlights/shadows {w}"), &src, &raw, &s, &req);
            typical(&mut s);
            check(&format!("{p:?} typical {w}"), &src, &raw, &s, &req);
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.9) },
                }],
                adjust: lightcraft_develop::LocalAdjustments { highlights: -70.0, shadows: 40.0, ..Default::default() },
                ..Default::default()
            }];
            check(&format!("{p:?} local highlights {w}"), &src, &raw, &s, &req);
        }
        for p in [Process::V1, Process::V2, Process::V4, Process::V8, Process::V1, Process::V2, Process::V4, Process::V8] {
            let mut s = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
            s.light.highlights = -100.0;
            let warm = lightcraft_gpu::render(&src, &raw, &s, &req, Some(&cache)).expect("gpu");
            let fresh = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu");
            assert_eq!(warm.image, fresh.image, "{p:?} at {w} px, cached");
        }
    }
}

#[test]
fn sharpening_matches_each_process_and_reduced_source() {
    if !gpu() {
        return;
    }
    let src = scene(0, 256, 192);
    let info = SourceInfo { raw: true, native_long: Some(1024), ..Default::default() };
    let req = RenderRequest::fit(128, 128);
    let cache = StageCache::default();
    for process in [Process::V1, Process::V2, Process::V3, Process::V2, Process::V3] {
        let mut s = DevelopSettings { process: process.version(), ..Default::default() };
        s.detail.sharpen_amount = 80.0;
        s.detail.sharpen_radius = 2.0;
        s.detail.sharpen_detail = 75.0;
        for nr in [0.0, 50.0, 20.0] {
            s.detail.nr_luminance = nr;
            check(&format!("{process:?} sharpening NR {nr}"), &src, &info, &s, &req);
            let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
            let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
            assert_eq!(warm.image, fresh.image, "{process:?} NR {nr}");
        }
    }
}

#[test]
fn overlays_match() {
    if !gpu() {
        return;
    }
    // Diagnostic overlays run on the finished 8-bit image, after either renderer.
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let s = DevelopSettings {
        point_colors: vec![lightcraft_develop::PointColor { lum: 0.6, chroma: 0.05, hue: 300.0, hue_shift: 50.0, range: 90.0, ..Default::default() }],
        ..Default::default()
    };
    let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::PointColorRange(0), ..RenderRequest::fit(640, 640) };
    check("point color range overlay", &src, &raw, &s, &req);
    // Recolor's range view and its before are drawn by the finish stage itself, on both renderers
    let s = DevelopSettings {
        color_swaps: vec![lightcraft_develop::ColorSwap {
            from: Some([0.45, 0.5, 0.35]),
            to: Some([0.85, 0.2, 0.25]),
            range: 90.0,
            ..Default::default()
        }],
        ..Default::default()
    };
    for overlay in [lightcraft_pipeline::Overlay::ColorSwapRange(0), lightcraft_pipeline::Overlay::ColorSwapBefore(0)] {
        let req = RenderRequest { overlay, ..RenderRequest::fit(640, 640) };
        check("color swap overlay", &src, &raw, &s, &req);
    }
    // Color Range mask ⌥ view (shared matcher, issue #491)
    let s = DevelopSettings {
        masks: vec![Mask {
            id: 4,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::ColorRange {
                    samples: vec![[0.6, -0.05, -0.08]],
                    refine: 60.0,
                    tuning: Some(lightcraft_develop::ColorRangeTuning::default()),
                },
            }],
            adjust: lightcraft_develop::LocalAdjustments { saturation: -100.0, ..Default::default() },
            ..Default::default()
        }],
        ..Default::default()
    };
    let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::MaskRange(4), ..RenderRequest::fit(640, 640) };
    check("mask color range overlay", &src, &raw, &s, &req);
    // Keep Color ⌥ view (issue #492)
    let s = DevelopSettings {
        keep_color: lightcraft_develop::KeepColor {
            colors: vec![[0.45, 0.5, 0.35]],
            range: 80.0,
            area: Some(lightcraft_develop::SwapArea::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::KeepColorRange, ..RenderRequest::fit(640, 640) };
    check("keep color range overlay", &src, &raw, &s, &req);
    // Visualize Spots is a binary threshold of a high-pass: a 1-LSB difference near the threshold
    // flips a pixel, so compare the share of differing pixels instead of LSBs.
    let s = DevelopSettings::default();
    for t in [20u8, 50, 90] {
        let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::Spots(t), ..RenderRequest::fit(640, 640) };
        let cpu = render(&src, &raw, &s, &req).image;
        let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
        let differ = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a != b).count() as f64 / cpu.data.len() as f64;
        let white = cpu.data.iter().filter(|p| p[0] == 255).count() as f64 / cpu.data.len() as f64;
        eprintln!("visualize spots t={t:<3}          white {:.3}%  differing {:.4}%", white * 100.0, differ * 100.0);
        assert!(differ < 0.002, "spots t={t}: {differ}");
    }
    // Mask overlays: the alpha the GPU evaluated (or, for a hidden mask, the CPU's) drawn the same way.
    let mut s = DevelopSettings::default();
    let stroke = BrushStroke { points: vec![Point::new(0.2, 0.3), Point::new(0.6, 0.5)].into(), size: 0.05, ..Default::default() };
    s.masks = vec![
        Mask {
            id: 1,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.25, ry: 0.15, angle: 20.0, feather: 60.0, invert: false },
            }],
            ..Default::default()
        },
        Mask {
            id: 2,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
            ..Default::default()
        },
        Mask {
            id: 3,
            visible: false,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
            }],
            ..Default::default()
        },
    ];
    s.masks[0].adjust.exposure = 0.5;
    use lightcraft_pipeline::{MaskView, Overlay};
    for (id, view) in
        [(1, MaskView::Color), (2, MaskView::ColorOnBw), (2, MaskView::WhiteOnBlack), (3, MaskView::ImageOnWhite), (1, MaskView::ImageOnBlack)]
    {
        let req = RenderRequest { overlay: Overlay::Mask { id, view, color: [230, 30, 40], opacity: 50 }, ..RenderRequest::fit(640, 640) };
        check(&format!("mask {id} overlay {}", view.name()), &src, &raw, &s, &req);
    }
    // Alt-drag previews: clipping and greyscale on the finished image; the sharpening views from
    // each renderer's own detail planes (with sharpening on, and off: no texture plane then).
    let mut s = DevelopSettings::default();
    (s.light.whites, s.light.blacks, s.detail.sharpen_masking) = (80.0, -80.0, 40.0);
    for amount in [50.0, 0.0] {
        s.detail.sharpen_amount = amount;
        for o in [Overlay::ClipHighlights, Overlay::ClipShadows, Overlay::Grayscale, Overlay::SharpenDetail, Overlay::SharpenMask] {
            let req = RenderRequest { overlay: o, ..RenderRequest::fit(640, 640) };
            if matches!(o, Overlay::ClipHighlights | Overlay::ClipShadows) {
                // a binary view: a 1-LSB difference at 0 / 255 flips a channel, so compare shares
                let cpu = render(&src, &raw, &s, &req).image;
                let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
                let differ = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a != b).count() as f64 / cpu.data.len() as f64;
                assert!(differ < 0.002, "{o:?} sharpen {amount}: {differ}");
            } else if o == Overlay::Grayscale {
                check(&format!("{o:?} preview"), &src, &raw, &s, &req);
            } else {
                // the sharpening views amplify the detail planes (the mask through a steep
                // smoothstep): allow a few larger differences where the planes differ slightly
                let cpu = render(&src, &raw, &s, &req).image;
                let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
                let (mean, max, _) = diff(&cpu, &gpu);
                let far = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a[0].abs_diff(b[0]) > 8).count() as f64 / cpu.data.len() as f64;
                eprintln!("{o:?} sharpen {amount:<4}  mean {mean:.4}  max {max}  >8: {:.4}%", far * 100.0);
                assert!(mean < 1.0 && far < 0.005, "{o:?} sharpen {amount}: mean {mean:.4}, >8 LSB {far}");
            }
        }
    }
}

/// A Portrait slider's ⌥-drag view (`Overlay::RetouchEffect`, issue #208) is measured on the CPU from the image before
/// the retouch step, which the GPU render keeps on the host: its view must be the CPU render's, to within the few
/// levels the two renderers' photos differ by, for a face feature and a picture one, every face and one.
#[test]
fn retouch_effect_overlay_matches() {
    use lightcraft_develop::retouch::{FEATURES, Face, Input, NormRect, Part, PartMask};
    use lightcraft_pipeline::Overlay;
    if !gpu() {
        return;
    }
    let src = scene(0, 900, 600);
    let blob = |b: NormRect| PartMask {
        plane: lightcraft_raster::Plane::from_fn(32, 32, |x, y| {
            let (u, v) = ((x as f32 + 0.5) / 16.0 - 1.0, (y as f32 + 0.5) / 16.0 - 1.0);
            ((1.0 - (u * u + v * v).sqrt()) * 5.0).clamp(0.0, 1.0)
        }),
        area: b,
    };
    let face = |b: NormRect| Face {
        masks: vec![(Part::FacialSkin, blob(b)), (Part::EntirePerson, blob(NormRect::new(b.x0 - 0.05, b.y0 - 0.05, b.x1 + 0.05, b.y1 + 0.2)))],
        ..Face::boxed(b)
    };
    let faces = vec![face(NormRect::new(0.15, 0.2, 0.4, 0.55)), face(NormRect::new(0.58, 0.25, 0.82, 0.6))];
    let info = SourceInfo { retouch: Some(Arc::new(Input::new_on_photo(faces))), ..Default::default() };
    for (id, value) in [("retouch.skin.smoothness", 80.0), ("retouch.background.blur", 80.0)] {
        let feature = FEATURES.iter().position(|f| id.starts_with(&format!("retouch.{}.", f.key))).expect("a feature");
        let control = (FEATURES[feature].specs)().iter().position(|c| c.id == id).expect("a control") as u8;
        let mut s = DevelopSettings::default();
        s.retouch.global.set(id, value);
        for face in [Overlay::ALL_FACES, 1] {
            let req = RenderRequest { overlay: Overlay::RetouchEffect { feature: feature as u8, control, face }, ..RenderRequest::fit(640, 640) };
            let cpu = render(&src, &info, &s, &req).image;
            let gpu = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu").image;
            let glow = |img: &lightcraft_raster::Rgba8| img.data.iter().filter(|p| p[0] > p[2] + 8).count();
            assert!(glow(&cpu) > 1000, "{id} face {face}: the CPU view glows somewhere: {}", glow(&cpu));
            let off = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 4)).count();
            assert!(off * 200 < cpu.data.len(), "{id} face {face}: {off} pixels differ by more than 4 levels");
        }
    }
}

#[test]
fn red_eye_matches() {
    if !gpu() {
        return;
    }
    // A face-like patch with a red pupil (left) and a glowing pet pupil (right).
    let src = Arc::new(Rgb32f::from_fn(800, 400, |x, y| {
        let d = |cx: f32, cy: f32| ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
        if d(250.0, 200.0) < 20.0 {
            [0.55, 0.05, 0.04]
        } else if d(560.0, 190.0) < 24.0 {
            [0.5, 0.7, 0.3]
        } else if d(250.0, 200.0) < 40.0 || d(560.0, 190.0) < 45.0 {
            [0.12, 0.1, 0.08]
        } else {
            [0.45, 0.3, 0.22]
        }
    }));
    let info = SourceInfo::default();
    let eyes = vec![
        lightcraft_develop::RedEye { center: Point::new(0.31, 0.5), rx: 0.06, ry: 0.05, darken: 70.0, ..Default::default() },
        lightcraft_develop::RedEye {
            center: Point::new(0.7, 0.48),
            rx: 0.06,
            ry: 0.06,
            pupil_size: 60.0,
            pet: true,
            catchlight: Some(Point::new(-0.35, -0.35)),
            ..Default::default()
        },
    ];
    let s = DevelopSettings { red_eye: eyes.clone(), ..Default::default() };
    check("red + pet eye", &src, &info, &s, &RenderRequest::fit(800, 800));
    let g = lightcraft_gpu::render(&src, &info, &s, &RenderRequest::fit(800, 800), None).expect("gpu").image;
    let (red, pet) = (g.data[200 * 800 + 250], g.data[190 * 800 + 560]);
    assert!(red[0] < 80 && red[0].abs_diff(red[1]) < 10, "red pupil fixed on the GPU: {red:?}");
    assert!(pet[1] < 80 && pet[0].abs_diff(pet[1]) < 5, "pet pupil darkened on the GPU: {pet:?}");
    check("red + pet eye (small)", &src, &info, &s, &RenderRequest::fit(300, 300));
    // with a spot the scene-linear stage runs on the CPU (eyes included)
    let s = DevelopSettings {
        red_eye: eyes,
        spots: vec![Spot { points: vec![Point::new(0.1, 0.2)], size: 0.02, source_offset: Some(Point::new(0.05, 0.0)), ..Default::default() }],
        ..Default::default()
    };
    check("red eye + spot", &src, &info, &s, &RenderRequest::fit(600, 600));
}

fn saturated(s: &mut DevelopSettings) {
    typical(s);
    s.color.saturation = 70.0;
    s.color.vibrance = 40.0;
    s.curve.highlights = 30.0;
    s.curve.shadows = -20.0;
    s.grain.amount = 30.0;
}

#[test]
fn output_spaces_match() {
    if !gpu() {
        return;
    }
    // Export colour spaces: matrix to the target primaries, gamut mapping into the target gamut and
    // its encoding curve, on both renderers. Saturated edits push colours to the gamut edges.
    use lightcraft_pipeline::OutputSpace;
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for space in OutputSpace::ALL {
        for (name, edit) in [("typical", typical as Edit), ("saturated + curves + grain", saturated as Edit)] {
            let mut s = DevelopSettings::default();
            edit(&mut s);
            let req = RenderRequest { space, ..RenderRequest::fit(640, 640) };
            check(&format!("{space:?} {name}"), &src, &raw, &s, &req);
        }
    }
}

#[test]
fn tint_directions_match_cpu_for_raw_and_rendered_sources() {
    if !gpu() {
        return;
    }
    let src = Arc::new(Rgb32f::filled(64, 64, [0.18; 3]));
    for info in [
        SourceInfo::default(),
        SourceInfo { raw: true, relative_wb: true, ..Default::default() },
        SourceInfo { raw: true, as_shot_temp: 4200.0, as_shot_tint: 15.0, ..Default::default() },
    ] {
        for delta in [-50.0, 50.0] {
            let mut s = DevelopSettings::default();
            s.wb.mode = WbMode::Custom;
            s.wb.temp = info.as_shot_temp;
            s.wb.tint = info.as_shot_tint + delta;
            check("tint direction", &src, &info, &s, &RenderRequest::fit(64, 64));
        }
    }
}

/// Issue #323: windows of a zoomed frame. The GPU renders the window like the CPU does: the
/// vignette and airlight belong to the whole frame, spots grow the window they work on.
#[test]
fn windows_match() {
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::PixelWindow;
    let src = scene(1, 960, 640);
    let info = SourceInfo { raw: true, ..Default::default() };
    let win = PixelWindow { x: 1200, y: 800, w: 640, h: 480 };
    let req = RenderRequest { window: Some(win), ..RenderRequest::fit(3000, 2000) };
    let mut cases = cases();
    cases.push(("vignette at the corner", |s| {
        s.vignette.amount = -80.0;
        s.vignette.midpoint = 10.0;
    }));
    cases.push(("spot reading from outside", |s| {
        s.spots.push(Spot {
            points: vec![Point::new(0.45, 0.45)],
            size: 0.03,
            feather: 30.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.15, 0.0)),
            ..Default::default()
        });
    }));
    for (name, edit) in cases {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        let name = format!("window: {name}");
        check(&name, &src, &info, &s, &req);
    }
    // the corner window (where the vignette is strong)
    let mut s = DevelopSettings::default();
    s.vignette.amount = -80.0;
    s.vignette.midpoint = 10.0;
    let corner = RenderRequest { window: Some(PixelWindow { x: 2360, y: 1520, w: 640, h: 480 }), ..RenderRequest::fit(3000, 2000) };
    check("window: vignette corner", &src, &info, &s, &corner);
    // Apple ProRAW: Lightroom's Highlights / Shadows read the whole frame's neighbourhood
    let proraw = SourceInfo { proraw: Some(proraw_tone()), ..info };
    let mut s = DevelopSettings { process: Process::V17.version(), ..DevelopSettings::default() };
    assert!(lightcraft_pipeline::proraw::active(&s, &proraw).is_some());
    (s.light.contrast, s.light.highlights, s.light.shadows, s.light.whites) = (25.0, -60.0, 60.0, -20.0);
    check("window: ProRAW highlights / shadows", &src, &proraw, &s, &req);
}

/// Issue #323: a window of a big photo is cut from the whole source on the device (288 MB for 24 MP).
/// Keeping that upload with the view's stages counted it against the stage budget on every tick of
/// a drag and got the stages cleared, and the upload and resampling redone: the window's stages are
/// its own pixels, not the photo's.
// (these two share the process's one big source: a test lock keeps them from replacing each other's)
static BIG_SOURCE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The big photo of these tests: 10.24 MP, a 117 MiB source. That is over what a view keeps with its
/// stages (96 MiB, so it is shared) and within a 128 MiB storage binding (the WebGPU default, and
/// the limit of Mesa's lavapipe), so the source goes to the device on every adapter. A source
/// over the device's limit is resampled on the CPU instead and never uploaded, which would leave
/// these tests nothing to check.
const BIG: usize = 3200;

#[test]
fn a_window_does_not_keep_the_whole_source_on_the_device() {
    let _lock = BIG_SOURCE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::PixelWindow;
    let src = scene(1, BIG, BIG);
    let info = SourceInfo { raw: true, ..Default::default() };
    let stages = StageCache::default();
    let s = DevelopSettings::default();
    let req = RenderRequest { window: Some(PixelWindow { x: 2000, y: 1500, w: 640, h: 480 }), ..RenderRequest::fit(BIG, BIG) };
    let _ = lightcraft_gpu::render(&src, &info, &s, &req, Some(&stages)).expect("gpu render");
    let held = lightcraft_gpu::stage_bytes(&stages);
    assert!(held < 100 << 20, "the view's GPU stages hold {} MiB for a 640×480 window", held >> 20);
    // …and the next tick of a drag reuses what is there
    let mut s2 = s.clone();
    s2.light.exposure = 0.5;
    let again = lightcraft_gpu::render(&src, &info, &s2, &req, Some(&stages)).expect("gpu render");
    assert_eq!((again.image.width, again.image.height), (640, 480));
    assert!(lightcraft_gpu::stage_bytes(&stages) < 100 << 20);
}

/// Issue #410: a zoom window uploads only the rectangle of the original it reads (plus taps), not
/// the whole photo. Two views covering the same area share one upload, panning replaces the cut
/// instead of growing it, the view's `GpuStages` keeps only the current window's entry (not
/// earlier pans), and an idle app (`trim_pool(0)`) gives the shared cut back.
#[test]
fn a_zoom_window_uploads_only_its_source_cut_and_shares_it() {
    let _lock = BIG_SOURCE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::PixelWindow;
    let src = scene(1, BIG, BIG);
    let whole_bytes = BIG * BIG * 12;
    let info = SourceInfo { raw: true, ..Default::default() };
    let s = DevelopSettings::default();
    let (after, before) = (StageCache::default(), StageCache::default());
    let at = |x: usize, w: usize, h: usize| RenderRequest { window: Some(PixelWindow { x, y: 1500, w, h }), ..RenderRequest::fit(BIG, BIG) };
    let start = lightcraft_gpu::source_uploads();
    // After and Before on the same window (and a smaller sub-window inside it) share one upload
    lightcraft_gpu::render(&src, &info, &s, &at(1000, 640, 480), Some(&after)).expect("gpu render");
    let cut_bytes = lightcraft_gpu::shared_source_bytes();
    assert!(cut_bytes > 0 && cut_bytes < whole_bytes / 4, "cut is {cut_bytes} B vs whole {whole_bytes} B");
    lightcraft_gpu::render(&src, &info, &s, &at(1000, 640, 480), Some(&before)).expect("gpu render");
    lightcraft_gpu::render(&src, &info, &s, &at(1100, 320, 240), Some(&before)).expect("gpu render");
    assert_eq!(lightcraft_gpu::source_uploads() - start, 1, "one upload for the same or smaller window across two views");
    // Panning outside replaces the cut (still window-sized) and keeps only one windowed stage entry
    let stages_after_first = lightcraft_gpu::stage_bytes(&after);
    for x in [1600, 2200] {
        lightcraft_gpu::render(&src, &info, &s, &at(x, 640, 480), Some(&after)).expect("gpu render");
        assert!(lightcraft_gpu::shared_source_bytes() < whole_bytes / 4, "pan cut stays small");
    }
    let after_gpu = after.peek_extension::<lightcraft_gpu::GpuStages>().expect("gpu stages");
    assert_eq!(after_gpu.len(), 1, "panning keeps only the current zoom window in GpuStages");
    assert!(lightcraft_gpu::stage_bytes(&after) <= stages_after_first * 3 / 2, "stage bytes stay bounded to one window");
    lightcraft_gpu::trim_pool(0);
    assert_eq!(lightcraft_gpu::shared_source_bytes(), 0, "an idle app gives it back");
    let before_reupload = lightcraft_gpu::source_uploads();
    lightcraft_gpu::render(&src, &info, &s, &at(1000, 640, 480), Some(&after)).expect("gpu render");
    assert_eq!(lightcraft_gpu::source_uploads() - before_reupload, 1);
}

/// Issue #410: window renders uploaded as source cuts equal the whole frame cut to the window,
/// with lens warp, lateral CA, perspective, user rotation, flip, crop + straighten, and both
/// 1:1 and prefiltered (downscaled) zoom levels; and a smaller window that reads the larger
/// window's stored cut (one view's stages) equals the same window rendered from its own cut.
#[test]
fn a_zoomed_window_matches_the_whole_frame_with_warp_rotation_and_crop() {
    // (the shared source cut is one per process: the other window tests would replace it)
    let _lock = BIG_SOURCE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    if !gpu() {
        return;
    }
    use lightcraft_develop::{EmbeddedLens, EmbeddedWarp};
    use lightcraft_geom::{CropGeometry, Orientation, Point, Rect};
    use lightcraft_pipeline::PixelWindow;
    let src = scene(1, 1400, 960);
    let lens = EmbeddedLens {
        warp: Some(EmbeddedWarp {
            planes: [[1.0, -0.04, 0.015, 0.0, 0.001, -0.002], [1.0, -0.035, 0.012, 0.0, 0.001, -0.002], [1.0, -0.03, 0.01, 0.0, 0.001, -0.002]],
            center: Point::new(0.51, 0.49),
            radius: 0.6,
        }),
        ..Default::default()
    };
    let info = SourceInfo { raw: true, lens: Some(lens), ..Default::default() };
    let mut s = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    s.crop.flip_h = true;
    s.crop.geometry = CropGeometry { rect: Rect::new(0.08, 0.1, 0.92, 0.9), angle: 4.5 };
    s.optics.lens_profile = true;
    s.optics.distortion = -35.0;
    s.optics.ca_red = 50.0;
    s.optics.ca_blue = -40.0;
    s.geometry.horizontal = 15.0;
    s.geometry.vertical = -10.0;
    // Turn off spatial stages whose border reaches outside a small window so geometry equality is exact.
    s.detail.nr_color = 0.0;
    s.detail.sharpen_amount = 0.0;
    // Both 1:1 (no prefilter) and ~50 % zoom (prefilter active: cut through resize_with taps)
    for (name, long) in [("1:1", 1200usize), ("prefiltered 50%", 540usize)] {
        let whole_req = RenderRequest::fit(long, long);
        let whole = lightcraft_gpu::render(&src, &info, &s, &whole_req, None).expect("whole").image;
        let (fw, fh) = (whole.width, whole.height);
        for (tag, win) in [
            ("centre", PixelWindow { x: fw / 4, y: fh / 4, w: fw / 3, h: fh / 3 }),
            ("corner", PixelWindow { x: fw - fw / 3, y: fh - fh / 3, w: fw / 3, h: fh / 3 }),
        ] {
            let win_req = RenderRequest { window: Some(win), ..whole_req };
            let part = lightcraft_gpu::render(&src, &info, &s, &win_req, None).expect("window").image;
            let crop = whole.crop(win.x, win.y, win.w, win.h);
            let (_, max, _) = diff(&part, &crop);
            assert_eq!(max, 0, "{name} {tag}: window differs from whole frame by {max} levels");
        }
        // a zoom inside the window just rendered reads that window's larger cut, at another origin
        let stages = StageCache::default();
        let large = PixelWindow { x: fw / 6, y: fh / 6, w: fw / 2, h: fh / 2 };
        let small = PixelWindow { x: fw / 4, y: fh / 4, w: fw / 4, h: fh / 4 };
        lightcraft_gpu::render(&src, &info, &s, &RenderRequest { window: Some(large), ..whole_req }, Some(&stages)).expect("large window");
        let uploads = lightcraft_gpu::source_uploads();
        let small_req = RenderRequest { window: Some(small), ..whole_req };
        let reused = lightcraft_gpu::render(&src, &info, &s, &small_req, Some(&stages)).expect("small window").image;
        assert_eq!(lightcraft_gpu::source_uploads(), uploads, "{name}: the smaller window reads the larger one's cut");
        let own = lightcraft_gpu::render(&src, &info, &s, &small_req, None).expect("small window, own cut").image;
        let (_, max, _) = diff(&reused, &own);
        assert_eq!(max, 0, "{name}: the larger cut renders the smaller window {max} levels off its own cut");
    }
}

/// Raw decoding keeps negative channels (near-black sensor noise through a saturating camera matrix, a NIKON D780
/// profile's): pushed and edited, the GPU renders them as the CPU does.
#[test]
fn negative_channels_match_cpu() {
    if !gpu() {
        return;
    }
    let m = [[3.48f32, -2.41, -0.06], [-0.41, 1.57, -0.16], [0.32, -1.86, 2.58]];
    let noise = |x: usize, y: usize, c: usize| {
        let h = ((x * 7919 + y * 104_729 + c * 1_299_709) as u32).wrapping_mul(2_654_435_761);
        (h >> 8) as f32 / (1u32 << 24) as f32 * 0.008 - 0.004
    };
    let src = Arc::new(Rgb32f::from_fn(320, 240, |x, y| {
        let g = 0.0005 * 1.02f32.powi(x as i32);
        let cam: [f32; 3] = std::array::from_fn(|c| g + noise(x, y, c));
        std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2])
    }));
    assert!(src.data.iter().flatten().any(|v| *v < 0.0));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(320, 240);
    for (name, edit) in cases() {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        s.light.exposure += 4.0;
        check(&format!("negatives +4 EV, {name}"), &src, &info, &s, &req);
    }
}

/// A non-trivial 3D LUT (cross-process look: lifted blacks, warm highlights, swapped-ish blues).
fn look_lut(n: usize, domain_max: f32) -> lightcraft_pipeline::lut::Lut3d {
    let mut data = Vec::with_capacity(n * n * n);
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let c = [r, g, b].map(|v| v as f32 / (n - 1) as f32 * domain_max);
                data.push([
                    (0.06 + 0.9 * c[0].powf(0.9) + 0.05 * c[2]).min(1.0),
                    (0.04 + 0.92 * c[1] * (1.0 - 0.1 * c[2])).min(1.0),
                    (0.1 + 0.6 * c[2] + 0.2 * c[0] * c[1]).min(1.0),
                ]);
            }
        }
    }
    lightcraft_pipeline::lut::Lut3d { size: n, data, domain_min: [0.0; 3], domain_max: [domain_max; 3], title: None }
}

/// LUT profiles render on the GPU (the table is applied after grain, blended by the amount).
#[test]
fn lut_profiles_match() {
    if !gpu() {
        return;
    }
    let src = scene(1, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    lightcraft_pipeline::lut::register("lut:gpu-test-17", look_lut(17, 1.0));
    lightcraft_pipeline::lut::register("lut:gpu-test-domain", look_lut(9, 1.2));
    for (id, amount) in [("lut:gpu-test-17", 100.0), ("lut:gpu-test-17", 160.0), ("lut:gpu-test-domain", 60.0)] {
        for (name, edit) in [("default", (|_| {}) as Edit), ("saturated + curves + grain", saturated as Edit)] {
            let mut s = DevelopSettings::default();
            edit(&mut s);
            s.profile.id = id.into();
            s.profile.amount = amount;
            check(&format!("{id} {amount} {name}"), &src, &raw, &s, &RenderRequest::fit(640, 640));
        }
    }
}

/// [`check`] for the float HDR render, compared on the sRGB curve (unbounded above SDR white) in
/// 8-bit steps. `over`: the samples must leave SDR.
fn check_hdr(name: &str, src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, over: bool) {
    use lightcraft_color::transfer::linear_to_srgb;
    use lightcraft_pipeline::{DeepSamples, OutputDepth};
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..*req };
    let cpu = render(src, info, s, &req);
    let gpu = lightcraft_gpu::try_render(src, info, s, &req, None).expect("a float render on the GPU, without the CPU fallback");
    let (cd, gd) = (cpu.deep.expect("CPU float samples"), gpu.deep.expect("GPU float samples"));
    assert_eq!((cd.width, cd.height, cd.space), (gd.width, gd.height, gd.space), "{name}");
    let (DeepSamples::F32(c), DeepSamples::F32(g)) = (&cd.samples, &gd.samples) else { panic!("{name}: float samples") };
    assert_eq!(c.len(), g.len(), "{name}");
    let peak = s.hdr.peak();
    assert!(g.iter().all(|v| (0.0..=peak).contains(v)), "{name}: GPU samples outside 0..{peak}");
    let above = g.iter().filter(|v| **v > 1.0).count() as f64 / g.len() as f64;
    assert_eq!(above > 0.0, over, "{name}: {:.3}% of the samples above SDR white", above * 100.0);
    let (mut sum, mut max) = (0f64, 0f64);
    for (a, b) in c.iter().zip(g) {
        let d = f64::from((linear_to_srgb(*a) - linear_to_srgb(*b)).abs()) * 255.0;
        sum += d;
        max = max.max(d);
    }
    let mean = sum / c.len() as f64;
    eprintln!("{name:<36} {}x{}  mean {mean:.4}  max {max:.3}  above SDR {:.2}%", cd.width, cd.height, above * 100.0);
    assert!(mean < HDR_MEAN_STEPS && max <= HDR_MAX_STEPS, "{name}: mean {mean:.4}, max {max:.3} steps");
    let (mean, max, _) = diff(&cpu.image, &gpu.image);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "{name}: 8-bit image mean {mean:.4}, max {max}");
    assert_eq!(cpu.histogram.total, gpu.histogram.total, "{name}");
}

/// The float HDR render matches the CPU's on every process, through every stage with an HDR rule:
/// tone map and highlight desaturation to the peak, V4's operators, vignette, gamut map, curves
/// above SDR white, grain and LUT profiles.
#[test]
fn hdr_float_render_matches() {
    if !gpu() {
        return;
    }
    let src = scene(1, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(640, 640);
    let hdr = |p: Process| {
        let mut s = DevelopSettings { process: p.version(), ..Default::default() };
        s.hdr.enabled = true;
        s.hdr.max_ev = 3.0;
        s.light.exposure = 1.5;
        s
    };
    for p in Process::ALL {
        let mut s = hdr(p);
        check_hdr(&format!("{p:?} HDR"), &src, &raw, &s, &req, true);
        typical(&mut s);
        s.light.exposure = 1.5;
        s.light.contrast = 35.0;
        s.light.whites = 40.0;
        s.light.blacks = -30.0;
        check_hdr(&format!("{p:?} HDR typical"), &src, &raw, &s, &req, true);
    }
    lightcraft_pipeline::lut::register("lut:gpu-test-hdr", look_lut(17, 1.0));
    let cases: [(&str, Edit); 7] = [
        ("HDR vignette out", |s| s.vignette.amount = -40.0),
        ("HDR vignette lighten", |s| s.vignette.amount = 40.0),
        ("HDR saturated", saturated),
        ("HDR curves", |s| {
            s.curve.master = vec![Point::new(0.0, 0.05), Point::new(0.5, 0.55), Point::new(1.0, 0.95)];
            s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.45), Point::new(1.0, 1.0)];
            s.curve.refine_saturation = 20.0;
        }),
        ("HDR grain", |s| {
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("HDR LUT", |s| {
            s.profile.id = "lut:gpu-test-hdr".into();
            s.profile.amount = 80.0;
        }),
        ("HDR peak 1 stop", |s| s.hdr.max_ev = 1.0),
    ];
    for (name, edit) in cases {
        let mut s = hdr(Process::LATEST);
        edit(&mut s);
        check_hdr(name, &src, &raw, &s, &req, true);
    }
    // Apple ProRAW: Lightroom's chain with the highlights lifted past white
    let proraw = SourceInfo { proraw: Some(proraw_tone()), ..raw.clone() };
    let mut s = hdr(Process::V17);
    assert!(lightcraft_pipeline::proraw::active(&s, &proraw).is_some());
    check_hdr("ProRAW HDR", &src, &proraw, &s, &req, true);
    (s.light.contrast, s.light.highlights, s.light.shadows, s.light.whites) = (25.0, -40.0, 30.0, 20.0);
    check_hdr("ProRAW HDR edited", &src, &proraw, &s, &req, true);
    let s = hdr(Process::LATEST);
    for space in lightcraft_pipeline::OutputSpace::ALL {
        check_hdr(&format!("HDR in {space:?}"), &src, &raw, &s, &RenderRequest { space, ..req }, true);
    }
    let win = RenderRequest { window: Some(lightcraft_pipeline::PixelWindow { x: 200, y: 100, w: 320, h: 240 }), ..RenderRequest::fit(900, 600) };
    check_hdr("HDR window", &src, &raw, &s, &win, true);
    check_hdr("HDR draft", &src, &raw, &s, &RenderRequest { quality: Quality::Draft, ..req }, true);
    let proof =
        Some(lightcraft_pipeline::Proof { space: lightcraft_pipeline::OutputSpace::Srgb, dest_warning: false, display_warning: false, profile: 0 });
    check_hdr("HDR soft proof", &src, &raw, &s, &RenderRequest { space: lightcraft_pipeline::OutputSpace::Rec2020, proof, ..req }, true);
    // an edit with HDR off: the same request is the linear float render, 0..1
    let mut s = DevelopSettings::default();
    typical(&mut s);
    check_hdr("HDR off", &src, &raw, &s, &req, false);
}

/// The float output in several bands of rows, with position-dependent grain.
#[test]
fn hdr_float_render_matches_in_bands() {
    if !gpu() {
        return;
    }
    let src = scene(3, 3000, 2000);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    s.hdr.enabled = true;
    s.hdr.max_ev = 2.0;
    s.light.exposure = 1.5;
    s.grain.amount = 30.0;
    check_hdr("HDR banded", &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(3000, 2000), true);
}

/// Refine Edges on a mask is the cross guided filter on the device, blended by √refine.
#[test]
fn refine_edges_match() {
    if !gpu() {
        return;
    }
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for refine in [15.0, 60.0, 100.0] {
        let mut s = DevelopSettings::default();
        typical(&mut s);
        s.masks = vec![
            Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Radial { center: Point::new(0.45, 0.55), rx: 0.3, ry: 0.2, angle: 10.0, feather: 30.0, invert: false },
                }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: 0.9, saturation: -30.0, ..Default::default() },
                refine,
                ..Default::default()
            },
            Mask {
                components: vec![MaskComponent {
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.5) },
                }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -0.7, amount: 70.0, ..Default::default() },
                refine: refine / 2.0,
                invert: true,
                ..Default::default()
            },
        ];
        check(&format!("refine edges {refine}"), &src, &raw, &s, &RenderRequest::fit(640, 640));
        let gpu = |s: &DevelopSettings| lightcraft_gpu::render(&src, &raw, s, &RenderRequest::fit(640, 640), None).expect("gpu render").image;
        let unrefined = DevelopSettings { masks: s.masks.iter().map(|m| Mask { refine: 0.0, ..m.clone() }).collect(), ..s.clone() };
        // (a light refine barely moves a soft radial edge; a strong one visibly does)
        assert!(refine < 50.0 || diff(&gpu(&s), &gpu(&unrefined)).1 > 3, "refine {refine} changes the mask");
    }
}

#[test]
fn soft_proofs_match() {
    if !gpu() {
        return;
    }
    // Soft proofing against an output space (matrix proofs): into the proof gamut, back to the
    // output space, with the destination and display gamut warnings painted alike on both renderers.
    // Saturated edits put plenty of colours outside the smaller proof spaces.
    use lightcraft_pipeline::{OutputSpace, Proof};
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for space in [OutputSpace::Srgb, OutputSpace::AdobeRgb, OutputSpace::DisplayP3] {
        for (dest_warning, display_warning) in [(false, false), (true, false), (false, true), (true, true)] {
            for out in [OutputSpace::Srgb, OutputSpace::Rec2020] {
                let mut s = DevelopSettings::default();
                saturated(&mut s);
                let proof = Some(Proof { space, dest_warning, display_warning, profile: 0 });
                let req = RenderRequest { space: out, proof, ..RenderRequest::fit(640, 640) };
                let name = format!("proof {space:?} → {out:?} warn {dest_warning}/{display_warning}");
                if dest_warning || display_warning {
                    check_warned(&name, &src, &raw, &s, &req);
                } else {
                    check(&name, &src, &raw, &s, &req);
                }
            }
        }
    }
    // the case is meaningful: proofing sRGB from Rec. 2020 output warns on some pixels, and the GPU paints the same ones
    let mut s = DevelopSettings::default();
    saturated(&mut s);
    let req = RenderRequest {
        space: OutputSpace::Rec2020,
        proof: Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: false, profile: 0 }),
        ..RenderRequest::fit(640, 640)
    };
    let warned = |i: &Rgba8| i.data.iter().filter(|p| p[1] == 0 && p[2] == 0 && p[0] > 200).count();
    let (cpu, gpu) = (render(&src, &raw, &s, &req).image, lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu render").image);
    assert!(warned(&cpu) > 100, "{} warned pixels", warned(&cpu));
    let (a, b) = (warned(&cpu), warned(&gpu));
    assert!(a.abs_diff(b) as f64 <= 1e-4 * cpu.data.len() as f64, "warned pixels: CPU {a}, GPU {b}");
    // an output-device profile (a 3D table) stays on the CPU
    let n = 2;
    let lut = lightcraft_pipeline::ProofLut::new(n, vec![[0.5, 0.5, 0.5, 0.0]; n * n * n]).unwrap();
    let id = lightcraft_pipeline::register_proof_profile(0x5eed_9f00, lut);
    let req = RenderRequest {
        proof: Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: false, profile: id }),
        ..RenderRequest::fit(64, 64)
    };
    assert!(lightcraft_gpu::render(&src, &raw, &DevelopSettings::default(), &req, None).is_none(), "declined: the CPU renders it");
}

/// Process V3 sharpening (its own Radius band, gain and Detail mix) and the smooth V3 Vignette response, GPU against
/// CPU: Amount 50 / Radius 1.0 / Detail 25 / Masking 0 with Vignette -50, then other Radius, Masking and Detail values,
/// at a full-size, a downscaled and a preview-sized output (the band's sigma follows the original's pixels).
#[test]
fn process_v3_sharpening_and_vignette_match() {
    if !gpu() {
        return;
    }
    let (w, h) = (1800, 1200);
    let src = scene(3, w, h);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let preview = SourceInfo { raw: true, native_long: Some(6000), ..Default::default() };
    let base = |s: &mut DevelopSettings| {
        s.process = Process::V3.version();
        s.detail.sharpen_amount = 50.0;
        s.detail.sharpen_radius = 1.0;
        s.detail.sharpen_detail = 25.0;
        s.detail.sharpen_masking = 0.0;
        s.vignette.amount = -50.0;
    };
    let edits: [(&str, Edit); 5] = [
        ("V3 sharpen 50/1.0/25/0 + vignette -50", |_| {}),
        ("V3 sharpen radius 3", |s| s.detail.sharpen_radius = 3.0),
        ("V3 sharpen radius 0.5", |s| s.detail.sharpen_radius = 0.5),
        ("V3 sharpen masking 60, detail 0", |s| {
            s.detail.sharpen_masking = 60.0;
            s.detail.sharpen_detail = 0.0;
        }),
        ("V3 sharpen detail 100, amount 150", |s| {
            s.detail.sharpen_detail = 100.0;
            s.detail.sharpen_amount = 150.0;
        }),
    ];
    // not vacuous: the CPU render with the sharpening and the vignette differs from one without
    let plain = DevelopSettings { process: Process::V3.version(), ..Default::default() };
    let mut edited = plain.clone();
    base(&mut edited);
    let (without, with) = (render(&src, &raw, &plain, &RenderRequest::fit(w, h)).image, render(&src, &raw, &edited, &RenderRequest::fit(w, h)).image);
    let (changed, _, _) = diff(&without, &with);
    let mut sharp = edited.clone();
    sharp.vignette.amount = 0.0;
    let (sharpened, _, _) = diff(&without, &render(&src, &raw, &sharp, &RenderRequest::fit(w, h)).image);
    eprintln!(
        "adapter {:?}; vignette + sharpening change the CPU render by mean {changed:.3} LSB, sharpening alone by {sharpened:.3}",
        lightcraft_gpu::adapter_name()
    );
    assert!(changed > 0.5 && sharpened > 0.05, "the edits must be visible for the comparison to mean anything: {changed}, {sharpened}");
    let mut worst = (0.0f64, 0u8);
    for (name, edit) in edits {
        let mut s = DevelopSettings::default();
        base(&mut s);
        edit(&mut s);
        for (scale, info, req) in [
            ("full", &raw, RenderRequest::fit(w, h)),
            ("1200", &raw, RenderRequest::fit(1200, 1200)),
            ("preview 720 of 6000", &preview, RenderRequest::fit(720, 720)),
        ] {
            let (m, x) = check(&format!("{name} [{scale}]"), &src, info, &s, &req);
            worst = (worst.0.max(m), worst.1.max(x));
        }
    }
    eprintln!("V3 sharpening + vignette, worst: mean {:.4} LSB, max {} LSB", worst.0, worst.1);
}

/// Spot removal on the device: Clone, Heal and Remove (automatic source, scored on the device),
/// brushed strokes, overlapping spots (each reads what the earlier ones left), feather 0 and
/// spots cut by the image edge and sources past it; on process V13 by the device kernels, on V14 (the
/// pinned heal) by each spot's box read back, healed on the CPU and written back.
#[test]
fn spots_match() {
    if !gpu() {
        return;
    }
    use lightcraft_develop::{Process, SpotMode};
    let src = scene(3, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let spot = |mode, pts: &[(f64, f64)], size, feather, off: Option<(f64, f64)>| Spot {
        mode,
        points: pts.iter().map(|p| Point::new(p.0, p.1)).collect(),
        size,
        feather,
        opacity: 100.0,
        source_offset: off.map(|o| Point::new(o.0, o.1)),
        ..Default::default()
    };
    let sets: Vec<(&str, Vec<Spot>)> = vec![
        ("clone", vec![spot(SpotMode::Clone, &[(0.3, 0.4)], 0.04, 40.0, Some((0.15, 0.05)))]),
        ("heal", vec![spot(SpotMode::Heal, &[(0.6, 0.5)], 0.05, 60.0, Some((-0.12, 0.1)))]),
        ("remove (auto source)", vec![spot(SpotMode::Remove, &[(0.5, 0.45)], 0.03, 50.0, None)]),
        ("remove near the edge (auto)", vec![spot(SpotMode::Remove, &[(0.04, 0.5)], 0.03, 50.0, None)]),
        ("brushed heal stroke", vec![spot(SpotMode::Heal, &[(0.2, 0.7), (0.3, 0.72), (0.4, 0.69)], 0.02, 30.0, Some((0.0, -0.15)))]),
        ("feather 0, half opacity", vec![Spot { opacity: 50.0, ..spot(SpotMode::Clone, &[(0.7, 0.3)], 0.04, 0.0, Some((-0.2, 0.0))) }]),
        ("source past the edge", vec![spot(SpotMode::Heal, &[(0.1, 0.5)], 0.04, 50.0, Some((-0.2, 0.0)))]),
        ("cut by the edge", vec![spot(SpotMode::Heal, &[(0.99, 0.02)], 0.05, 50.0, Some((-0.2, 0.2)))]),
        (
            "overlapping, auto after manual",
            vec![
                spot(SpotMode::Clone, &[(0.45, 0.5)], 0.04, 50.0, Some((0.1, 0.0))),
                spot(SpotMode::Remove, &[(0.47, 0.52)], 0.04, 50.0, None),
                spot(SpotMode::Heal, &[(0.5, 0.5)], 0.03, 70.0, Some((0.0, 0.12))),
            ],
        ),
    ];
    for ((name, spots), process) in sets.into_iter().flat_map(|set| [Process::V13, Process::V14].map(|p| (set.clone(), p))) {
        let mut s = DevelopSettings { process: process.version(), ..Default::default() };
        typical(&mut s);
        s.spots = spots;
        check(&format!("spots ({process:?}): {name}"), &src, &raw, &s, &RenderRequest::fit(640, 640));
    }
}

/// Defringe on the device: purple and green at several amounts and hue ranges, at preview and
/// full size (its filter radius follows the output size).
#[test]
fn defringe_matches() {
    if !gpu() {
        return;
    }
    let src = scene(1, 1800, 1200);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for (purple, green, hue) in [(4.0, 0.0, (30.0, 70.0)), (0.0, 10.0, (20.0, 80.0)), (20.0, 15.0, (0.0, 100.0))] {
        let mut s = DevelopSettings::default();
        typical(&mut s);
        s.color.saturation = 40.0;
        s.optics.defringe_purple_amount = purple;
        s.optics.defringe_green_amount = green;
        s.optics.defringe_purple_hue_lo = hue.0;
        s.optics.defringe_purple_hue_hi = hue.1;
        s.optics.defringe_green_hue_lo = hue.0;
        s.optics.defringe_green_hue_hi = hue.1;
        for edge in [640, 1800] {
            check(&format!("defringe {purple}/{green} {hue:?} @{edge}"), &src, &raw, &s, &RenderRequest::fit(edge, edge));
        }
    }
}

/// The histogram counted on the device is exactly the CPU's count of the image the GPU returned,
/// for whole frames (small and over 1 MP, where it samples) and for windows cut back after spots.
#[test]
fn device_histogram_is_exact() {
    if !gpu() {
        return;
    }
    let raw = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings::default();
    typical(&mut s);
    for (w, h) in [(640, 427), (2400, 1600)] {
        let src = scene(0, w, h);
        let r = lightcraft_gpu::render(&src, &raw, &s, &RenderRequest::fit(w, h), None).expect("gpu render");
        assert_eq!(r.histogram, lightcraft_raster::Histogram::of_srgb8(&r.image), "{w}x{h}");
    }
    // a window with a spot reading from outside it: the render grows, the histogram is of the cut
    let src = scene(0, 3000, 2000);
    s.spots = vec![Spot { points: vec![Point::new(0.5, 0.5)], size: 0.02, source_offset: Some(Point::new(0.15, 0.0)), ..Default::default() }];
    let req = RenderRequest { window: Some(lightcraft_pipeline::PixelWindow { x: 1200, y: 800, w: 500, h: 400 }), ..RenderRequest::fit(3000, 2000) };
    let r = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu render");
    assert_eq!((r.image.width, r.image.height), (500, 400));
    assert_eq!(r.histogram, lightcraft_raster::Histogram::of_srgb8(&r.image), "window");
}

#[test]
fn mask_color_grading_gpu_matches_cpu() {
    if !gpu() {
        return;
    }
    let src = scene(0, 320, 240);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings::default();
    let adjust = lightcraft_develop::LocalAdjustments {
        grading: lightcraft_develop::ColorGrading {
            shadows: Wheel { hue: 220.0, sat: 65.0, lum: -25.0 },
            midtones: Wheel { hue: 140.0, sat: 30.0, lum: 10.0 },
            highlights: Wheel { hue: 35.0, sat: 70.0, lum: 20.0 },
            global: Wheel::default(),
            blending: 60.0,
            balance: -20.0,
        },
        amount: 120.0,
        ..Default::default()
    };
    s.masks.push(Mask {
        id: 1,
        name: "Graded".into(),
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.35, ry: 0.3, angle: 0.0, feather: 50.0, invert: false },
        }],
        adjust,
        ..Default::default()
    });
    let req = RenderRequest::fit(320, 240);
    let cpu = render(&src, &raw, &s, &req).image;
    let gpu = lightcraft_gpu::try_render(&src, &raw, &s, &req, None).expect("GPU render without CPU fallback").image;
    let (mean, max, _) = diff(&cpu, &gpu);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "mask grading CPU vs GPU: mean {mean:.3}, max {max}");
}

#[test]
fn mask_whites_and_blacks_gpu_matches_cpu() {
    if !gpu() {
        return;
    }
    let src = scene(0, 320, 240);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .expect("valid knots");
    let raw = SourceInfo { raw: true, camera_tone: Some(curve), ..Default::default() };
    let req = RenderRequest::fit(320, 240);
    let make = |whites: f64, blacks: f64, amount: f64, hdr: bool| {
        let mut s = DevelopSettings::default();
        s.hdr.enabled = hdr;
        s.hdr.max_ev = 2.0;
        s.masks.push(Mask {
            id: 1,
            name: "Tone".into(),
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.4, ry: 0.35, angle: 0.0, feather: 50.0, invert: false },
            }],
            adjust: lightcraft_develop::LocalAdjustments { whites, blacks, amount, ..Default::default() },
            ..Default::default()
        });
        s
    };
    for (w, b, amt) in [(100.0, 0.0, 100.0), (-100.0, 0.0, 100.0), (0.0, 100.0, 100.0), (0.0, -100.0, 100.0), (80.0, -80.0, 150.0)] {
        let s = make(w, b, amt, false);
        let cpu = render(&src, &raw, &s, &req).image;
        let gpu_img = lightcraft_gpu::try_render(&src, &raw, &s, &req, None).expect("GPU render without CPU fallback").image;
        let (mean, max, _) = diff(&cpu, &gpu_img);
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "mask ({w}, {b}, {amt}) CPU vs GPU: mean {mean:.3}, max {max}");
    }
    let s_hdr = make(80.0, -60.0, 100.0, true);
    let hdr_req = RenderRequest { depth: lightcraft_pipeline::OutputDepth::F32Hdr, ..req };
    check_hdr("HDR mask whites/blacks", &src, &raw, &s_hdr, &hdr_req, true);
}

/// Fork: a mask's Lens Blur renders whatever the number of masks before it, in a cached window on the CPU and the GPU
/// (official builds stop at a memory budget, `masks::max_masks`), and the linear cache follows what the mask blurs.
#[test]
fn a_late_masks_lens_blur_renders_in_a_cached_window() {
    if !gpu() {
        return;
    }
    use lightcraft_pipeline::{PixelWindow, render_cached};
    let src = Arc::new(Rgb32f::from_fn(1200, 800, |x, _| if x % 4 < 2 { [0.5; 3] } else { [0.1; 3] }));
    let info = SourceInfo::default();
    let win = PixelWindow { x: 2920, y: 1940, w: 160, h: 120 };
    let req = RenderRequest { window: Some(win), ..RenderRequest::fit(6000, 4000) };
    let mut s = DevelopSettings::default();
    let before = 24u32;
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 0.0, invert: false };
    let plain = Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], ..Default::default() };
    s.masks = (1..=before).map(|id| Mask { id, ..plain.clone() }).collect();
    let cache = StageCache::default();
    let draw = |s: &DevelopSettings| {
        let cpu = render(&src, &info, s, &req).image;
        assert_eq!(render_cached(&src, &info, s, &req, &cache).image, cpu);
        let device = |cache| lightcraft_gpu::try_render(&src, &info, s, &req, cache).expect("gpu").image;
        let fresh = device(None);
        assert_eq!(device(Some(&cache)), fresh);
        let (mean, max, _) = diff(&cpu, &fresh);
        eprintln!("late mask: mean {mean:.4} LSB, max {max} LSB");
        assert!(mean < MEAN_LSB && max <= MAX_LSB, "mean {mean}, max {max}");
        cpu
    };
    let sharp = draw(&s);
    let mut blur = Mask { id: before + 1, ..plain.clone() };
    blur.adjust.lens_blur = 4.0;
    blur.adjust.lens_blur_transition = 0.0;
    s.masks.push(blur);
    assert!(draw(&s) != sharp, "the last mask's blur is drawn");
    // Same radius, but the selected side is now outside the window.
    if let Some(m) = s.masks.last_mut() {
        m.adjust.lens_blur_outside = true;
    }
    assert!(draw(&s) == sharp);
}
