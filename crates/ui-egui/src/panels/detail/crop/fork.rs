//! The fork's part of the crop tool's pointer (`fork/merging.md`): which button drags, how long a drag lasts, and the
//! smallest box one may leave (#578).

use egui::Pos2;
use lightcraft_geom::Point;
use lightcraft_pipeline::geometry::Frame;

use super::CanvasMap;
use crate::LightcraftApp;
use crate::panels::detail::Gesture;

/// The least a side of a crop drawn or resized by hand measures on screen (points): below it the box is a line under
/// its own handles. Zoomed in, it is a smaller part of the photo.
const LEAST_SIDE: f32 = 20.0;

/// Whether a drag of the primary button starts on `resp` now: the one that moves, resizes or turns the crop and draws the
/// level line. A drag of another button does nothing here, and neither does a Mac's ⌃-drag (⌃-click is its right click).
pub(super) fn drag_starts(ui: &egui::Ui, resp: &egui::Response) -> bool {
    resp.drag_started() && ui.input(|i| i.pointer.primary_down() && !i.pointer.secondary_down() && (!i.modifiers.ctrl || i.modifiers.command))
}

/// Where the pointer has the crop drag that is under way, its release included. (egui ends a drag when any button goes
/// up, so a stray right click in the middle would drop the crop.)
pub(super) fn drag_at(ui: &egui::Ui, resp: &egui::Response) -> Option<Pos2> {
    ui.input(|i| if i.pointer.primary_down() || i.pointer.primary_released() { i.pointer.latest_pos() } else { None })
        .or_else(|| resp.interact_pointer_pos())
}

/// Whether the crop drag under way ends with this frame: the primary button is up, or Escape was pressed.
pub(super) fn drag_ends(app: &LightcraftApp, ui: &egui::Ui) -> bool {
    // (the offscreen frame of a headless screenshot has no pointer of its own)
    !app.drawing_offscreen && ui.input(|i| !i.pointer.primary_down() || i.key_pressed(egui::Key::Escape))
}

/// Whether the primary button is up and its release is an earlier frame's: a drag still there missed its end.
pub(super) fn release_missed(app: &LightcraftApp, ui: &egui::Ui) -> bool {
    !app.drawing_offscreen && ui.input(|i| !i.pointer.primary_down() && !i.pointer.primary_released())
}

/// Puts down a level line that is no longer being drawn, without turning the photo: Escape, letting go of the key it is
/// drawn with (`held`, before the button), or a release this tool never saw. Whether there was one.
pub(super) fn drop_line(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, held: bool) -> bool {
    if !matches!(app.gesture, Some(Gesture::StraightenLine { .. })) || app.drawing_offscreen {
        return false;
    }
    let key_up = held && ui.input(|i| i.pointer.primary_down() && !i.modifiers.command);
    // (egui ends a drag on Escape, with the button still down)
    let given_up = resp.drag_stopped() && ui.input(|i| i.pointer.primary_down());
    if !(key_up || given_up || release_missed(app, ui)) {
        return false;
    }
    app.gesture = None;
    if app.ui.tool == "straighten" {
        app.ui.tool.clear();
    }
    true
}

/// [`LEAST_SIDE`] as parts of the photo's width and height, for a box of `ratio` (width over height on screen) when that
/// is kept. Never more than a fifth of a photo drawn very small.
fn least_sides(map: &CanvasMap, ratio: Option<f64>) -> (f64, f64) {
    let part = |side: f32| f64::from((LEAST_SIDE / side.max(1.0)).min(0.2));
    let a = ratio.filter(|a| a.is_finite() && *a > 0.0).unwrap_or(1.0);
    (part(map.rect.width()) * a.max(1.0), part(map.rect.height()) * (1.0 / a).max(1.0))
}

/// Where a drag of `handle` (`crop.drag`'s numbering) from `grab` goes for a pointer at `to`: as far, but no further than
/// leaves the crop `start` its [`LEAST_SIDE`]. A crop that is smaller already only grows.
pub(super) fn keep_a_box(map: &CanvasMap, handle: u8, start: lightcraft_geom::Rect, (grab, to): (Point, Point), keeps_ratio: bool) -> Point {
    let on_screen = |r: lightcraft_geom::Rect| r.width() * f64::from(map.rect.width()) / (r.height() * f64::from(map.rect.height()));
    let (w, h) = least_sides(map, keeps_ratio.then(|| on_screen(start)));
    // how far each side may still move inward
    let (x, y) = ((start.width() - w).max(0.0), (start.height() - h).max(0.0));
    let (mut dx, mut dy) = (to.x - grab.x, to.y - grab.y);
    match handle {
        0 | 3 | 7 => dx = dx.min(x),
        1 | 2 | 5 => dx = dx.max(-x),
        _ => {}
    }
    match handle {
        0 | 1 | 4 => dy = dy.min(y),
        2 | 3 | 6 => dy = dy.max(-y),
        _ => {}
    }
    Point::new(grab.x + dx, grab.y + dy)
}

/// The far corner of a box drawn from `from` to a pointer at `to`, or `None` while there is no real box to draw: until
/// the drag is [`LEAST_SIDE`] long both ways (`drawn`: it was already), and where the photo's edge leaves room for a
/// thinner one only. `ratio` is the proportion in pixels it keeps.
pub(super) fn new_box(map: &CanvasMap, frame: &Frame, angle: f64, (from, to): (Point, Point), ratio: Option<f64>, drawn: bool) -> Option<Point> {
    let (w, h) = least_sides(map, None);
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    if !drawn && (dx.abs() < w || dy.abs() < h) {
        return None;
    }
    let at_least = |d: f64, least: f64| if d < 0.0 { d.min(-least) } else { d.max(least) };
    let to = Point::new(from.x + at_least(dx, w), from.y + at_least(dy, h));
    let r = lightcraft_geom::crop_box(from, to, angle, frame.ow, frame.oh, ratio)?.rect;
    (r.width() >= w * 0.99 && r.height() >= h * 0.99).then_some(to)
}

/// The photo's offset on screen for a pan of `norm` (parts of the photo) under the Photo frame.
pub(super) fn pan_on_screen(map: &CanvasMap, norm: [f64; 2]) -> egui::Vec2 {
    map.screen(Point::new(0.5 + norm[0], 0.5 + norm[1])) - map.screen(Point::new(0.5, 0.5))
}

/// Whether the crop is being dragged or a level line drawn.
pub(in crate::panels::detail) fn dragging(app: &LightcraftApp) -> bool {
    super::is_crop_gesture(&app.gesture) || matches!(app.gesture, Some(Gesture::StraightenLine { .. }))
}

/// Keeps the view still while the primary button is down on the photo in the Crop tool: fingers resting on a trackpad
/// send scrolls and pinches of their own, which moved the photo away under the crop and took the crop tool's turn at
/// the pointer. What they sent is dropped, not saved for later.
pub(in crate::panels::detail) fn holds_view(app: &LightcraftApp, ui: &egui::Ui, resp: &egui::Response, crop_tool: bool) -> bool {
    let pressed = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
    let holds = crop_tool && (pressed || dragging(app));
    if holds {
        ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    }
    holds
}
