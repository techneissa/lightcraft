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

/// Issue #574: an edit saved before today's colour matching keeps it (no `rule`) through a copy, a move of another slider
/// and a merge onto a photo with today's, until one of its colours or ranges changes; a new edit has today's.
#[test]
fn an_older_edit_keeps_its_matching_until_a_colour_or_range_changes() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.visible_cloned().into_iter().take(2).collect();
    let on = |s: &mut Session, i: usize| s.selection = crate::Selection { ids: vec![ids[i]], active: Some(ids[i]) };
    let rules = |s: &Session| {
        let d = develop(s);
        let lightcraft_develop::MaskShape::ColorRange { tuning: Some(t), .. } = d.masks[0].components[0].shape else { panic!("a color range") };
        [d.keep_color.rule, d.color_swaps[0].rule, t.rule, d.masks[0].adjust.recolor_rule as u8]
    };
    let mask = json!({"id": 1, "components": [{"op": "add", "invert": false, "shape": {"kind": "colorRange", "samples": [[0.5, 0.1, 0.05]], "refine": 60.0,
        "tuning": {"hueRange": 50.0, "satRange": 50.0, "lumRange": 50.0, "softness": 50.0}}}], "adjust": {"recolor": 100.0, "recolor_r": 0.5}});
    let mut old = serde_json::to_value(DevelopSettings::default()).unwrap();
    old["fork_keep_color"] =
        json!({"colors": [[0.5, 0.2, 0.7]], "range": 80.0, "hue_range": 50.0, "sat_range": 50.0, "lum_range": 50.0, "softness": 50.0});
    old["fork_color_swaps"] = json!([{"on": true, "from": [0.5, 0.2, 0.7], "to": [0.2, 0.6, 0.3], "range": 80.0}]);
    old["masks"] = json!([mask]);
    let old: DevelopSettings = serde_json::from_value(old).unwrap();
    on(&mut s, 0);
    s.set_develop(ids[0], old, "Older edit").unwrap();
    s.execute("keepColor.set", &json!({"amount": 70})).unwrap();
    s.execute("develop.set", &json!({"control": "colorSwap.0.intensity", "value": 70})).unwrap();
    s.execute("mask.recolor", &json!({"id": 1, "amount": 70})).unwrap();
    assert_eq!(rules(&s), [0; 4], "no colour or range has changed");
    // pasted onto a photo with today's matching, it still is the older edit
    s.execute("develop.copy", &json!({"groups": ["keepColor", "colorSwap", "masks"]})).unwrap();
    on(&mut s, 1);
    s.execute("keepColor.addColor", &json!({"color": "#cc3020"})).unwrap();
    assert_eq!(develop(&s).keep_color.rule, 1, "a new pick has today's");
    s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(rules(&s), [0; 4], "a paste keeps the look");
    // a range moved by the slider's control, by a command, and by a new shape
    let id = develop(&s).masks[0].id;
    let mut shape = serde_json::to_value(&develop(&s).masks[0].components[0].shape).unwrap();
    s.execute("mask.update", &json!({"id": id, "shape": shape})).unwrap();
    assert_eq!(rules(&s), [0; 4], "the same shape again");
    shape["refine"] = json!(70.0);
    s.execute("mask.update", &json!({"id": id, "shape": shape})).unwrap();
    s.execute("develop.set", &json!({"control": "keepColor.range", "value": 90})).unwrap();
    s.execute("develop.set", &json!({"control": "colorSwap.0.lumRange", "value": 90})).unwrap();
    s.execute("mask.recolor", &json!({"id": id, "range": 30})).unwrap();
    assert_eq!(rules(&s), [1; 4]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(rules(&s), [1, 1, 1, 0], "undo brings the older matching back");
    let saved = serde_json::to_value(&*develop(&s)).unwrap();
    assert_eq!(serde_json::from_value::<DevelopSettings>(saved).unwrap(), *develop(&s));
}
