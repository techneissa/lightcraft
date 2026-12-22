//! Colour Range (issue #279): one click selects a surface in light and shade, and nothing else.

use crate::masks::color_range::{median, representatives};
use crate::masks::*;

/// The selection-space colour of each pixel (as `mask.sampleColor` reads it).
fn labs(img: &Rgb32f) -> Vec<[f32; 3]> {
    img.data.iter().map(|c| lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select(*c))).collect()
}

/// A little multiplicative noise, the same on every run.
fn noise(i: usize) -> f32 {
    let x = (i as u32).wrapping_mul(2_654_435_761).rotate_left(13).wrapping_mul(2_246_822_519);
    1.0 + 0.08 * ((x >> 8) as f32 / (1u32 << 24) as f32 - 0.5)
}

/// Issue #279: a red surface, lit at the top and 2 EV darker in shade at the bottom, beside a neutral grey patch of
/// the same brightness, with some noise. One click on the lit red at the default Refine selects all of the red,
/// shade included, without a speckle, and none of the grey.
#[test]
fn one_click_selects_a_surface_in_light_and_shade_and_not_the_grey() {
    let (w, h) = (160usize, 80usize);
    let red = [0.55f32, 0.06, 0.05];
    let grey = [0.15f32; 3];
    let img = Rgb32f::from_fn(w, h, |x, y| {
        let base = if x < 100 { if y < 40 { red } else { red.map(|v| v * 0.25) } } else { grey };
        base.map(|v| v * noise(y * w + x))
    });
    let log_l = img.map(crate::local::log_lum);
    let f = Frame::new(w, h, &Default::default(), true);
    // the click: the median of the neighbourhood on the lit red
    let all = labs(&img);
    let near: Vec<[f32; 3]> = (18..23).flat_map(|y| (48..53).map(move |x| y * w + x)).map(|i| all[i]).collect();
    let sample = median(&near).unwrap();
    let a = shape_alpha(&MaskShape::ColorRange { samples: vec![sample], refine: 50.0, tuning: None }, &f, w, h, &img, &log_l, 0.0, None);
    let (mut lit, mut shade, mut grey_max) = (f32::MAX, f32::MAX, 0f32);
    // (a few pixels in from the edges between the patches, where the soft edge is)
    for y in 0..h {
        for x in 0..w {
            let v = a.get(x, y);
            if x < 95 && y < 35 {
                lit = lit.min(v);
            } else if x < 95 && y > 45 {
                shade = shade.min(v);
            } else if x > 105 {
                grey_max = grey_max.max(v);
            }
        }
    }
    assert!(lit > 0.95, "the lit red is selected: {lit}");
    assert!(shade > 0.95, "the red in shade is selected: {shade}");
    assert!(grey_max < 0.05, "the grey stays out: {grey_max}");
}

/// A box over two colours picks both; a box over one flat colour picks that one only.
#[test]
fn a_box_picks_the_colours_in_it() {
    let red = lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select([0.55, 0.06, 0.05]));
    let blue = lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select([0.05, 0.1, 0.5]));
    let two: Vec<[f32; 3]> = (0..400).map(|i| if i % 5 < 3 { red } else { blue }).collect();
    let reps = representatives(&two, 4);
    assert_eq!(reps.len(), 2, "{reps:?}");
    let near = |c: [f32; 3]| reps.iter().any(|r| (0..3).all(|k| (r[k] - f64::from(c[k])).abs() < 1e-4));
    assert!(near(red) && near(blue), "{reps:?}");
    // a single stray pixel is not a colour of its own
    let mut one = vec![red; 400];
    one[7] = blue;
    assert_eq!(representatives(&one, 4).len(), 1);
    assert!(representatives(&[], 4).is_empty());
}

