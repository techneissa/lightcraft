use super::*;
use crate::keep_color::KeepColorStage;
use crate::masks::color_range;
use crate::recolor::{Reference, Window, membership};
use lightcraft_color::perceptual::lch_to_lab;
use lightcraft_develop::{ColorRangeTuning, DevelopSettings};
use serde_json::json;

/// Red, orange, yellow, green, aqua, blue, purple, magenta.
const PICKS: [&str; 8] = ["#cc3020", "#e07a1f", "#e0c020", "#3a9a3a", "#20b0b0", "#2c50c8", "#7a3fb0", "#c832a0"];

fn lch(hex: &str) -> [f32; 3] {
    lab_to_lch(srgb_to_oklab(crate::recolor::parse_hex(hex).expect("a colour")))
}

/// The weight a Color Range mask of sample `pick` gives the scene colour `p` (both OkLCh), at Range `range`.
fn mask_weight(pick: [f32; 3], p: [f32; 3], range: f64, tuning: ColorRangeTuning) -> f32 {
    let select = |c: [f32; 3]| oklab_from_2020(color_range::tonemap_for_select(c));
    let ms = color_range::matchers(&[select(oklab_to_2020(lch_to_lab(pick))).map(f64::from)], range, tuning);
    let c = oklab_to_2020(lch_to_lab(p));
    ms[0].membership_scene(lab_to_lch(select(c)), color_range::scene_colour(c))[0]
}

/// The weights of `p` for the pick `pick` (both OkLCh) at Range `range`: the matcher as Recolor and Keep Color use it, a
/// Color Range mask, and a mask's Recolor (whose Range is 0 where the others' is 50).
fn weights(pick: [f32; 3], p: [f32; 3], range: f64) -> [f32; 3] {
    let [l, c, h] = pick;
    let key = ColorMatch::from_oklab(lch_to_lab(pick), MatchParams { range, ..Default::default() });
    let r = Reference { l, c, h: [h.cos(), h.sin()], spread: 0.0 };
    let window = Window::new(&r, (range - 50.0) * 2.0);
    [key.weight(p), mask_weight(pick, p, range, ColorRangeTuning::default()), membership(p[0], p[1], p[2], &r, &window)[0]]
}

/// White, greys and black, plain and with a cast as a white balance 10 % out or shadow noise gives, in hue `h`.
fn neutrals(h: f32) -> Vec<[f32; 3]> {
    [(0.98, 0.0185), (0.85, 0.016), (0.57, 0.012), (0.31, 0.01), (0.15, 0.02)].iter().flat_map(|&(l, c)| [[l, 0.0, h], [l, c, h]]).collect()
}

/// Issue #574: at Range 70 a picked colour keeps all its own versions, and no other colour and no neutral.
#[test]
fn range_70_is_all_of_the_picked_colour_and_no_other() {
    for (i, hex) in PICKS.iter().enumerate() {
        let pick = lch(hex);
        let [l, c, h] = pick;
        let (light, dark) = (l + 0.6 * (0.95 - l), 0.25);
        let mut own = vec![[light, 0.6 * c * light / l, h], [dark, 0.85 * c * dark / l, h], [0.88, 0.04, h], [l, 1.35 * c, h]];
        if *hex == "#7a3fb0" {
            own.extend(["#e6e6fa", "#301934"].map(lch));
        }
        for p in own {
            let w = weights(pick, p, 70.0);
            assert!(w.iter().all(|w| *w > 0.85), "{hex}: its version {p:?} is kept: {w:?}");
        }
        let turned = [45.0f32, 60.0, 90.0, 135.0, 180.0, -135.0, -90.0, -60.0, -45.0].map(|turn| [l, c, h + turn.to_radians()]);
        let others = PICKS.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, hex)| lch(hex));
        for p in turned.into_iter().chain(others).chain(neutrals(h)) {
            let w = weights(pick, p, 70.0);
            // (a mask's Recolor takes some orange with red from its default on: Range must not add to it)
            let default = weights(pick, p, 50.0)[2];
            assert!(w[0].max(w[1]) < 0.1 && w[2] < default.max(0.1) + 1e-4, "{hex}: {p:?} stays out: {w:?}");
        }
    }
}

/// Issue #574: at Range 100 the two neighbouring colours are in too, mostly; the ones behind them and the neutrals never.
#[test]
fn range_100_adds_the_neighbours_and_no_far_colour_or_neutral() {
    for (i, hex) in PICKS.iter().enumerate() {
        let pick = lch(hex);
        for (k, other) in PICKS.iter().enumerate().filter(|(k, _)| *k != i) {
            let w = weights(pick, lch(other), 100.0);
            if matches!((i + 8 - k) % 8, 1 | 7) {
                assert!(w.iter().all(|w| *w > 0.5), "{hex}: its neighbour {other} is kept: {w:?}");
            } else {
                assert!(w.iter().all(|w| *w < 0.1), "{hex}: the far {other} stays out: {w:?}");
            }
        }
        for p in neutrals(pick[2]) {
            let w = weights(pick, p, 100.0);
            assert!(w.iter().all(|w| *w < 0.05), "{hex}: the neutral {p:?} stays out: {w:?}");
        }
    }
    // a picked white takes whites, also a little off, and no colour
    let white = ColorMatch::from_oklab([0.96, 0.002, 0.004], MatchParams { range: 100.0, ..Default::default() });
    assert!(white.weight([0.9, 0.015, 1.0]) > 0.95);
    assert!(white.weight([0.88, 0.05, 1.0]) < 0.05);
}

