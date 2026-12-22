//! Issue #492: the oval area of Keep Color, drawn on the photo while the Keep Color section is open and moved,
//! resized (⌥ keeps proportions) and turned by dragging, with the radial mask's handle geometry. Every change goes
//! through `keepColor.set`, one undo step per drag.

use egui::{Color32, Pos2, Stroke};
use lightcraft_develop::keep_color::SECTION;
use lightcraft_develop::{MaskShape, SwapArea};
use serde_json::json;

use super::super::geometry::CanvasMap;
use super::super::masks::{frame_long_norm, moved_shape, radial_body_contains};
use super::super::{DevelopSettings, LightcraftApp, Point, Rect, register, vec2};

const HIT: f32 = 9.0;
const TURN_OUT: f64 = 0.08;

#[derive(Clone, Copy, Debug)]
struct Grab {
    /// 0: body, 1..4: right/bottom/left/top edge, 5: turn handle.
    handle: u8,
    original: SwapArea,
}

fn grab_id() -> egui::Id {
    egui::Id::unique("lc-keepcolor-area-grab")
}

fn fade_id() -> egui::Id {
    egui::Id::unique("lc-keepcolor-area-fade")
}

fn shown(app: &LightcraftApp, d: &DevelopSettings) -> Option<SwapArea> {
    if !app.ui.section_open(SECTION) || !d.section_enabled(SECTION) || !app.ui.tool.is_empty() {
        return None;
    }
    d.keep_color.area
}

fn shape(a: &SwapArea) -> MaskShape {
    MaskShape::Radial { center: a.center, rx: a.rx, ry: a.ry, angle: a.angle, feather: a.feather, invert: false }
}

/// Draw Keep Color's oval area and handle dragging. Returns true while a drag is active.
pub(in crate::panels::detail) fn overlay(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    d: &DevelopSettings,
) -> bool {
    let grab = ui.ctx().data(|m| m.get_temp::<Grab>(grab_id()));
    let Some(a) = shown(app, d) else {
        super::guide_fade::reset(ui.ctx(), fade_id());
        if grab.is_some() {
            ui.ctx().data_mut(|m| m.remove::<Grab>(grab_id()));
            let _ = app.run("develop.endInteraction", json!({}));
        }
        return false;
    };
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
    let key_focused = focused.is_some_and(|f| (0..=5u8).any(|h| f == crate::canvas_keys::id(&format!("keepColorArea:{h}"))));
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
        register(ui, format!("keepColorArea:{}", k + 1), Rect::from_center_size(*q, vec2(14.0, 14.0)));
    }
    register(ui, "keepColorArea:0", Rect::from_center_size(centre, vec2(14.0, 14.0)));
    let area_name = crate::i18n::tr("Keep Color area");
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
        let keys = crate::canvas_keys::handle(ui, &format!("keepColorArea:{h}"), &name, crate::canvas_keys::position_text(at_norm.x, at_norm.y), q);
        if let Some((dx, dy)) = keys.delta {
            let to = Point::new(at_norm.x + dx, at_norm.y + dy);
            if let MaskShape::Radial { center, rx, ry, angle, .. } = moved_shape(&shape(&a), h, Point::new(dx, dy), to, &map, false, false) {
                let _ = app.run("develop.beginInteraction", json!({"label": "Keep Color Area"}));
                if let Err(e) = app.run("keepColor.set", json!({"area": {"center": center, "rx": rx, "ry": ry, "angle": angle}})) {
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
        let _ = app.run("develop.beginInteraction", json!({"label": "Keep Color Area"}));
        ui.ctx().data_mut(|m| m.insert_temp(grab_id(), Grab { handle, original: a }));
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
            && let Err(e) = app.run("keepColor.set", json!({"area": {"center": center, "rx": rx, "ry": ry, "angle": angle}}))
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