/// Issue #491: using the shared matcher (`tuning: Some(...)`), a coloured surface in light and shade beside a near
/// colour is selected in both lights while the near colour stays out, and each per-axis width (hue, saturation,
/// lightness) widens what the mask reaches.
#[test]
fn shared_matcher_takes_surface_in_light_and_shade_and_widths_widen() {
    use lightcraft_develop::ColorRangeTuning;
    let (w, h) = (200usize, 80usize);
    let lit_red = [0.55f32, 0.06, 0.05];
    let shade_red = lit_red.map(|v| v * 0.25); // 2 EV darker
    let near_orange = [0.55f32, 0.20, 0.04]; // near hue
    let muted_red = [0.35f32, 0.19, 0.18]; // same hue/lightness, much lower saturation
    let deep_red = lit_red.map(|v| v * 0.04); // very dark shade
    let img = Rgb32f::from_fn(w, h, |x, y| {
        if x < 60 {
            if y < 40 { lit_red } else { shade_red }
        } else if x < 105 {
            near_orange
        } else if x < 150 {
            muted_red
        } else {
            deep_red
        }
    });
    let log_l = img.map(crate::local::log_lum);
    let f = Frame::new(w, h, &Default::default(), true);
    let sample = lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select(lit_red)).map(f64::from);
    let run = |refine, tuning: ColorRangeTuning| {
        let shape = MaskShape::ColorRange { samples: vec![sample], refine, tuning: Some(tuning) };
        shape_alpha(&shape, &f, w, h, &img, &log_l, 0.0, None)
    };
    let a = run(50.0, ColorRangeTuning::default());
    assert!(a.get(30, 20) > 0.95, "lit red selected: {}", a.get(30, 20));
    assert!(a.get(30, 60) > 0.95, "shaded red selected: {}", a.get(30, 60));
    assert!(a.get(82, 40) < 0.05, "near orange left out: {}", a.get(82, 40));

    // Each width slider widens what its axis reaches
    let hue_lo = run(50.0, ColorRangeTuning { hue_range: 30.0, ..Default::default() }).get(82, 40);
    let hue_hi = run(50.0, ColorRangeTuning { hue_range: 95.0, ..Default::default() }).get(82, 40);
    assert!(hue_hi > hue_lo + 0.5, "hue width widens into near orange: {hue_lo} -> {hue_hi}");

    let sat_lo = run(50.0, ColorRangeTuning { sat_range: 20.0, ..Default::default() }).get(127, 40);
    let sat_hi = run(50.0, ColorRangeTuning { sat_range: 95.0, ..Default::default() }).get(127, 40);
    assert!(sat_hi > sat_lo + 0.5, "saturation width widens into muted red: {sat_lo} -> {sat_hi}");

    let lum_lo = run(50.0, ColorRangeTuning { lum_range: 15.0, ..Default::default() }).get(175, 40);
    let lum_hi = run(50.0, ColorRangeTuning { lum_range: 95.0, ..Default::default() }).get(175, 40);
    assert!(lum_hi > lum_lo + 0.5, "lightness width widens into deep shade: {lum_lo} -> {lum_hi}");

    // Legacy JSON without `tuning` deserializes with `tuning: None` (keeps legacy matcher)
    let legacy: MaskShape = serde_json::from_str(r#"{"kind":"colorRange","samples":[[0.5,0.1,0.05]],"refine":50.0}"#).unwrap();
    assert!(matches!(legacy, MaskShape::ColorRange { tuning: None, .. }));
    assert!(!serde_json::to_string(&legacy).unwrap().contains("tuning"));
}

/// Issue #491: `Overlay::MaskRange` draws the mask's reach like Recolor's ⌥ view (full colour inside, dimmed grey
/// outside, hiding the mask's own adjustments so the underlying colours stay visible).
#[test]
fn mask_range_overlay_keeps_inside_colour_and_dims_outside() {
    use lightcraft_develop::{ColorRangeTuning, DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp};
    let (w, h) = (80usize, 40usize);
    let red = [0.55f32, 0.06, 0.05];
    let blue = [0.05f32, 0.10, 0.50];
    let src = Rgb32f::from_fn(w, h, |x, _| if x < 40 { red } else { blue });
    let info = crate::SourceInfo::default();
    let sample = lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select(red)).map(f64::from);
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 3,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::ColorRange { samples: vec![sample], refine: 50.0, tuning: Some(ColorRangeTuning::default()) },
        }],
        adjust: LocalAdjustments { saturation: -100.0, ..Default::default() },
        ..Default::default()
    });
    let req = crate::RenderRequest { overlay: crate::Overlay::MaskRange(3), ..crate::RenderRequest::fit(w, h) };
    let img = crate::render(&src, &info, &s, &req).image;
    let inside = img.data[20 * w + 15];
    let outside = img.data[20 * w + 65];
    assert!(inside[0] > inside[2] + 60, "red inside keeps its colour despite -100 sat: {inside:?}");
    assert!(outside[0].abs_diff(outside[2]) <= 4, "blue outside is drained to grey: {outside:?}");
    let (k, v) = crate::Overlay::MaskRange(3).to_parts();
    assert_eq!(crate::Overlay::from_parts(k, v), crate::Overlay::MaskRange(3));
}

/// #491 audit: the shared matcher measures saturation on the scene colour, as the legacy matcher does (#279), so the
/// lit side of a red surface, 3 EV above the sample and past 1.0, stays in the mask (after the selection tone map it
/// reads far less saturated: 0.47 before the fix).
#[test]
fn shared_matcher_keeps_a_lit_side_above_one() {
    use lightcraft_develop::ColorRangeTuning;
    let (w, h) = (40usize, 20usize);
    let red = [0.55f32, 0.06, 0.05];
    let lit = red.map(|v| v * 8.0);
    let img = Rgb32f::from_fn(w, h, |x, _| if x < 20 { red } else { lit });
    let f = Frame::new(w, h, &Default::default(), true);
    let sample = lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select(red)).map(f64::from);
    let shape = MaskShape::ColorRange { samples: vec![sample], refine: 50.0, tuning: Some(ColorRangeTuning::default()) };
    // (no edge smoothing: `log_l` not the output's size)
    let a = shape_alpha(&shape, &f, w, h, &img, &Plane::new(0, 0), 0.0, None);
    assert!(a.get(10, 10) > 0.95, "the sampled red: {}", a.get(10, 10));
    assert!(a.get(30, 10) > 0.95, "its lit side above 1.0: {}", a.get(30, 10));
}
