//! Issue #481: the oval area of the Recolor entry in use, drawn on the photo while the Recolor section is open, and
//! moved (its body), resized (its four edge handles; ⌥ keeps the proportions) and turned (the handle past its right
//! edge) by dragging, with the radial mask's own handle geometry ([`super::super::masks::moved_shape`]). Every change goes
//! through `colorSwap.set`, one undo step per drag.

use egui::{Color32, Pos2, Stroke};
use lightcraft_develop::color_swap::SECTION;
use lightcraft_develop::{MaskShape, SwapArea};
use serde_json::json;

use super::super::geometry::CanvasMap;
use super::super::masks::{frame_long_norm, moved_shape, radial_body_contains};
use super::super::{DevelopSettings, LightcraftApp, Point, Rect, register, vec2};

/// How near a handle a press grabs it (points).
const HIT: f32 = 9.0;
/// How far past the right edge the turn handle sits (long-edge units, as the radial mask's).
const TURN_OUT: f64 = 0.08;

#[derive(Clone, Copy, Debug)]
struct Grab {
    index: usize,
    /// 0: the body, 1..4: the right, bottom, left and top edge, 5: the turn.
    handle: u8,
    original: SwapArea,
}

fn grab_id() -> egui::Id {
    egui::Id::unique("lc-colorswap-area-grab")
}

fn fade_id() -> egui::Id {
    egui::Id::unique("lc-colorswap-area-fade")
}

/// The entry in use and its area, when the area is on the photo: the Recolor section open with its eye on, the entry
/// limited to an area, and no tool holding the photo.
fn shown(app: &LightcraftApp, d: &DevelopSettings) -> Option<(usize, SwapArea)> {
    if !app.ui.section_open(SECTION) || !d.section_enabled(SECTION) || !app.ui.tool.is_empty() {
        return None;
    }
    let i = app.ui.color_swap;
    d.color_swaps.get(i)?.area.map(|a| (i, a))
}

fn shape(a: &SwapArea) -> MaskShape {
    MaskShape::Radial { center: a.center, rx: a.rx, ry: a.ry, angle: a.angle, feather: a.feather, invert: false }
}

