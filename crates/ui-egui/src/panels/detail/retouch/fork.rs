//! The fork's own parts of the Remove and Red Eye tools (`fork/merging.md`).

use super::super::geometry::CanvasMap;
use super::super::masks::{PIN_HIT, nearest_within, pin_lit};
use super::super::{DevelopSettings, LightcraftApp, Pos2, json};

/// Screen points a painted spot's pointer must move before the stroke takes another point.
pub(crate) const SPOT_POINT_SPACING: f32 = 1.0;

/// Draw each spot pin (spot, position, selected, painter); the `lit` spot's shows under the pointer.
pub(super) fn draw_spot_pins(drawn: &[(usize, Pos2, bool, &egui::Painter)], lit: Option<usize>) {
    for &(i, q, sel, painter) in drawn {
        pin_lit(painter, q, sel, lit == Some(i));
    }
}

/// What a press in the Red Eye tool can grab.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum EyeGrip {
    /// An eye's pin (any eye): drag moves it, a click selects it.
    Pin(usize),
    /// The selected eye's edge handle: 1 right, 2 bottom, 3 left, 4 top; a drag sets that radius.
    Edge(usize, u8),
}

/// The eye a click at `q` selects: one whose pin is within reach, else one whose ellipse holds `q` (an ellipse smaller
/// than a pin's hit circle counts as that wide, so a tiny eye stays clickable).
pub(super) fn eye_at(map: &CanvasMap, d: &DevelopSettings, q: Pos2, per_long: f32) -> Option<usize> {
    let inside = |e: &lightcraft_develop::RedEye| {
        let c = map.screen(e.center);
        let (dx, dy) = ((q.x - c.x) / (e.rx as f32 * per_long).max(PIN_HIT), (q.y - c.y) / (e.ry as f32 * per_long).max(PIN_HIT));
        dx * dx + dy * dy <= 1.0
    };
    let at_pin = nearest_within(d.red_eye.iter().map(|e| map.screen(e.center)), q, PIN_HIT)
        .and_then(|c| d.red_eye.iter().position(|e| map.screen(e.center) == c));
    at_pin.or_else(|| d.red_eye.iter().position(inside))
}

/// The `redeye.update` params for a drag of eye `e`'s pin (`handle` 0, by the frame's `delta`) or an edge handle
/// (1 and 3 set the horizontal radius, 2 and 4 the vertical one) with the pointer at `q`. The centre stays on the photo.
pub(super) fn eye_edit_params(
    map: &CanvasMap,
    e: &lightcraft_develop::RedEye,
    (index, handle): (usize, u8),
    q: Pos2,
    delta: egui::Vec2,
    per_long: f32,
) -> serde_json::Value {
    let c = map.screen(e.center);
    match handle {
        0 => {
            let (n, n0) = (map.norm(q), map.norm(q - delta));
            json!({"index": index, "center": [(e.center.x + n.x - n0.x).clamp(0.0, 1.0), (e.center.y + n.y - n0.y).clamp(0.0, 1.0)]})
        }
        1 | 3 => json!({"index": index, "rx": f64::from((q.x - c.x).abs() / per_long.max(1e-3)).max(0.002)}),
        _ => json!({"index": index, "ry": f64::from((q.y - c.y).abs() / per_long.max(1e-3)).max(0.002)}),
    }
}

/// What a press at `q` grabs in the Red Eye tool: the selected eye's pin when `q` is inside its hit circle (so a small
/// eye can still be moved: its handles are within reach of its pin), else whatever grip is nearest (the selected eye's
/// edge handles, any eye's pin).
pub(super) fn eye_grip_at(grips: &[(EyeGrip, Pos2)], selected: usize, q: Pos2) -> Option<(EyeGrip, Pos2)> {
    let near = |g: &&(EyeGrip, Pos2)| g.1.distance(q) < PIN_HIT;
    grips
        .iter()
        .filter(near)
        .find(|g| g.0 == EyeGrip::Pin(selected))
        .or_else(|| grips.iter().filter(near).min_by(|a, b| a.1.distance(q).total_cmp(&b.1.distance(q))))
        .copied()
}

/// Run `spot.add` with `params` (the fill of `mode` added), timed under `LIGHTCRAFT_PROFILE`.
pub(super) fn add_spot(app: &mut LightcraftApp, ctx: &egui::Context, mode: &str, params: serde_json::Value) {
    let t = lightcraft_engine::media::dirty::clock();
    // (a refused lasso, one that would cover most of the photo, says why)
    if let Err(e) = app.run("spot.add", crate::panels::right::with_fill(app, mode, params)) {
        app.toast_error(ctx, e);
    }
    if lightcraft_pipeline::profiling() {
        use lightcraft_engine::media::dirty::{clock, ms};
        eprintln!("  ui: spot.add {:.1} ms (at {:.1})", ms(t, clock()), crate::render::stamp());
    }
}
