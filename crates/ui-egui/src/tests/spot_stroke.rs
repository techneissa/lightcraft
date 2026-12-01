//! Headless tests of the Remove tool's brush stroke (issue #2359): points are recorded at a spacing, not one per
//! frame, and a stroke can be grabbed anywhere along it.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn remove_tool() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    for (req, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.remove"}))] {
        let r = h.request(req, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    // spots show and can be grabbed whatever the pointer does
    let r = h.request("engine.execute", json!({"command": "view.toolOverlay", "params": {"mode": "always"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.remove_size = 0.04;
    h
}

fn pointer(h: &mut Headless, kind: &str, x: f64, y: f64) {
    let r = h.request("ui.pointer", json!({"events": [{"kind": kind, "x": x, "y": y}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// The active photo's spots, once a new spot's source search has landed (fork: it runs on a worker, `fork/remove-lag.md`).
fn spots(h: &mut Headless) -> Vec<lightcraft_develop::Spot> {
    assert!(h.settle_spot_sources(), "a spot's source search never answered");
    h.app.session.develop_of(h.app.session.active().expect("active photo")).unwrap_or_default().spots.clone()
}

#[test]
fn a_brushed_stroke_stores_points_at_a_spacing_and_ignores_a_held_pointer() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.3, 0.5);
    // 40 frames of 0.002 of the photo's width each: about 1.4 px at this size, a point every r/4 = 8 px
    for i in 1..=40 {
        pointer(&mut h, "drag", 0.3 + 0.002 * f64::from(i), 0.5);
    }
    // held still for a while: no point per frame
    for _ in 0..15 {
        pointer(&mut h, "drag", 0.38, 0.5);
    }
    pointer(&mut h, "up", 0.38, 0.5);
    let s = spots(&mut h);
    assert_eq!(s.len(), 1, "one spot");
    let p = &s[0].points;
    assert!((3..=12).contains(&p.len()), "a stroke of ~64 px with a point every ~8 px is a handful of points, got {}", p.len());
    assert!((p[0].x - 0.3).abs() < 0.02, "starts where the button went down: {:?}", p[0]);
    let end = p[p.len() - 1];
    assert!((end.x - 0.38).abs() < 0.003 && (end.y - 0.5).abs() < 0.003, "reaches where the pointer was released: {end:?}");
}

#[test]
fn a_click_is_still_a_single_point_spot() {
    let mut h = remove_tool();
    pointer(&mut h, "down", 0.6, 0.4);
    pointer(&mut h, "up", 0.6, 0.4);
    let s = spots(&mut h);
    assert_eq!((s.len(), s[0].points.len()), (1, 1));
}

#[test]
fn a_stroke_is_grabbed_anywhere_along_it() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5], [0.34, 0.5], [0.38, 0.5], [0.42, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&mut h)[0].points.len(), 4);
    // the third point is 0.08 of the width (about 60 px) from the pin: grabbing there moves the spot, adds none
    pointer(&mut h, "move", 0.38, 0.5);
    pointer(&mut h, "down", 0.38, 0.5);
    pointer(&mut h, "drag", 0.38, 0.55);
    pointer(&mut h, "drag", 0.38, 0.6);
    pointer(&mut h, "up", 0.38, 0.6);
    let s = spots(&mut h);
    assert_eq!(s.len(), 1, "grabbed the stroke instead of painting a new spot");
    assert!((s[0].points[0].y - 0.6).abs() < 0.03 && (s[0].points[0].x - 0.3).abs() < 0.01, "{:?}", s[0].points);
    assert_eq!(s[0].points.len(), 4);
}

fn wheel(h: &mut Headless, dy: f32, modifiers: egui::Modifiers) {
    h.events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, dy),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers,
    });
    h.step();
}

#[test]
fn option_wheel_over_the_photo_sizes_and_feathers_the_brush_instead_of_zooming() {
    let mut h = remove_tool();
    let c = h.app.image_rect.expect("photo drawn").center();
    h.request("ui.move", json!({"x": c.x, "y": c.y}), T);
    h.step();
    let (zoom, size, feather) = (h.app.ui.zoom, h.app.ui.remove_size, h.app.ui.remove_feather);
    wheel(&mut h, 2.0, egui::Modifiers::ALT);
    for _ in 0..30 {
        h.step();
    }
    assert!((h.app.ui.remove_size / size - 1.21).abs() < 0.01, "two notches up: ×1.1², got {} from {size}", h.app.ui.remove_size);
    assert_eq!(h.app.ui.zoom, zoom, "⌥+wheel doesn't zoom while the Remove tool is open");
    wheel(&mut h, -1.0, egui::Modifiers::ALT | egui::Modifiers::SHIFT);
    assert_eq!(h.app.ui.remove_feather, feather - 5.0, "⌥⇧+wheel feathers");
}

#[test]
fn option_scroll_of_a_smooth_scrolling_mouse_sizes_the_brush_too() {
    // macOS reports a Magic Mouse, a smooth-scrolling wheel and a trackpad in points, not lines
    let mut h = remove_tool();
    let c = h.app.image_rect.expect("photo drawn").center();
    h.request("ui.move", json!({"x": c.x, "y": c.y}), T);
    h.step();
    let (zoom, pan, size, feather) = (h.app.ui.zoom, h.app.ui.pan, h.app.ui.remove_size, h.app.ui.remove_feather);
    let line = h.view.ctx.options(|o| o.input_options.line_scroll_speed);
    for (y, modifiers) in [(line, egui::Modifiers::ALT), (line, egui::Modifiers::ALT), (-line, egui::Modifiers::ALT | egui::Modifiers::SHIFT)] {
        h.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, y),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers,
        });
        h.step();
    }
    for _ in 0..30 {
        h.step();
    }
    assert!((h.app.ui.remove_size / size - 1.21).abs() < 0.01, "two lines' worth of points: ×1.1², got {} from {size}", h.app.ui.remove_size);
    assert_eq!(h.app.ui.remove_feather, feather - 5.0, "⌥⇧+scroll feathers");
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), (zoom, pan), "nor does it zoom or pan");
}

