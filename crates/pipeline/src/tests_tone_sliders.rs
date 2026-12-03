//! Contrast, Whites and Blacks are strong sliders on every tone path: camera-look raws, raws
//! without a look and display-referred files (JPEG, PNG) respond alike. Process V1 and V2 keep
//! their original (weaker) display and camera response (`docs/process-versions.md`).

use lightcraft_develop::{DevelopSettings, Process};

use crate::SourceInfo;
use crate::finish::base_tone;
use crate::tone::{CameraTone, ToneMap};

#[derive(Clone, Copy, Debug)]
enum Path {
    Camera,
    Raw,
    Display,
}

const PATHS: [Path; 3] = [Path::Camera, Path::Raw, Path::Display];

fn camera() -> CameraTone {
    // A camera-like curve: a gentle S through the midtones, rolling off to 1.
    let knots = std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.2 * x).exp()]
    });
    CameraTone::new(knots).expect("valid knots")
}

fn tone(process: Process, path: Path, contrast: f64, whites: f64, blacks: f64) -> ToneMap {
    let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
    s.light.contrast = contrast;
    s.light.whites = whites;
    s.light.blacks = blacks;
    let info = match path {
        Path::Camera => SourceInfo { raw: true, camera_tone: Some(camera()), ..SourceInfo::default() },
        Path::Raw => SourceInfo { raw: true, ..SourceInfo::default() },
        Path::Display => SourceInfo::default(),
    };
    base_tone(&s, &info, 1.0)
}

/// d log(output) / d log(input) at middle grey, over ±0.25 EV.
fn grey_slope(t: &ToneMap) -> f32 {
    let (lo, hi) = (0.18 * 2f32.powf(-0.25), 0.18 * 2f32.powf(0.25));
    (t.apply(hi) / t.apply(lo)).log2() / 0.5
}

fn at(process: Process, path: Path, c: f64, w: f64, b: f64, y: f32) -> f32 {
    tone(process, path, c, w, b).apply(y)
}

fn contrast_ratio(process: Process, path: Path, c: f64) -> f32 {
    grey_slope(&tone(process, path, c, 0.0, 0.0)) / grey_slope(&tone(process, path, 0.0, 0.0, 0.0))
}

/// Prints the measurements (`cargo test -p lightcraft-pipeline tests_tone_sliders -- --nocapture`).
#[test]
fn slider_response_report() {
    for process in [Process::V2, Process::V3] {
        for path in PATHS {
            let f = |c, w, b, y| at(process, path, c, w, b, y);
            eprintln!(
                "{process:?} {path:?}: contrast slope x{:.2} / x{:.2} | whites@0.7 {:.3} {:.3} {:.3} @0.9 {:.3} {:.3} {:.3} | blacks@0.01 {:.4} {:.4} {:.4} @0.03 {:.4} {:.4} {:.4}",
                contrast_ratio(process, path, 100.0),
                contrast_ratio(process, path, -100.0),
                f(0., -100., 0., 0.7),
                f(0., 0., 0., 0.7),
                f(0., 100., 0., 0.7),
                f(0., -100., 0., 0.9),
                f(0., 0., 0., 0.9),
                f(0., 100., 0., 0.9),
                f(0., 0., -100., 0.01),
                f(0., 0., 0., 0.01),
                f(0., 0., 100., 0.01),
                f(0., 0., -100., 0.03),
                f(0., 0., 0., 0.03),
                f(0., 0., 100., 0.03),
            );
        }
    }
}

