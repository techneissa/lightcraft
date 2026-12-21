//! Issue #562: a mask's edge as masked edits see it. Refine Edges moves the alpha only where it straddles the mask's
//! edge over an edge of the photo, and a grid drawn from the photo is sampled as the coverage it stores.

use super::*;
use lightcraft_develop::{DevelopSettings, MaskComponent};

fn frame(w: usize, h: usize) -> Frame {
    Frame::new(w, h, &DevelopSettings::default(), true)
}

fn one(shape: MaskShape, refine: f64) -> Mask {
    Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], refine, ..Default::default() }
}

/// A dark disc striped light and dark (radius 70 px, centred) on a plain light background, `n × n`, and a hard mask on
/// the disc. Refine Edges at its widest must leave the disc's stripes out of the mask a little way in from its edge,
/// and spread no glow over the plain background a little way out (both did: the whole band of the old window took
/// the photo's texture, and the plain area the blurred mask).
#[test]
fn refine_edges_prints_no_texture_inside_and_no_glow_outside() {
    let n = 256usize;
    let r = 70.0f64;
    let inside = |x: usize, y: usize| (x as f64 + 0.5 - 128.0).hypot(y as f64 + 0.5 - 128.0) < r;
    let img = Rgb32f::from_fn(n, n, |x, y| {
        if !inside(x, y) {
            [0.5; 3]
        } else if (x / 3) % 2 == 0 {
            [0.02; 3]
        } else {
            [0.14; 3]
        }
    });
    let log_l = img.map(crate::local::log_lum);
    let f = frame(n, n);
    let disc = |refine| {
        let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: r / n as f64, ry: r / n as f64, angle: 0.0, feather: 0.0, invert: false };
        evaluate_one(&one(shape, refine), &f, n, n, &img, &log_l, 0.0, None)
    };
    let (plain, refined) = (disc(0.0), disc(100.0));
    let sigma = refine_sigma(&f, n, n, 100.0) as f64;
    // the row through the centre, from 1.5 to 2.5 windows in from the edge, and as far out
    let at = |a: &Plane, d: f64| a.get((128.0 + r + d) as usize, n / 2);
    let texture = (15..=25).map(|k| (at(&plain, -sigma * k as f64 / 10.0) - at(&refined, -sigma * k as f64 / 10.0)).abs()).fold(0.0, f32::max);
    let glow = (15..=25).map(|k| at(&refined, sigma * k as f64 / 10.0)).fold(0.0, f32::max);
    assert!(texture < 0.05, "the stripes inside stay out of the mask: alpha moves by {texture}");
    assert!(glow < 0.02, "no glow over the plain background: alpha {glow}");
    // and it still works on the edge: within a pixel of it the mask changed
    assert!((at(&refined, 0.5) - at(&plain, 0.5)).abs() + (at(&refined, -1.5) - at(&plain, -1.5)).abs() > 0.0);
}

/// Over a plain photo there is no edge to follow: Refine Edges leaves a hard step as it was, in place and hard (it
/// used to blur it into a band as wide as its window, a halo once Exposure moved).
#[test]
fn refine_edges_leaves_a_step_over_a_plain_photo_alone() {
    let (w, h) = (512usize, 64usize);
    let img = Rgb32f::from_fn(w, h, |_, _| [0.18; 3]);
    let log_l = img.map(crate::local::log_lum);
    let f = frame(w, h);
    let step = MaskShape::Linear { start: Point::new(0.499, 0.5), end: Point::new(0.501, 0.5) };
    let plain = evaluate_one(&one(step.clone(), 0.0), &f, w, h, &img, &log_l, 0.0, None);
    for refine in [25.0, 50.0, 80.0, 100.0] {
        let a = evaluate_one(&one(step.clone(), refine), &f, w, h, &img, &log_l, 0.0, None);
        let moved = a.data.iter().zip(&plain.data).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(moved < 1e-3, "refine {refine}: the step moved by {moved}");
    }
}

/// A grid drawn from the photo (`+refined`) holds each cell's mean coverage. Sampled between two cells it reads
/// between them, about their mean, never jumping to one side (a logit interpolation reads 0.9998 halfway between a
/// full cell and a 75 % one, so a soft edge drew as steps a cell wide and a part-covered cell as a hard grey square).
#[test]
fn a_refined_grid_reads_its_coverage_between_cells() {
    let side = 16usize;
    // columns: full, then a ramp down over four cells, then empty
    let ramp = [1.0f32, 1.0, 1.0, 1.0, 1.0, 1.0, 0.8, 0.6, 0.4, 0.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let logit = |c: f32| (c.clamp(1e-6, 1.0 - 1e-6) / (1.0 - c.clamp(1e-6, 1.0 - 1e-6))).ln().clamp(-15.9, 15.9);
    let logits: Vec<f32> = (0..side * side).map(|i| logit(ramp[i % side])).collect();
    let seg = SegMask::from_logits(side, &logits).made_by(&format!("birefnet{REFINED}"));
    let n = side * 8;
    let img = Rgb32f::from_fn(n, n, |_, _| [0.18; 3]);
    let log_l = img.map(crate::local::log_lum);
    let shape = MaskShape::Subject { seg: Some(seg), detail: vec![], edge: 0.0 };
    let a = shape_alpha(&shape, &frame(n, n), n, n, &img, &log_l, 0.0, None);
    let row: Vec<f32> = (0..n).map(|x| a.get(x, n / 2)).collect();
    for k in 5..10 {
        // halfway between the centres of cells k and k + 1: pixel 8k + 8
        let (lo, hi) = (ramp[k + 1], ramp[k]);
        let mid = row[8 * k + 8];
        assert!(mid > lo - 0.02 && mid < hi + 0.02, "between cells {k} and {}: {mid} outside {lo}..{hi}", k + 1);
        assert!((mid - (lo + hi) / 2.0).abs() < 0.06, "between cells {k} and {}: {mid}, their mean {}", k + 1, (lo + hi) / 2.0);
    }
    let steepest = row.windows(2).map(|p| (p[0] - p[1]).abs()).fold(0.0f32, f32::max);
    assert!(steepest < 0.06, "no step: the largest change between neighbouring pixels is {steepest}");
}

/// Drawn smaller than its cells (a fitted view of a fine grid), a pixel over a refined edge reads the share of it the
/// grid covers, not the cell its centre falls in (which drew the edge in steps a pixel high).
#[test]
fn a_refined_grid_drawn_small_reads_each_pixels_share() {
    let side = 64usize;
    // the left 33 columns covered: the edge a quarter of the way into output pixel 8 (cells 32..36)
    let logits: Vec<f32> = (0..side * side).map(|i| if i % side < 33 { 15.9 } else { -15.9 }).collect();
    let seg = SegMask::from_logits(side, &logits).made_by(&format!("birefnet{REFINED}"));
    let n = 16;
    let img = Rgb32f::from_fn(n, n, |_, _| [0.18; 3]);
    let log_l = img.map(crate::local::log_lum);
    let shape = MaskShape::Subject { seg: Some(seg), detail: vec![], edge: 0.0 };
    let a = shape_alpha(&shape, &frame(n, n), n, n, &img, &log_l, 0.0, None);
    let share = a.get(8, n / 2);
    assert!(share > 0.1 && share < 0.4, "a quarter of the pixel covered reads {share}");
    assert!(a.get(7, n / 2) > 0.95 && a.get(9, n / 2) < 0.05, "{} / {}", a.get(7, n / 2), a.get(9, n / 2));
}