/// A scroll with the Remove tool open does what it does with no brush: a plain two-finger scroll pans the
/// zoomed photo and leaves the brush alone, ⌘+scroll zooms it. Only ⌥+scroll sizes the brush, and then
/// the view stays put.
#[test]
fn plain_scroll_pans_and_only_option_scroll_sizes_the_brush() {
    let mut h = remove_tool();
    let r = h.request("engine.execute", json!({"command": "view.zoom100"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    let c = h.app.image_rect.expect("photo drawn").center();
    h.request("ui.move", json!({"x": c.x, "y": c.y}), T);
    h.step();
    let scroll = |h: &mut Headless, modifiers: egui::Modifiers| {
        h.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -120.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers,
        });
        for _ in 0..20 {
            h.step();
        }
    };
    let (zoom, pan, size) = (h.app.ui.zoom, h.app.ui.pan, h.app.ui.remove_size);
    scroll(&mut h, egui::Modifiers::NONE);
    assert_ne!(h.app.ui.pan, pan, "a plain scroll pans the photo");
    assert_eq!(h.app.ui.remove_size, size, "and leaves the brush size alone");
    scroll(&mut h, egui::Modifiers::COMMAND);
    assert_ne!(h.app.ui.zoom, zoom, "⌘+scroll zooms the photo");
    assert_eq!(h.app.ui.remove_size, size, "and leaves the brush size alone");
    let (zoom, pan) = (h.app.ui.zoom, h.app.ui.pan);
    scroll(&mut h, egui::Modifiers::ALT);
    assert!(h.app.ui.remove_size < size, "⌥+scroll down makes the brush smaller, got {} from {size}", h.app.ui.remove_size);
    assert_eq!((h.app.ui.zoom, h.app.ui.pan), (zoom, pan), "and the view stays put");
}

#[test]
fn option_wheel_sizes_the_spot_under_the_pointer_and_elsewhere_the_next_stroke() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "feather": 40.0, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    // away from the spot just added (still selected): the brush changes, the spot doesn't
    pointer(&mut h, "move", 0.7, 0.5);
    let brush = h.app.ui.remove_size;
    wheel(&mut h, 1.0, egui::Modifiers::ALT);
    assert!((h.app.ui.remove_size / brush - 1.1).abs() < 0.01, "the next stroke's brush grows");
    assert_eq!(spots(&mut h)[0].size, 0.04, "the selected spot keeps its size");
    assert_eq!(h.app.session.active_spot, None, "and is let go, so the brush no longer shows its settings");
    h.step();
    assert!((h.app.ui.remove_size / brush - 1.1).abs() < 0.01, "the brush keeps its new size");
    // over the spot: that spot changes (and is selected again)
    pointer(&mut h, "move", 0.3, 0.5);
    wheel(&mut h, 1.0, egui::Modifiers::ALT);
    wheel(&mut h, -1.0, egui::Modifiers::ALT | egui::Modifiers::SHIFT);
    let s = spots(&mut h);
    assert!((s[0].size / 0.04 - 1.1).abs() < 0.01, "the spot under the pointer grows, got {}", s[0].size);
    assert_eq!(s[0].feather, 35.0, "and ⌥⇧+wheel feathers it");
    assert_eq!(h.app.session.active_spot, Some(0));
}