/// Draw the area of the entry in use and move it when a drag starts on it. True while the pointer belongs to it (a
/// drag that started on a handle or inside the oval): the loupe's own interactions then wait.
pub(in crate::panels::detail) fn overlay(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    d: &DevelopSettings,
) -> bool {
    let grab = ui.ctx().data(|m| m.get_temp::<Grab>(grab_id()));
    let Some((i, a)) = shown(app, d) else {
        super::guide_fade::reset(ui.ctx(), fade_id());
        if grab.is_some() {
            ui.ctx().data_mut(|m| m.remove::<Grab>(grab_id()));
            let _ = app.run("develop.endInteraction", json!({}));
        }
        return false;
    };
    // (the render places the area on the corrected frame: `ColorSwaps::placed`)
    let map = map.for_mask(false);
    let l = frame_long_norm(&map);
    let (s, co) = a.angle.to_radians().sin_cos();
    let at = |x: f64, y: f64| map.screen(Point::new(a.center.x + (x * co - y * s) * l.0, a.center.y + (x * s + y * co) * l.1));
    let ring = |k: f64| -> Vec<Pos2> {
        (0..64)
            .map(|n| {
                let t = n as f64 / 64.0 * std::f64::consts::TAU;
                at(a.rx * k * t.cos(), a.ry * k * t.sin())
            })
            .collect()
    };
    let handles = [at(a.rx, 0.0), at(0.0, a.ry), at(-a.rx, 0.0), at(0.0, -a.ry), at(a.rx + TURN_OUT, 0.0)];
    let centre = map.screen(a.center);
    let handle_at = |q: Pos2| handles.iter().position(|h| h.distance(q) <= HIT).map(|k| k as u8 + 1);
    let press = ui.input(|x| x.pointer.press_origin()).or(resp.interact_pointer_pos());
    let starting =
        resp.drag_started() && grab.is_none() && press.is_some_and(|q| handle_at(q).is_some() || radial_body_contains(&shape(&a), map.norm(q), &map));
    let focused = ui.ctx().memory(|m| m.focused());
    let key_focused = focused.is_some_and(|f| (0..=5u8).any(|h| f == crate::canvas_keys::id(&format!("colorSwapArea:{i}:{h}"))));
    // fork (issue #526): hide off the photo; show on hover, while dragging, or while a handle has keyboard focus
    let over_photo = resp.hover_pos().is_some_and(|q| map.rect.contains(q) || handle_at(q).is_some());
    let suppressed = crate::panels::clipping::alt_overlay(app).is_some() || super::super::adjusting(app);
    let alpha = super::guide_fade::now(ui, fade_id(), over_photo || grab.is_some() || starting || key_focused, suppressed);
    if alpha > 0.0 {
        let mut p = ui.painter_at(app.canvas_rect.unwrap_or(map.rect));
        p.set_opacity(alpha);
        let line = Stroke::new(1.5, Color32::from_white_alpha(230));
        let shadow = Stroke::new(3.0, Color32::from_black_alpha(110));
        for stroke in [shadow, line] {
            p.add(egui::Shape::closed_line(ring(1.0), stroke));
        }
        // the feather's inner edge: where the change starts to fade
        let inner = 1.0 - (a.feather / 100.0).clamp(0.0, 1.0);
        if inner > 0.02 {
            p.add(egui::Shape::closed_line(ring(inner), Stroke::new(1.0, Color32::from_white_alpha(120))));
        }
        p.line_segment([handles[0], handles[4]], Stroke::new(1.0, Color32::from_white_alpha(200)));
        for (k, q) in handles.iter().enumerate() {
            p.circle_filled(*q, 4.5, Color32::from_black_alpha(90));
            p.circle_stroke(*q, if k == 4 { 4.0 } else { 5.0 }, Stroke::new(1.5, Color32::WHITE));
        }
        super::super::masks::pin_lit(&p, centre, true, grab.is_some_and(|g| g.handle == 0));
    }
    for (k, q) in handles.iter().enumerate() {
        register(ui, format!("colorSwapArea:{i}:{}", k + 1), Rect::from_center_size(*q, vec2(14.0, 14.0)));
    }
    register(ui, format!("colorSwapArea:{i}:0"), Rect::from_center_size(centre, vec2(14.0, 14.0)));
    let area_name = crate::i18n::tr("Recolor area");
    let key_handles = [
        (0u8, centre, "pin"),
        (1, handles[0], "right edge"),
        (2, handles[1], "bottom edge"),
        (3, handles[2], "left edge"),
        (4, handles[3], "top edge"),
        (5, handles[4], "rotation"),
    ];
    for (h, q, part) in key_handles {
        let at_norm = map.norm(q);
        let name = format!("{area_name} {}", crate::i18n::tr(part));
        let keys =
            crate::canvas_keys::handle(ui, &format!("colorSwapArea:{i}:{h}"), &name, crate::canvas_keys::position_text(at_norm.x, at_norm.y), q);
        if let Some((dx, dy)) = keys.delta {
            let to = Point::new(at_norm.x + dx, at_norm.y + dy);
            if let MaskShape::Radial { center, rx, ry, angle, .. } = moved_shape(&shape(&a), h, Point::new(dx, dy), to, &map, false, false) {
                let _ = app.run("develop.beginInteraction", json!({"label": "Recolor Area"}));
                if let Err(e) = app.run("colorSwap.set", json!({"index": i, "area": {"center": center, "rx": rx, "ry": ry, "angle": angle}})) {
                    app.toast(ui.ctx(), e);
                }
                let _ = app.run("develop.endInteraction", json!({}));
            }
        }
    }

    if grab.is_none()
        && let Some(q) = resp.hover_pos()
    {
        match handle_at(q) {
            Some(5) => ui.ctx().set_cursor_icon(egui::CursorIcon::Alias),
            Some(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
            None if radial_body_contains(&shape(&a), map.norm(q), &map) => ui.ctx().set_cursor_icon(egui::CursorIcon::Grab),
            None => {}
        }
    }
    if resp.drag_started()
        && grab.is_none()
        && let Some(q) = press
    {
        let Some(handle) = handle_at(q).or_else(|| radial_body_contains(&shape(&a), map.norm(q), &map).then_some(0)) else { return false };
        let _ = app.run("develop.beginInteraction", json!({"label": "Recolor Area"}));
        ui.ctx().data_mut(|m| m.insert_temp(grab_id(), Grab { index: i, handle, original: a }));
        return true;
    }
    let Some(g) = grab else { return false };
    if resp.dragged()
        && let (Some(q), Some(q0)) = (resp.interact_pointer_pos(), press)
    {
        let (n, n0) = (map.norm(q), map.norm(q0));
        let alt = ui.input(|x| x.modifiers.alt);
        if let MaskShape::Radial { center, rx, ry, angle, .. } =
            moved_shape(&shape(&g.original), g.handle, Point::new(n.x - n0.x, n.y - n0.y), n, &map, alt, false)
            && let Err(e) = app.run("colorSwap.set", json!({"index": g.index, "area": {"center": center, "rx": rx, "ry": ry, "angle": angle}}))
        {
            app.toast(ui.ctx(), e);
        }
    }
    if resp.drag_stopped() || !ui.input(|x| x.pointer.any_down()) {
        ui.ctx().data_mut(|m| m.remove::<Grab>(grab_id()));
        let _ = app.run("develop.endInteraction", json!({}));
    }
    true
}