/// The matching of an edit saved before issue #574, as it was: `[full, hue]`.
fn before_574(pick: [f32; 3], pick_sat: f32, [range, hue, sat_range, lum, softness]: [f32; 5], p: [f32; 3], sat: f32) -> [f32; 2] {
    let width = |mid: f32, share: f32| mid * 4f32.powf(2.0 * (share / 100.0) - 1.0) * (range / 100.0 * 2.0).max(0.05);
    let (wh, ws, wl) = (width(0.47, hue), width(0.25, sat_range), width(0.675, lum));
    let coloured = smooth(0.015, 0.05, pick[1]);
    let angle = wrap(p[2] - pick[2]).abs();
    let (dh, ds, dl) = (angle / wh * coloured, (sat - pick_sat) / ws, (p[0] - pick[0]) / wl);
    let gate = 1.0 - coloured * (1.0 - smooth(0.004, 0.03, p[1]));
    let full = (1.0 - smooth(1.0 - (0.2 + 0.7 * (softness / 100.0)), 1.0, (dh * dh + ds * ds + dl * dl).sqrt())) * gate;
    let loose = 1.0 - smooth(wh * 1.2, wh * 2.0 + 0.1, angle);
    let weak = smooth(0.008, 0.016, p[1]) * (1.0 - smooth(0.03, 0.05, p[1]));
    [full, full.max(loose * weak * coloured * (1.0 - smooth(0.5, 1.0, dl.abs())))]
}

/// A saved edit without a matching rule keeps the pixels it kept, in Recolor, Keep Color, a Color Range mask and a mask's
/// Recolor.
#[test]
fn an_edit_saved_before_the_rule_matches_as_it_did() {
    let ranges = [90.0, 65.0, 40.0, 70.0, 35.0];
    let [range, hue, sat, lum, softness] = ranges;
    let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
    for hex in PICKS {
        let srgb = crate::recolor::parse_hex(hex).expect("a colour");
        let entry = json!({"on": true, "from": srgb, "to": [0.2, 0.6, 0.3], "colors": [srgb], "amount": 100.0,
            "range": range, "hue_range": hue, "sat_range": sat, "lum_range": lum, "softness": softness});
        let s: DevelopSettings = serde_json::from_value(json!({"fork_color_swaps": [entry], "fork_keep_color": entry})).expect("settings");
        let (swap, keep) = (crate::color_swap::ColorSwaps::new(&s).entries[0], KeepColorStage::new(&s));
        let tuning: ColorRangeTuning =
            serde_json::from_value(json!({"hueRange": hue, "satRange": sat, "lumRange": lum, "softness": softness})).expect("tuning");
        let pick = lch(hex);
        let select = |p: [f32; 3]| {
            let c = oklab_to_2020(lch_to_lab(p));
            let scene = lab_to_lch(oklab_from_2020(c));
            (lab_to_lch(oklab_from_2020(color_range::tonemap_for_select(c))), scene[1] / scene[0].max(0.05))
        };
        let (mask_pick, mask_sat) = select(pick);
        let r = Reference { l: pick[0], c: pick[1], h: [pick[2].cos(), pick[2].sin()], spread: 0.0 };
        for i in 0..4000 {
            let p = [0.05 + 0.1 * (i % 10) as f32, 0.02 * (i / 10 % 10) as f32, 0.157 * (i / 100) as f32];
            let want = before_574(pick, pick[1] / pick[0], ranges.map(|v| v as f32), p, p[1] / p[0]);
            let got = swap.membership(p);
            assert!(near(got[0], want[0]) && near(got[1], want[1]), "{hex} Recolor at {p:?}: {got:?}, was {want:?}");
            assert!(near(keep.weight_at(p, None), want[0]), "{hex} Keep Color at {p:?}");
            let (q, q_sat) = select(p);
            let want = before_574(mask_pick, mask_sat, ranges.map(|v| v as f32), q, q_sat)[0];
            let got = mask_weight(pick, p, range, tuning);
            assert!((got - want).abs() < 1e-3, "{hex} Color Range at {p:?}: {got}, was {want}");
            // a mask's Recolor at Range 60: every width by 2^1.2, chroma from 0.01 to 0.025
            let f = 2f32.powf(1.2);
            let (w, angle) = (0.28 * f, wrap(p[2] - pick[2]).abs());
            let q = (p[1] / p[0]) / (pick[1] / pick[0]);
            let by_sat = smooth(0.15 / f * 0.6, 0.15 / f * 2.5, q) * smooth(0.01, 0.025, p[1]);
            let want = (1.0 - smooth(w, w * 2.0 + 0.1, angle)) * by_sat;
            let got = membership(p[0], p[1], p[2], &r, &Window::for_rule(&r, 60.0, 0.0))[0];
            assert!(near(got, want), "{hex} a mask's Recolor at {p:?}: {got}, was {want}");
        }
    }
}