#[test]
fn notches_on_consecutive_frames_all_count_and_undo_as_one_step() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "feather": 40.0, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.3, 0.5);
    // a spun wheel: a notch on each of four frames
    for _ in 0..4 {
        wheel(&mut h, 1.0, egui::Modifiers::ALT);
    }
    let grown = spots(&mut h)[0].size;
    assert!((grown / 0.04 - 1.1f64.powi(4)).abs() < 0.01, "four notches: ×1.1⁴, got {grown}");
    // the gesture ends off the spot; one undo takes back all of it
    pointer(&mut h, "move", 0.7, 0.5);
    assert!(h.app.session.interaction.is_none(), "the wheel gesture is committed");
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&mut h)[0].size, 0.04, "one undo step for the whole gesture");
}

#[test]
fn leaving_the_loupe_ends_a_wheel_gesture() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.3, 0.5);
    wheel(&mut h, 1.0, egui::Modifiers::ALT);
    assert!(h.app.session.interaction.is_some(), "the wheel gesture is open");
    // straight to the grid, where the loupe (and its wheel handling) no longer draws
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.session.interaction.is_none(), "the wheel gesture is committed, so no later edit joins it");
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&mut h)[0].size, 0.04, "and is one undo step");
}

#[test]
fn the_wheel_sizes_the_spot_the_pointer_has_just_moved_onto() {
    let mut h = remove_tool();
    for x in [0.3, 0.7] {
        let r = h.request(
            "engine.execute",
            json!({"command": "spot.add", "params": {"mode": "heal", "points": [[x, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
            T,
        );
        assert_eq!(r["ok"], true, "{r}");
    }
    pointer(&mut h, "move", 0.3, 0.5);
    // in one frame the pointer moves onto the other spot and the wheel turns
    let img = h.app.image_rect.expect("photo drawn");
    let to = egui::pos2(img.min.x + 0.7 * img.width(), img.min.y + 0.5 * img.height());
    h.events.push(egui::Event::PointerMoved(to));
    wheel(&mut h, 1.0, egui::Modifiers::ALT);
    let s = spots(&mut h);
    assert_eq!(s[0].size, 0.04, "the spot the pointer left keeps its size");
    assert!((s[1].size / 0.04 - 1.1).abs() < 0.01, "the spot under the pointer grows, got {}", s[1].size);
}

#[test]
fn a_spot_the_wheel_has_grown_is_grabbed_out_to_its_new_edge() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.5, 0.5]], "size": 0.02, "feather": 0.0, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.5, 0.5);
    // grow it to twice its size, then, in the next frame, move to where only the grown spot reaches and turn on
    for _ in 0..8 {
        wheel(&mut h, 1.0, egui::Modifiers::ALT);
    }
    let grown = spots(&mut h)[0].size;
    assert!(grown > 0.04, "{grown}");
    let img = h.app.image_rect.expect("photo drawn");
    let long = img.width().max(img.height());
    // between the outline drawn before the last notch and the grown one (3 pt outside the radius, no feather)
    let between = (grown / 1.1 + grown) as f32 / 2.0 * long + 3.0;
    let to = egui::pos2(img.center().x + between, img.center().y);
    h.events.push(egui::Event::PointerMoved(to));
    wheel(&mut h, 1.0, egui::Modifiers::ALT);
    assert!((spots(&mut h)[0].size / grown - 1.1).abs() < 0.01, "the grown spot is still under the pointer: {}", spots(&mut h)[0].size);
    assert_eq!(h.app.session.active_spot, Some(0), "and stays selected (the brush isn't resized instead)");
}

/// A spot just painted stays selected and the panel shows its settings: a ⌃⌥-drag still sizes the brush for the next
/// stroke, as the wheel away from the spot does, and leaves the spot as it is.
#[test]
fn a_ctrl_alt_drag_sizes_the_brush_while_a_spot_is_selected() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.7, 0.5);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.7, "y": 0.5}, {"kind": "drag", "x": 0.75, "y": 0.5}, {"kind": "drag", "x": 0.8, "y": 0.5}, {"kind": "up", "x": 0.8, "y": 0.5}],
               "ctrl": true, "alt": true}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.remove_size > 0.05, "dragging right grows the brush: {}", h.app.ui.remove_size);
    let s = spots(&mut h);
    assert_eq!((s.len(), s[0].size), (1, 0.04), "the selected spot keeps its size, and nothing is painted");
}