/// Visible at +-30, strong but not destructive at +-100, on every path.
#[test]
fn v3_sliders_are_visible_and_bounded_on_every_path() {
    let p = Process::V3;
    for path in PATHS {
        let f = |c, w, b, y| at(p, path, c, w, b, y);
        let n = |y| f(0., 0., 0., y);
        // Contrast: clearly visible at +-30, a strong but bounded S-curve at +-100
        let (c30, c100) = (contrast_ratio(p, path, 30.0), contrast_ratio(p, path, 100.0));
        let (m30, m100) = (contrast_ratio(p, path, -30.0), contrast_ratio(p, path, -100.0));
        assert!(c30 >= 1.1 && (1.45..=1.7).contains(&c100), "{path:?}: contrast + x{c30} x{c100}");
        assert!(m30 <= 0.92 && (0.5..=0.7).contains(&m100), "{path:?}: contrast - x{m30} x{m100}");
        // Whites: +100 pushes bright tones into clipping but not the midtones; -100 pulls white down
        assert!(f(0., 30., 0., 0.8) >= n(0.8) * 1.1 || n(0.8) >= 0.97, "{path:?}: whites +30");
        assert!(f(0., -30., 0., 0.8) <= n(0.8) * 0.9, "{path:?}: whites -30");
        for y in [0.7, 0.9] {
            assert!(f(0., 100., 0., y) >= 0.97, "{path:?}: whites +100 at {y}: {}", f(0., 100., 0., y));
            assert!(f(0., -100., 0., y) <= 0.7 * n(y) && f(0., -100., 0., y) >= 0.3 * n(y), "{path:?}: whites -100 at {y}");
        }
        assert!(f(0., 100., 0., 0.18) < 0.9 && f(0., 100., 0., 0.18) <= 2.6 * n(0.18), "{path:?}: whites +100 spares the midtones");
        assert!(f(0., -100., 0., 0.18) >= 0.75 * n(0.18), "{path:?}: whites -100 spares the midtones");
        // Blacks: -30 visible; -100 crushes the deepest tones only; +100 lifts them visibly
        assert!(f(0., 0., -30., 0.01) <= 0.75 * n(0.01), "{path:?}: blacks -30");
        assert!(f(0., 0., -100., 0.01) <= 0.1 * n(0.01).max(0.01), "{path:?}: blacks -100 at 0.01");
        assert!(f(0., 0., -100., 0.03) <= 0.7 * n(0.03), "{path:?}: blacks -100 at 0.03");
        assert!(f(0., 0., -100., 0.18) >= 0.8 * n(0.18), "{path:?}: blacks -100 spares the midtones");
        for y in [0.01, 0.03] {
            assert!(f(0., 0., 30., y) >= n(y) + 0.008, "{path:?}: blacks +30 at {y}");
            assert!(f(0., 0., 100., y) >= n(y) + 0.02, "{path:?}: blacks +100 at {y}");
        }
        assert!(f(0., 0., 100., 0.18) <= 1.25 * n(0.18), "{path:?}: blacks +100 spares the midtones");
    }
}

/// The three paths agree on how strong each slider is.
#[test]
fn v3_paths_agree_within_tolerance() {
    let p = Process::V3;
    for c in [100.0, -100.0] {
        let r: Vec<f32> = PATHS.iter().map(|&x| contrast_ratio(p, x, c)).collect();
        assert!(r.iter().all(|v| (v - r[1]).abs() < 0.2), "contrast {c}: {r:?}");
    }
    for w in [100.0, -100.0] {
        // the change in EV of a bright tone
        let r: Vec<f32> = PATHS.iter().map(|&x| (at(p, x, 0., w, 0., 0.8) / at(p, x, 0., 0., 0., 0.8)).log2().clamp(-3.0, 1.0)).collect();
        assert!(r.iter().all(|v| (v - r[1]).abs() < 0.6), "whites {w}: {r:?}");
    }
}

/// Neutral sliders are the identity of each path's base curve, white stays white (issue #1945),
/// and every setting is monotone, finite and in range.
#[test]
fn v3_neutral_is_identity_and_curves_are_sane() {
    for path in PATHS {
        let neutral = tone(Process::V3, path, 0.0, 0.0, 0.0);
        let legacy = tone(Process::V2, path, 0.0, 0.0, 0.0);
        // equal up to the legacy path's gamma round trip
        assert!(neutral.lut().iter().zip(legacy.lut()).all(|(a, b)| (a - b).abs() <= 1e-5 * b.max(1.0)), "{path:?}: neutral differs from V2");
        for (c, w, b) in [
            (100., 0., 0.),
            (-100., 0., 0.),
            (0., 100., 0.),
            (0., -100., 0.),
            (0., 0., 100.),
            (0., 0., -100.),
            (100., 100., -100.),
            (-100., -100., 100.),
            (40., -30., 20.),
        ] {
            let t = tone(Process::V3, path, c, w, b);
            let mut prev = -1.0f32;
            for i in 0..2400 {
                let y = 1e-5 * 1.01f32.powi(i);
                let o = t.apply(y);
                assert!(o.is_finite() && (0.0..=1.0).contains(&o), "{path:?} {c} {w} {b} at {y}: {o}");
                assert!(o >= prev - 1e-5, "{path:?} {c} {w} {b} at {y}: {o} < {prev}");
                prev = o;
            }
        }
    }
    let display = tone(Process::V3, Path::Display, 0.0, 0.0, 0.0);
    assert!((display.apply(1.0) - 1.0).abs() < 1e-3);
}

