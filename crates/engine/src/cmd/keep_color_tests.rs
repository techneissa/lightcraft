use lightcraft_develop::{DevelopSettings, SettingsGroup};
use serde_json::json;

use crate::Session;

fn develop(s: &Session) -> std::sync::Arc<DevelopSettings> {
    s.develop_of(s.active().unwrap()).unwrap()
}

/// Keep Color commands reach every control, persist through JSON, undo in single steps, and enforce limits.
#[test]
fn commands_set_every_control_save_and_undo() {
    let mut s = Session::with_demo();
    s.execute("keepColor.addColor", &json!({"color": "#cc3020"})).unwrap();
    s.execute(
        "keepColor.set",
        &json!({
            "range": 65,
            "amount": 85,
            "boost": 40,
            "hueRange": 70,
            "satRange": 35,
            "lumRange": 80,
            "softness": 30,
            "bwMix": {"red": 40, "blue": -50},
            "tintColor": "#c49a6c",
            "tintAmount": 55,
            "area": {"center": {"x": 0.4, "y": 0.5}, "rx": 0.25, "ry": 0.2, "angle": 15, "feather": 40}
        }),
    )
    .unwrap();
    s.execute("develop.set", &json!({"control": "keepColor.boost", "value": 60})).unwrap();
    let kc = develop(&s).keep_color.clone();
    assert_eq!(kc.colors.len(), 1);
    assert_eq!((kc.range, kc.amount, kc.boost, kc.hue_range, kc.sat_range, kc.lum_range, kc.softness), (65.0, 85.0, 60.0, 70.0, 35.0, 80.0, 30.0));
    assert_eq!((kc.bw_mix.red, kc.bw_mix.blue), (40.0, -50.0));
    assert!(kc.tint_color.is_some() && kc.tint_amount == 55.0);
    assert!(kc.area.is_some());
    // JSON round-trip
    let saved = serde_json::to_value(&*develop(&s)).unwrap();
    let back: DevelopSettings = serde_json::from_value(saved).unwrap();
    assert_eq!(back.keep_color, kc);
    // Undo
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(develop(&s).keep_color.boost, 40.0);
    // Max 5 colours enforced
    for hex in ["#112233", "#223344", "#334455", "#445566"] {
        s.execute("keepColor.addColor", &json!({"color": hex})).unwrap();
    }
    assert_eq!(develop(&s).keep_color.colors.len(), 5);
    assert!(s.execute("keepColor.addColor", &json!({"color": "#556677"})).is_err());
    s.execute("keepColor.removeColor", &json!({"index": 0})).unwrap();
    assert_eq!(develop(&s).keep_color.colors.len(), 4);
    s.execute("keepColor.clear", &json!({})).unwrap();
    assert!(develop(&s).keep_color.colors.is_empty());
}

/// Picking from the photo reads the photo without Keep Color applied; `add: true` appends up to 5; off-photo fails.
#[test]
fn pick_reads_photo_supports_add_and_refuses_off_photo() {
    let mut s = Session::with_demo();
    let r1 = s.execute("keepColor.pick", &json!({"x": 0.4, "y": 0.5})).unwrap();
    assert_eq!(r1["colors"].as_array().map(Vec::len), Some(1));
    let r2 = s.execute("keepColor.pick", &json!({"x": 0.6, "y": 0.3, "add": true})).unwrap();
    assert_eq!(r2["colors"].as_array().map(Vec::len), Some(2));
    assert!(s.execute("keepColor.pick", &json!({"x": 1.5, "y": 0.5})).is_err());
}

/// `index` replaces that colour only (a non-first colour's eyedropper); the area's `invert` is set and saved.
#[test]
fn pick_with_an_index_sets_that_colour_only_and_area_invert_saves() {
    let mut s = Session::with_demo();
    s.execute("keepColor.set", &json!({"colors": ["#cc3020", "#2030cc", "#20cc30"]})).unwrap();
    let before = develop(&s).keep_color.colors.clone();
    let r = s.execute("keepColor.pick", &json!({"x": 0.4, "y": 0.5, "index": 1})).unwrap();
    let after = develop(&s).keep_color.colors.clone();
    assert_eq!(after.len(), 3);
    assert_eq!((after[0], after[2]), (before[0], before[2]), "the other colours stay");
    assert_ne!(after[1], before[1], "the second colour is the picked one");
    assert_eq!(r["colors"][1], lightcraft_pipeline::recolor::to_hex(after[1]));
    assert!(s.execute("keepColor.pick", &json!({"x": 0.4, "y": 0.5, "index": 3})).is_err());

    s.execute("keepColor.set", &json!({"area": {}})).unwrap();
    assert!(!develop(&s).keep_color.area.unwrap().invert);
    s.execute("keepColor.set", &json!({"area": {"invert": true}})).unwrap();
    let saved = serde_json::to_value(&*develop(&s)).unwrap();
    let back: lightcraft_develop::DevelopSettings = serde_json::from_value(saved).unwrap();
    assert!(back.keep_color.area.unwrap().invert);
}

/// Copy, Paste and Sync carry Keep Color via its own settings group.
#[test]
fn copy_and_paste_carry_keep_color() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.visible_cloned().into_iter().take(2).collect();
    s.selection = crate::Selection { ids: vec![ids[0]], active: Some(ids[0]) };
    s.execute("keepColor.set", &json!({"colors": ["#cc3020"], "amount": 75, "boost": 30, "tintColor": "#c49a6c", "tintAmount": 50})).unwrap();
    s.execute("develop.copy", &json!({"groups": SettingsGroup::default_copy()})).unwrap();
    s.selection = crate::Selection { ids: vec![ids[1]], active: Some(ids[1]) };
    s.execute("develop.paste", &json!({})).unwrap();
    let pasted = develop(&s).keep_color.clone();
    assert_eq!(pasted.colors.len(), 1);
    assert_eq!((pasted.amount, pasted.boost, pasted.tint_amount), (75.0, 30.0, 50.0));
    assert!(pasted.tint_color.is_some());
}
