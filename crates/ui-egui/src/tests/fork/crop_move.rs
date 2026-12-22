//! Moving, resizing and drawing a crop with the pointer, as a mouse or a trackpad sends it (#578).

use std::time::Duration;

use egui::{Event, Modifiers, PointerButton, Pos2, Vec2, vec2};
use serde_json::json;

use crate::headless::{HANG, Headless};
use crate::tests_fixtures::SyntheticLibrary;

const T: Duration = Duration::from_secs(20);
const LEFT: PointerButton = PointerButton::Primary;
const RIGHT: PointerButton = PointerButton::Secondary;
const NONE: Modifiers = Modifiers::NONE;
/// "Dragging moves": Frame and Photo.
const STYLES: [&str; 2] = ["photoshop", "lightroom"];

/// The Crop tool on a photo whose colours say where on it a pixel is, with a pointer.
struct Tool {
    h: Headless,
    at: Pos2,
    _lib: SyntheticLibrary,
}

impl Tool {
    fn new(tag: &str, style: &str) -> Tool {
        let lib = SyntheticLibrary::with_place_colours(tag, [1200, 800]);
        let mut h = Headless::new(lib.app(), [1300.0, 900.0], 1.0);
        // (its lines would be read as the photo's colours)
        h.app.ui.crop_overlay = crate::state::CropOverlay::None;
        let set = json!({"view": "detail", "right": "crop", "filmstrip": false, "settings": {"cropInteractionStyle": style}});
        let r = h.request("ui.set", set, T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.settle(HANG));
        Tool { h, at: Pos2::ZERO, _lib: lib }
    }

    /// The tool on a photo with a free crop in its upper left part.
    fn with_crop(tag: &str, style: &str) -> Tool {
        let mut t = Tool::new(tag, style);
        t.exec("crop.aspect", json!({"aspect": "free"}));
        t.exec("crop.set", json!({"rect": [0.2, 0.2, 0.6, 0.6]}));
        t
    }

    fn exec(&mut self, command: &str, params: serde_json::Value) {
        let r = self.h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        assert!(self.h.settle(HANG));
    }

    fn send(&mut self, e: Event) {
        self.h.app.synthetic.push(e);
        while !self.h.app.synthetic.is_empty() {
            self.h.step();
        }
    }

    fn button(&mut self, button: PointerButton, pressed: bool, modifiers: Modifiers) {
        self.send(Event::PointerButton { pos: self.at, button, pressed, modifiers });
    }

    fn to(&mut self, p: Pos2) {
        self.at = p;
        self.send(Event::PointerMoved(p));
    }

    /// Two fingers moving on the trackpad.
    fn scroll(&mut self) {
        let (unit, phase, source) = (egui::MouseWheelUnit::Point, egui::TouchPhase::Move, egui::MouseWheelSource::Unknown);
        self.send(Event::MouseWheel { unit, delta: vec2(6.0, 30.0), phase, source, modifiers: NONE });
    }

    /// Press at `from`, move by `step` `n` times and let go.
    fn drag(&mut self, from: Pos2, step: Vec2, n: usize, button: PointerButton, modifiers: Modifiers) {
        self.to(from);
        self.button(button, true, modifiers);
        for k in 1..=n {
            self.to(from + step * k as f32);
        }
        self.button(button, false, modifiers);
        assert!(self.h.settle(HANG));
    }

    fn crop(&self) -> lightcraft_geom::CropGeometry {
        let id = self.h.app.session.active().expect("a photo");
        self.h.app.session.develop_of(id).expect("settings").crop.geometry
    }

    /// Where handle `i` is drawn (0 to 3: the corners, clockwise from the crop's own top left).
    fn handle(&self, i: usize) -> Pos2 {
        let name = format!("cropHandle:{i}");
        self.h.app.widgets.iter().rev().find(|(w, _)| *w == name).map(|(_, r)| r.center()).expect("the crop frame is on the photo")
    }

    /// The place on screen `across` and `down` the crop frame (0 to 1 inside it).
    fn on_frame(&self, across: f32, down: f32) -> Pos2 {
        self.handle(0) + (self.handle(1) - self.handle(0)) * across + (self.handle(3) - self.handle(0)) * down
    }

    /// How far the pointer is across and down the crop frame, the reverse of [`Tool::on_frame`].
    fn in_frame(&self) -> Vec2 {
        let p = self.at - self.handle(0);
        let part = |side: Vec2| p.dot(side) / side.length_sq();
        vec2(part(self.handle(1) - self.handle(0)), part(self.handle(3) - self.handle(0)))
    }