/// Whites +100 reaches clipping in a bright tone that is below white in the file.
#[test]
fn v3_whites_reach_clipping_on_display_sources() {
    let t = tone(Process::V3, Path::Display, 0.0, 100.0, 0.0);
    assert!(t.apply(0.7) > 0.9999);
    assert!(t.apply(0.3) < 0.8, "the midtones are not clipped");
}

/// HDR renders keep working: bounded by the peak, monotone, SDR range as SDR.
#[test]
fn v3_hdr_peak_is_bounded_and_monotone() {
    for path in PATHS {
        for (c, w, b) in [(0., 0., 0.), (100., 100., -100.), (-60., -100., 100.)] {
            let mut s = DevelopSettings { process: Process::V3.version(), ..DevelopSettings::default() };
            (s.light.contrast, s.light.whites, s.light.blacks) = (c, w, b);
            let info = match path {
                Path::Camera => SourceInfo { raw: true, camera_tone: Some(camera()), ..SourceInfo::default() },
                Path::Raw => SourceInfo { raw: true, ..SourceInfo::default() },
                Path::Display => SourceInfo::default(),
            };
            let t = base_tone(&s, &info, 4.0);
            let mut prev = -1.0f32;
            for i in 0..2400 {
                let o = t.apply(1e-5 * 1.01f32.powi(i));
                assert!(o.is_finite() && (0.0..=4.0).contains(&o) && o >= prev - 1e-5, "{path:?} {c} {w} {b}: {o} < {prev}");
                prev = o;
            }
        }
    }
}