/// The digit keys and the right-click brush panel set the brush for the next stroke while a spot is selected: the spot
/// is let go (the side panel would otherwise copy its settings back over them) and keeps its settings.
#[test]
fn digits_and_the_brush_panel_set_the_brush_while_a_spot_is_selected() {
    let mut h = remove_tool();
    let r = h.request(
        "engine.execute",
        json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.3, 0.5]], "size": 0.04, "feather": 50.0, "source": [0.0, 0.2]}}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, "move", 0.7, 0.5);
    let r = h.request("ui.key", json!({"key": "3"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.ui.remove_opacity, 30.0, "the digit sets the brush's opacity");
    let s = spots(&mut h);
    assert_eq!((s[0].opacity, s[0].feather), (100.0, 50.0), "the spot keeps its settings");

    let r = h.request("engine.execute", json!({"command": "spot.select", "params": {"index": 0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let img = h.app.image_rect.expect("photo drawn");
    let at = egui::pos2(img.left() + 0.6 * img.width(), img.top() + 0.3 * img.height());
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    // the panel's Feather label, beside the pointer (the side panel's is far right); its slider runs from the panel's left edge
    let label = h
        .view
        .painted_shapes()
        .into_iter()
        .find_map(|s| match s {
            egui::epaint::Shape::Text(t) if t.galley.text() == "Feather" && (at.x..at.x + 300.0).contains(&t.pos.x) => Some(t.visual_bounding_rect()),
            _ => None,
        })
        .expect("the brush panel is open");
    let r = h.request("ui.click", json!({"x": at.x + 20.0, "y": label.center().y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.remove_feather < 45.0, "a click near the slider's low end lowers the brush's feather: {}", h.app.ui.remove_feather);
    let s = spots(&mut h);
    assert_eq!((s.len(), s[0].feather), (1, 50.0), "the spot keeps its feather, and nothing is painted");
}