    /// The photo's own place under the pointer, read from its colour.
    fn photo_under_pointer(&self) -> [u8; 2] {
        let picture = self.h.view.paint(&Default::default());
        let c = picture.pixels[self.at.y as usize * picture.size[0] + self.at.x as usize];
        [c.r(), c.g()]
    }
}

/// A crop made by a corner and then moved three times: at every step, and after the release, Frame keeps the place of the
/// frame that was grabbed under the pointer and Photo keeps the photo's. It holds on a level, turned, flipped and zoomed
/// photo, with the ratio locked and free, and while a trackpad adds a scroll, a pinch and a right tap, or the photo is
/// laid out and rendered again, in the middle of the drag.
#[test]
fn a_crop_follows_the_pointer_through_a_whole_drag() {
    for style in STYLES {
        for case in ["locked", "free", "turned", "flipped", "zoomed"] {
            let mut t = Tool::new(&format!("crop-move-{style}"), style);
            match case {
                "free" => t.exec("crop.aspect", json!({"aspect": "free"})),
                "turned" => t.exec("crop.straighten", json!({"angle": 8.0})),
                "flipped" => t.exec("photo.flipHorizontal", json!({})),
                "zoomed" => t.exec("view.zoomIn", json!({})),
                _ => {}
            }
            for corner in [0, 2] {
                let from = t.handle(corner);
                let inward = (t.on_frame(0.5, 0.5) - from) * 0.09;
                t.drag(from, inward, 5, LEFT, NONE);
            }
            for (round, way) in [vec2(-9.0, -6.0), vec2(11.0, 7.0), vec2(-8.0, 5.0)].into_iter().enumerate() {
                let what = format!("{style}, {case}, move {round}");
                t.to(t.on_frame(0.55, 0.45));
                t.h.step();
                let (from, before) = (t.at, t.crop().rect);
                let (frame, photo) = (t.in_frame(), t.photo_under_pointer());
                t.button(LEFT, true, NONE);
                for k in 1..=7 {
                    t.to(from + way * k as f32);
                    match (round, k) {
                        (0, 3) => t.scroll(),
                        (0, 5) => t.send(Event::Zoom(1.2)),
                        (1, 4) => {
                            t.button(RIGHT, true, NONE);
                            t.button(RIGHT, false, NONE);
                        }
                        (2, 4) => {
                            t.h.app.ui.right_width += 40.0;
                            t.h.step();
                        }
                        _ => {}
                    }
                    if k == 7 {
                        t.button(LEFT, false, NONE);
                        assert!(t.h.settle(HANG));
                    }
                    t.h.step();
                    if style == "photoshop" {
                        assert!((t.in_frame() - frame).length() < 0.01, "{what}, step {k}: {frame:?} was grabbed, {:?} is there", t.in_frame());
                    } else {
                        let now = t.photo_under_pointer();
                        assert!((0..2).all(|i| now[i].abs_diff(photo[i]) < 4), "{what}, step {k}: {photo:?} was grabbed, {now:?} is there");
                    }
                }
                let after = t.crop().rect;
                assert!((after.x0 - before.x0).abs() + (after.y0 - before.y0).abs() > 0.05, "{what}: the crop moved: {before:?}, {after:?}");
                assert!((after.width() - before.width()).abs() < 1e-6, "{what}: and kept its size");
                assert!(t.h.app.session.interaction.is_none(), "{what}: the drag is over");
            }
        }
    }
}

/// A right click, a right drag and a ⌃-drag, wherever on the crop or the photo they are, leave the crop alone and start
/// nothing; a plain drag right after moves the crop.
#[test]
fn only_the_primary_button_drags_the_crop() {
    let control = Modifiers { ctrl: true, ..NONE };
    for style in STYLES {
        let mut t = Tool::with_crop("crop-buttons", style);
        let crop = t.crop();
        for (across, down) in [(0.5, 0.5), (1.0, 1.0), (1.04, 0.5), (1.3, 0.8)] {
            for (button, modifiers, steps) in [(RIGHT, NONE, 0), (RIGHT, NONE, 5), (LEFT, control, 5)] {
                let what = format!("{style}, {button:?} at {across}, {down}, {steps} steps");
                t.drag(t.on_frame(across, down), vec2(14.0, 9.0), steps, button, modifiers);
                assert_eq!(t.crop(), crop, "{what}: the crop is as it was");
                assert!(t.h.app.gesture.is_none() && t.h.app.ui.tool.is_empty(), "{what}: nothing was started");
                t.drag(t.on_frame(0.5, 0.5), vec2(-9.0, -6.0), 5, LEFT, NONE);
                assert_ne!(t.crop().rect, crop.rect, "{what}: a plain drag then moves it");
                t.exec("crop.set", json!({"rect": [0.2, 0.2, 0.6, 0.6]}));
            }
        }
    }
}