/// Mask local Whites and Blacks move the white and black points strongly on both display-referred
/// and camera-look raw sources, stay monotonic and neutral, spare midtones, and have no seam at 0.
#[test]
fn mask_whites_and_blacks_move_the_ends_and_spare_midtones() {
    use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    use lightcraft_raster::Rgb32f;

    let ramp = Rgb32f::from_fn(256, 8, |x, _| {
        if x == 0 {
            [0.0; 3]
        } else {
            // Smooth log ramp from deep shadows (~0.002) through midtones to bright highlights (~1.5).
            let t = x as f32 / 255.0;
            let v = 0.002 * (750.0f32).powf(t);
            [v; 3]
        }
    });
    let full_mask = |whites: f64, blacks: f64, amount: f64| Mask {
        id: 1,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 5.0, ry: 5.0, angle: 0.0, feather: 0.0, invert: false },
        }],
        adjust: LocalAdjustments { whites, blacks, amount, ..Default::default() },
        ..Default::default()
    };
    let req = crate::RenderRequest::fit(256, 8);
    let infos = [("display", SourceInfo::default()), ("camera", SourceInfo { raw: true, camera_tone: Some(camera()), ..SourceInfo::default() })];

    for (label, info) in infos {
        let base = crate::render(&ramp, &info, &DevelopSettings::default(), &req).image;
        let row = |img: &lightcraft_raster::Rgba8| -> Vec<[u8; 4]> { (0..256).map(|x| img.get(x, 4)).collect() };
        let luma = |p: [u8; 4]| f32::from(p[1]);
        let base_row = row(&base);

        // Neutral mask is byte-identical to unmasked.
        let mut s0 = DevelopSettings::default();
        s0.masks.push(full_mask(0.0, 0.0, 100.0));
        assert_eq!(crate::render(&ramp, &info, &s0, &req).image.data, base.data, "{label}: neutral mask changed pixels");

        let shot = |whites: f64, blacks: f64, amount: f64| {
            let mut s = DevelopSettings::default();
            s.masks.push(full_mask(whites, blacks, amount));
            row(&crate::render(&ramp, &info, &s, &req).image)
        };
        let mean_diff = |r: &[[u8; 4]], range: std::ops::Range<usize>| {
            let n = range.len() as f32;
            range.map(|x| luma(r[x]) - luma(base_row[x])).sum::<f32>() / n
        };
        let check_sane = |name: &str, r: &[[u8; 4]]| {
            // Bayer 8x8 dither repeats every 8 px, so samples 8 apart stay strictly non-decreasing.
            assert!((0..248).all(|x| luma(r[x + 8]) >= luma(r[x])), "{label} {name}: ramp folded");
            assert!(r.iter().all(|p| p[0].abs_diff(p[1]) <= 1 && p[1].abs_diff(p[2]) <= 1), "{label} {name}: hue shift on grey");
        };

        // Pick tone bands by baseline luma so the test checks relations on the actual rendered tones.
        let dark_end: Vec<usize> = (1..256).filter(|&x| (15.0..=60.0).contains(&luma(base_row[x]))).collect();
        let mid_band: Vec<usize> = (1..256).filter(|&x| (105.0..=140.0).contains(&luma(base_row[x]))).collect();
        let bright_end: Vec<usize> = (1..256).filter(|&x| (185.0..=235.0).contains(&luma(base_row[x]))).collect();
        let band_diff = |r: &[[u8; 4]], idx: &[usize]| idx.iter().map(|&x| luma(r[x]) - luma(base_row[x])).sum::<f32>() / idx.len() as f32;

        let wh_hi = shot(100.0, 0.0, 100.0);
        let wh_lo = shot(-100.0, 0.0, 100.0);
        check_sane("whites +100", &wh_hi);
        check_sane("whites -100", &wh_lo);
        assert!(band_diff(&wh_hi, &bright_end) > 20.0, "{label}: whites +100 bright diff {}", band_diff(&wh_hi, &bright_end));
        assert!(band_diff(&wh_lo, &bright_end) < -25.0, "{label}: whites -100 bright diff {}", band_diff(&wh_lo, &bright_end));
        assert!(band_diff(&wh_hi, &bright_end) > band_diff(&wh_hi, &mid_band).abs() * 2.0, "{label}: whites +100 spares midtones");
        assert!(band_diff(&wh_lo, &bright_end).abs() > band_diff(&wh_lo, &mid_band).abs() * 2.0, "{label}: whites -100 spares midtones");
        assert!(band_diff(&wh_hi, &dark_end).abs() < 1.0 && band_diff(&wh_lo, &dark_end).abs() < 1.0, "{label}: whites leaves darks alone");

        let bl_lo = shot(0.0, -100.0, 100.0);
        let bl_hi = shot(0.0, 100.0, 100.0);
        check_sane("blacks -100", &bl_lo);
        check_sane("blacks +100", &bl_hi);
        assert!(band_diff(&bl_lo, &dark_end) < -18.0, "{label}: blacks -100 dark diff {}", band_diff(&bl_lo, &dark_end));
        assert!(band_diff(&bl_hi, &dark_end) > 18.0, "{label}: blacks +100 dark diff {}", band_diff(&bl_hi, &dark_end));
        assert!(luma(bl_hi[0]) > 35.0, "{label}: blacks +100 lifts pure black ({})", luma(bl_hi[0]));
        assert!(band_diff(&bl_lo, &dark_end).abs() > band_diff(&bl_lo, &mid_band).abs() * 2.0, "{label}: blacks -100 spares midtones");
        assert!(band_diff(&bl_hi, &dark_end) > band_diff(&bl_hi, &mid_band).abs() * 2.0, "{label}: blacks +100 spares midtones");
        assert!(band_diff(&bl_lo, &bright_end).abs() < 4.0 && band_diff(&bl_hi, &bright_end).abs() < 4.0, "{label}: blacks spares brights");

        // No seam near zero: a 1 % mask changes every tone by at most 2 levels.
        for (w, b) in [(100.0, 0.0), (-100.0, 0.0), (0.0, 100.0), (0.0, -100.0)] {
            let tiny = shot(w, b, 1.0);
            let worst = (0..256).map(|x| (luma(tiny[x]) - luma(base_row[x])).abs()).fold(0.0f32, f32::max);
            assert!(worst <= 2.0, "{label} tiny ({w}, {b}): discontinuity of {worst} levels");
        }
        // Positive Whites never darkens any tone, negative never brightens (within 1-level dither).
        assert!(mean_diff(&wh_hi, 0..256) > 0.0 && (0..256).all(|x| luma(wh_hi[x]) + 1.0 >= luma(base_row[x])));
        assert!(mean_diff(&wh_lo, 0..256) < 0.0 && (0..256).all(|x| luma(wh_lo[x]) <= luma(base_row[x]) + 1.0));
    }
}
