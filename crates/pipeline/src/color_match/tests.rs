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
    let [sat, scene_c] = color_range::scene_colour(c);
    ms[0].membership_sat(lab_to_lch(select(c)), sat, scene_c)[0]
}

/// Issue #574: at Range 100 a picked colour keeps its light, dark, pale and strong versions, and none of the whites, greys
/// and blacks (also with a cast towards the pick, as a white balance 10 % out or shadow noise gives), nor hues 45° and more
/// away. Recolor and Keep Color share the matcher as it is; a Color Range mask and a mask's Recolor have their own way in.
#[test]
fn range_100_stays_in_the_picked_colour_and_out_of_neutrals() {
    for hex in PICKS {
        let pick = lch(hex);
        let [l, c, h] = pick;
        let (key, r) = (
            ColorMatch::from_oklab(lch_to_lab(pick), MatchParams { range: 100.0, ..Default::default() }),
            Reference { l, c, h: [h.cos(), h.sin()], spread: 0.0 },
        );
        let window = Window::new(&r, 100.0);
        let weights =
            |p: [f32; 3]| [key.weight(p), mask_weight(pick, p, 100.0, ColorRangeTuning::default()), membership(p[0], p[1], p[2], &r, &window)[0]];
        let (light, dark) = (l + 0.6 * (0.95 - l), 0.25);
        for (name, p) in [
            ("light", [light, 0.6 * c * light / l, h]),
            ("dark", [dark, 0.85 * c * dark / l, h]),
            ("pale", [0.88, 0.04, h]),
            ("strong", [l, 1.35 * c, h]),
        ] {
            let w = weights(p);
            assert!(w.iter().all(|w| *w > 0.8), "{hex}: its {name} version is kept: {w:?}");
        }
        for (name, l, cast) in
            [("white", 0.98, 0.0185), ("light grey", 0.85, 0.016), ("grey", 0.57, 0.012), ("dark grey", 0.31, 0.01), ("black", 0.15, 0.02)]
        {
            for c in [0.0, cast] {
                let w = weights([l, c, h]);
                assert!(w.iter().all(|w| *w < 0.05), "{hex}: {name} of chroma {c} stays out: {w:?}");
            }
        }
        for turn in [45.0f32, 60.0, 90.0, 135.0, 180.0, -135.0, -90.0, -60.0, -45.0] {
            let w = weights([l, c, h + turn.to_radians()]);
            assert!(w.iter().all(|w| *w < 0.1), "{hex}: the hue {turn}° away stays out: {w:?}");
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
