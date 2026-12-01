//! The floating Masks list (fork issue #489): picking a mask in it selects that mask, and it steps aside while a
//! slider is dragged and comes back on release.

use std::time::Duration;

use egui::{Event, Modifiers, PointerButton};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn press(h: &mut Headless, at: egui::Pos2, pressed: bool) {
    h.app.synthetic.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
}

#[test]
fn the_floating_list_picks_masks_and_steps_aside_while_a_slider_is_dragged() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "masks.detach", json!({"on": true}));
    h.settle(SETTLE);
    assert!(h.app.ui.mask_list_detached);
    let card = widget(&h, "maskFloat:card").expect("the floating list is over the photo");
    let panel = widget(&h, "panel:right_panel").expect("the right panel");
    assert!(card.right() < panel.left(), "it floats over the photo, not in the panel");

    // a click on the first mask's row picks it (the second, just added, was picked)
    let id = h.app.session.active().expect("a photo");
    let first = h.app.session.develop_of(id).expect("its settings").masks[0].id;
    assert_ne!(h.app.session.active_mask, Some(first));
    let r = h.request("ui.clickWidget", json!({"id": format!("maskFloat:mask:{first}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.active_mask, Some(first));

    // a slider of the Masking panel, dragged: the list steps aside, and is back on release
    let track = (0..8)
        .find_map(|_| {
            let t = widget(&h, "slider:exposure").filter(|t| panel.contains_rect(*t));
            if t.is_none() {
                h.request("ui.move", json!({"x": panel.center().x, "y": panel.center().y}), T);
                h.request("ui.scroll", json!({"dy": -160.0}), T);
                h.settle(SETTLE);
            }
            t
        })
        .expect("the Exposure slider on screen");
    let from = track.center();
    h.app.synthetic.push(Event::PointerMoved(from));
    press(&mut h, from, true);
    for i in 1..=4 {
        h.app.synthetic.push(Event::PointerMoved(from + egui::vec2(track.width() * 0.04 * i as f32, 0.0)));
    }
    for _ in 0..10 {
        h.step();
    }
    assert!(widget(&h, "maskFloat:card").is_none(), "hidden while the slider is dragged");
    press(&mut h, from + egui::vec2(track.width() * 0.16, 0.0), false);
    h.settle(SETTLE);
    h.step();
    assert!(widget(&h, "maskFloat:card").is_some(), "back after the release");
}
