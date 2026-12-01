//! Renaming a Recolor entry (issue #479): a double-click on its name, or Rename in the row's right-click menu, turns
//! the name into a field; the entry stays folded or open as it was.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo's first photo in Edit, with one Recolor entry.
fn app() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 3000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.run("panel.edit", json!({})).unwrap();
    h.app.run("colorSwap.add", json!({})).unwrap();
    h.app.run("section.colorSwap", json!({"solo": true})).unwrap();
    h.settle(SETTLE);
    h
}

fn name(h: &Headless) -> String {
    let id = h.app.session.active().expect("active photo");
    h.app.session.develop_of(id).unwrap_or_default().color_swaps[0].name.clone()
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no {id}"))
}

/// Replace what the focused field holds with `text` and press Return.
fn type_and_return(h: &mut Headless, text: &str) {
    h.request("ui.key", json!({"key": "A", "cmd": true}), T);
    h.request("ui.text", json!({"text": text}), T);
    let r = h.request("ui.key", json!({"key": "Enter"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
}

fn click_name(h: &mut Headless, button: egui::PointerButton, count: usize) {
    let r = widget(h, "colorSwapHeader:0");
    let at = egui::pos2(r.left() + 40.0, r.center().y);
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for _ in 0..count {
        for pressed in [true, false] {
            h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        }
    }
    h.settle(T);
}

#[test]
fn a_double_click_on_the_name_renames_the_entry_without_folding_it() {
    let mut h = app();
    let folded = h.app.ui.section_folded("colorSwap:0");
    click_name(&mut h, egui::PointerButton::Primary, 2);
    assert!(h.app.widgets.iter().any(|(w, _)| w == "field:colorSwapName:0"), "the name is a field");
    assert_eq!(h.app.ui.section_folded("colorSwap:0"), folded, "folded or open as it was");
    type_and_return(&mut h, "Shirt");
    assert_eq!(name(&h), "Shirt");
}

#[test]
fn rename_in_the_right_click_menu_renames_the_entry() {
    let mut h = app();
    click_name(&mut h, egui::PointerButton::Secondary, 1);
    let r = h.request("ui.clickWidget", json!({"id": "menu:colorSwapRename:0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    type_and_return(&mut h, "Car");
    assert_eq!(name(&h), "Car");
}

#[test]
fn a_single_click_on_the_name_still_folds_the_entry() {
    let mut h = app();
    let folded = h.app.ui.section_folded("colorSwap:0");
    click_name(&mut h, egui::PointerButton::Primary, 1);
    for _ in 0..40 {
        h.step();
    }
    assert_ne!(h.app.ui.section_folded("colorSwap:0"), folded, "folded once the double-click delay is over");
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "field:colorSwapName:0"), "no rename");
}