/// The level line (⌘ held, or Straighten Tool) is drawn with the primary button and is over with its press: let go, it
/// turns the photo, also when a scroll comes with the release; Escape or letting go of ⌘ drops it. Then the crop frame is
/// back and moves again.
#[test]
fn a_level_line_never_outlives_its_press() {
    let command = Modifiers { command: true, mac_cmd: true, ..NONE };
    for (armed, end, turns) in
        [(false, "release", true), (true, "release", true), (false, "escape", false), (true, "escape", false), (false, "key", false)]
    {
        let what = format!("Straighten Tool {armed}, {end}");
        let mut t = Tool::with_crop("crop-line", "photoshop");
        if armed {
            t.h.app.ui.tool = "straighten".into();
        }
        let modifiers = if armed { NONE } else { command };
        let from = t.on_frame(0.3, 0.5);
        t.drag(from, vec2(20.0, 4.0), 4, RIGHT, modifiers);
        assert_eq!(t.crop().angle, 0.0, "{what}: the right button draws no line");
        t.to(from);
        t.button(LEFT, true, modifiers);
        for k in 1..=4 {
            t.to(from + vec2(20.0, 4.0) * k as f32);
        }
        match end {
            "escape" => t.send(Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers }),
            "key" => {
                t.h.app.synthetic_mods = NONE;
                t.send(Event::ModifiersChanged(NONE));
            }
            _ => t.scroll(),
        }
        t.button(LEFT, false, if end == "key" { NONE } else { modifiers });
        assert!(t.h.settle(HANG));
        assert_eq!(t.crop().angle != 0.0, turns, "{what}: the angle is {}", t.crop().angle);
        assert!(t.h.app.gesture.is_none() && t.h.app.ui.tool.is_empty(), "{what}: the line is gone");
        let before = t.crop().rect;
        t.drag(t.on_frame(0.5, 0.5), vec2(9.0, 6.0), 5, LEFT, NONE);
        assert_ne!(t.crop().rect, before, "{what}: the crop moves again");
    }
}

/// No drag leaves a line for a crop: one that draws a new box (Photo, on the dimmed photo) changes nothing while it is
/// thin or short, or where the photo's edge has room for a thin one only, and a handle stops while there is still a box,
/// with a free and a locked ratio.
#[test]
fn no_drag_leaves_a_line_for_a_crop() {
    let mut t = Tool::with_crop("crop-line-box", "lightroom");
    let crop = t.crop();
    for (across, step) in [(1.3, vec2(30.0, 0.5)), (1.3, vec2(0.5, 20.0)), (1.3, vec2(2.0, 2.0)), (1.985, vec2(1.0, 25.0))] {
        t.drag(t.on_frame(across, 0.8), step, 5, LEFT, NONE);
        assert_eq!(t.crop(), crop, "a drag from {across} by {step:?} at a time");
    }
    t.drag(t.on_frame(1.3, 0.8), vec2(20.0, 15.0), 5, LEFT, NONE);
    assert!(t.crop().rect.x0 > crop.rect.x1, "a real box is drawn: {:?}", t.crop().rect);
    for style in STYLES {
        for aspect in ["free", "16x9"] {
            for handle in 0..8 {
                let mut t = Tool::with_crop("crop-line-handle", style);
                t.exec("crop.aspect", json!({"aspect": aspect}));
                t.exec("crop.set", json!({"rect": [0.2, 0.2, 0.6, 0.2 + 0.4 * 1.5 * 9.0 / 16.0]}));
                let from = t.handle(handle);
                t.drag(from, (t.on_frame(0.5, 0.5) - from) * 0.5, 7, LEFT, NONE);
                let (across, down) = (t.handle(0).distance(t.handle(1)), t.handle(0).distance(t.handle(3)));
                assert!(across.min(down) > 19.0, "{style}, {aspect}, handle {handle}: a box of {across} by {down}");
            }
        }
    }
}

/// Frame is what a drag moves unless Photo was chosen: with nothing saved, and with a value this version doesn't know.
#[test]
fn dragging_moves_the_frame_by_default() {
    for saved in [json!({}), json!({"cropInteractionStyle": "frame"}), json!({"cropInteractionStyle": ""})] {
        let ui = serde_json::from_value::<crate::UiState>(json!({ "settings": saved })).expect("settings").sanitized();
        assert!(!ui.settings.crop_lightroom(), "{saved}");
    }
}
