//! The fork's tests of `masks.rs`.

use super::*;

#[test]
fn mask_adjust_sets_and_clamps_local_color_grading() {
    let mut s = crate::Session::with_demo();
    let id = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"grading": {"shadows": {"hue": 220, "sat": 150, "lum": -140}, "blending": 75, "balance": 200}}}))
        .unwrap();
    let g = s.develop_of(id).unwrap().masks[0].adjust.grading;
    assert_eq!((g.shadows.hue, g.shadows.sat, g.shadows.lum), (220.0, 100.0, -100.0));
    assert_eq!((g.blending, g.balance), (75.0, 100.0));
    // Partial update preserves previously set wheels and fields.
    s.execute("mask.adjust", &json!({"values": {"grading": {"highlights": {"hue": 40, "sat": 55}}}})).unwrap();
    let g = s.develop_of(id).unwrap().masks[0].adjust.grading;
    assert_eq!((g.shadows.hue, g.shadows.sat, g.blending), (220.0, 100.0, 75.0));
    assert_eq!((g.highlights.hue, g.highlights.sat), (40.0, 55.0));
    // Switching off keeps values.
    s.execute("mask.adjust", &json!({"values": {"grading_off": true}})).unwrap();
    let a = s.develop_of(id).unwrap().masks[0].adjust;
    assert!(a.grading_off && a.grading.highlights.sat == 55.0);
}
