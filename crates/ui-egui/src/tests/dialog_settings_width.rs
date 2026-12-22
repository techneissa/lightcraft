//! Issue #577: the Settings window keeps its width while its search field is used; long lines of what was found wrap.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn width(h: &Headless) -> f32 {
    h.app.widgets.iter().find(|(id, _)| id == "dialog:window").expect("the Settings window").1.width()
}

fn search(h: &mut Headless, text: &str) {
    for (method, params) in [
        ("ui.clickWidget", json!({"id": "field:settingsFilter"})),
        ("ui.key", json!({"key": "A", "cmd": true})),
        ("ui.key", json!({"key": "Backspace"})),
        ("ui.text", json!({"text": text})),
    ] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{method}: {r}");
    }
    h.settle(T);
}

#[test]
fn searching_keeps_the_settings_window_as_wide_as_it_was() {
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default()), [1600.0, 1000.0], 1.0);
    h.settle(T);
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "general"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    let before = width(&h);
    // (many results with long explanations, one word of a long one, none, and the search emptied)
    for text in ["e", "the", "sidecar", "zzzz", ""] {
        search(&mut h, text);
        assert!((width(&h) - before).abs() < 1.0, "“{text}”: {} wide, was {before}", width(&h));
        let room = h.app.widgets.iter().find(|(id, _)| id == "settings:pageRoom").expect("the page").1;
        for (id, r) in h.app.widgets.iter().filter(|(id, _)| id.starts_with("settingsFound:")) {
            assert!(r.right() <= room.right() + 1.0, "“{text}”: {id} fits the window");
        }
    }
}
