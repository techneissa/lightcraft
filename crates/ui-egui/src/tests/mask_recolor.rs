//! Headless tests of the Masking panel's Recolor row (issue #83): the eyedropper picks the colour from the photo.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn adjust(h: &Headless) -> lightcraft_develop::LocalAdjustments {
    let id = h.app.session.active().expect("active photo");
    let mid = h.app.session.active_mask.expect("a selected mask");
    h.app.session.develop_of(id).unwrap_or_default().masks.iter().find(|m| m.id == mid).map(|m| m.adjust).unwrap_or_default()
}

/// The eyedropper button arms the picker; a click on the photo sets the Recolor colour (and turns it on) from that
/// point, and disarms it.
#[test]
fn the_eyedropper_picks_the_recolor_colour_from_the_photo() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 2400.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "panel.masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "mask.add", "params": {"kind": "radial"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(adjust(&h).recolor, 0.0);
    let r = h.request("ui.clickWidget", json!({"id": "icon:recolorPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, crate::panels::mask_recolor::PICK_TOOL);
    let img = h.app.image_rect.expect("the photo on screen");
    let pos = img.center();
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.settle(SETTLE);
    let a = adjust(&h);
    assert_eq!(a.recolor, 100.0, "picking turns Recolor on");
    assert!(a.recolor_r + a.recolor_g + a.recolor_b > 0.0, "a colour from the photo: {a:?}");
    assert_eq!(h.app.ui.tool, "", "one pick disarms it");
}

/// The Colour to Replace eyedropper sets the mask's Colour to Replace (not its new colour); Automatic clears it.
#[test]
fn the_colour_to_replace_eyedropper_sets_the_source_colour() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 2400.0], 1.0);
    h.request("ui.set", json!({"view": "detail"}), T);
    h.request("engine.execute", json!({"command": "panel.masking"}), T);
    h.request("engine.execute", json!({"command": "mask.add", "params": {"kind": "radial"}}), T);
    h.request("engine.execute", json!({"command": "mask.recolor", "params": {"color": "#7a3fb0"}}), T);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "icon:recolorFromPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let pos = h.app.image_rect.expect("the photo on screen").center();
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.settle(SETTLE);
    let a = adjust(&h);
    assert!(lightcraft_pipeline::recolor::source_rgb(&a).is_some(), "a Colour to Replace: {a:?}");
    assert!((a.recolor_r - 0x7a as f64 / 255.0).abs() < 1e-9, "the new colour stays");
    assert_eq!(h.app.ui.tool, "");
    let r = h.request("ui.clickWidget", json!({"id": "button:recolorFromAuto"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(lightcraft_pipeline::recolor::source_rgb(&adjust(&h)).is_none(), "Automatic clears it");
}

/// Issue #465: zoomed to 200 %, the magnifier reads the zoom window drawn over the photo, not the whole-frame render
/// under it: the outlined cell is the photo's own pixel under the pointer.
#[test]
fn zoomed_in_the_magnifier_reads_the_zoom_window() {
    let fixture = crate::tests_render_fixtures::RenderFixture::new("eyedropper-zoom", 1);
    let app = LightcraftApp::new(fixture.session(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.request("ui.set", json!({"view": "detail"}), T);
    h.request("engine.execute", json!({"command": "panel.masking"}), T);
    h.request("engine.execute", json!({"command": "mask.add", "params": {"kind": "radial"}}), T);
    let r = h.request("engine.execute", json!({"command": "view.navigate", "params": {"zoom": {"percent": 200}, "pan": [0.5, 0.5]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.tool = crate::panels::mask_recolor::PICK_TOOL.into();
    assert!(h.settle(SETTLE), "the zoomed view settles");
    let window = h.app.region_view.expect("a zoom window at 200 %");
    let img = h.app.image_rect.expect("the photo on screen");
    // a little off the middle of the view, away from it by no whole number of photo pixels
    let pos = img.center() + egui::vec2(31.5, 17.5);
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    assert!(h.settle(SETTLE), "the pointer is on the photo");
    let picked = h.app.eyedropper.as_ref().expect("the magnifier").patch.pixel;
    let img = h.app.image_rect.expect("the photo on screen");
    let want = [(pos.x - img.left()) / img.width() * window.full.0 as f32, (pos.y - img.top()) / img.height() * window.full.1 as f32];
    for (got, want) in picked.iter().zip(want) {
        assert!((*got as f32 - want.floor()).abs() <= 1.0, "pixel {picked:?}, the pointer is on {want:?}");
    }
}
