//! The fork's own mask handles, pins and range picks on the photo (`fork/merging.md`).

use super::super::geometry::CanvasMap;
use super::super::{Color32, DevelopSettings, LightcraftApp, MaskShape, Point, Pos2, Rect, Stroke, StrokeKind, json};
use super::{MaskHandle, component_pin, ellipse_point, other_pin_at, pins_live};

/// Depth Range eyedropper: a click centres the selected mask's depth range on the clicked point's depth,
/// and dragging a box samples the box's depth span (normalized frame coordinates: crop, rotation and zoom aware).
pub(in crate::panels::detail) fn depth_range_pick(
    app: &mut LightcraftApp,
    ui: &egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    from_pin: impl Fn(Pos2) -> bool,
) {
    let sample = |app: &mut LightcraftApp, p: serde_json::Value| {
        if let Err(e) = app.run("mask.sampleDepth", p) {
            app.toast(ui.ctx(), e);
        }
    };
    if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
    {
        let n = map.norm(q);
        sample(app, json!({"x": n.x, "y": n.y}));
        return;
    }
    let key = egui::Id::unique("depthRangeBox");
    if resp.drag_started() {
        let from = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()).filter(|q| !from_pin(*q));
        ui.data_mut(|d| match from {
            Some(a) => {
                d.insert_temp(key, (a, a));
            }
            None => {
                d.remove_temp::<(Pos2, Pos2)>(key);
            }
        });
    }
    if resp.dragged()
        && let Some(q) = resp.interact_pointer_pos()
        && let Some((a, _)) = ui.data(|d| d.get_temp::<(Pos2, Pos2)>(key))
    {
        ui.data_mut(|d| d.insert_temp(key, (a, q)));
    }
    let Some((a, b)) = ui.data(|d| d.get_temp::<(Pos2, Pos2)>(key)) else { return };
    if resp.drag_stopped() {
        ui.data_mut(|d| d.remove_temp::<(Pos2, Pos2)>(key));
        let (na, nb) = (map.norm(a), map.norm(b));
        sample(app, json!({"x": na.x, "y": na.y, "x2": nb.x, "y2": nb.y}));
        return;
    }
    if resp.dragged() {
        let r = Rect::from_two_pos(a, b);
        let p = ui.painter_at(resp.rect);
        p.rect_stroke(r, 0.0, Stroke::new(2.0, Color32::from_black_alpha(160)), StrokeKind::Middle);
        p.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Middle);
    }
}

/// Ctrl+Shift+O (`mask_overlay_all`) shows every visible mask's region; outline each one too, not just the selected mask.
/// Handles and the rotation grip stay on the selected mask so nothing else becomes draggable. The component check keeps this
/// in step with the painted region (`view_overlay` only covers masks with components).
pub(super) fn outlined(app: &LightcraftApp, m: &lightcraft_develop::Mask, sel: bool) -> bool {
    sel || (app.ui.mask_overlay_all && m.visible && !m.components.is_empty())
}

/// Every handle of the selected mask and every pin shown. One outside `clip` (the pane), or where the warp can't place
/// it, is invisible, so it is not grabbable either.
pub(super) fn mask_handles(app: &LightcraftApp, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings, clip: Rect) -> Vec<MaskHandle> {
    let (mode, live) = (app.ui.tool_overlay, pins_live(app, resp, map));
    let mut handles = Vec::new();
    for m in &d.masks {
        let sel = Some(m.id) == app.session.active_mask;
        let map = &map.for_mask(m.on_photo);
        let mut add = |comp: usize, handle: u8, at: Point| {
            handles.push(MaskHandle { mask: m.id, comp, handle, at, on_pane: handle_on_pane(map, at, clip) });
        };
        for (ci, c) in m.components.iter().enumerate() {
            if sel {
                for (h, at) in shape_handles(map, &c.shape) {
                    add(ci, h, at);
                }
            }
            if app.ui.mask_pins
                && mode.shows(sel, live)
                && let Some(at) = component_pin(&c.shape)
            {
                add(ci, 0, at);
            }
        }
    }
    handles
}

/// Where the handle at `at` (the mask's coordinates) is drawn, when that is on the pane `clip`.
pub(super) fn handle_on_pane(map: &CanvasMap, at: Point, clip: Rect) -> Option<Pos2> {
    map.try_screen(at).filter(|q| clip.contains(*q))
}

/// (mask, component, handle, screen position) of everything that can be grabbed: what is on the pane.
pub(super) fn on_pane_grips(handles: &[MaskHandle]) -> Vec<(u32, usize, u8, Pos2)> {
    handles.iter().filter_map(|h| Some((h.mask, h.comp, h.handle, h.on_pane?))).collect()
}

/// Where a shape's handles are in the mask's coordinates, as (handle, position): a radial gradient's right, bottom, left
/// and top edges (1..4) and rotation (5), a linear gradient's start (1) and end (2).
pub(super) fn shape_handles(map: &CanvasMap, shape: &MaskShape) -> Vec<(u8, Point)> {
    match shape {
        MaskShape::Radial { center, rx, ry, angle, .. } => {
            let edge = |degrees: f64| ellipse_point(map, *center, *rx, *ry, *angle, degrees.to_radians());
            let rotation = ellipse_point(map, *center, rx + 0.08, *ry, *angle, 0.0);
            vec![(1, edge(0.0)), (2, edge(90.0)), (3, edge(180.0)), (4, edge(270.0)), (5, rotation)]
        }
        MaskShape::Linear { start, end } => vec![(1, *start), (2, *end)],
        _ => Vec::new(),
    }
}

/// The grip a press at `q` takes: the nearest within [`PIN_HIT`], the `active` mask's first only when equally near. The
/// pin that lights up under the pointer is this one.
pub(crate) fn grip_at(grips: &[(u32, usize, u8, Pos2)], active: Option<u32>, q: Pos2) -> Option<(u32, usize, u8, Pos2)> {
    grips
        .iter()
        .filter(|g| g.3.distance(q) < PIN_HIT)
        .min_by(|a, b| {
            (a.3.distance(q), Some(a.0) != active).partial_cmp(&(b.3.distance(q), Some(b.0) != active)).unwrap_or(std::cmp::Ordering::Equal)
        })
        .copied()
}

/// Smallest distance, in screen points, a pointer may be from a pin and still grab it.
pub(crate) const PIN_HIT: f32 = 10.0;

/// The point of `points` nearest to `at` and closer than `within`.
pub(crate) fn nearest_within(points: impl IntoIterator<Item = Pos2>, at: Pos2, within: f32) -> Option<Pos2> {
    points.into_iter().filter(|q| q.distance(at) < within).min_by(|a, b| a.distance(at).total_cmp(&b.distance(at)))
}

/// What [`pin_select`] found.
pub(super) enum PinSelect {
    /// This frame's click was on another mask's pin: it selected that mask; paint or sample nothing.
    Taken,
    /// The pointer hovers another mask's pin (a click would select it).
    Over,
    /// No other pin involved.
    Away,
}

/// Brush and Colour Range tools: a plain click (press and release without moving past the drag threshold) on another
/// mask's pin selects that mask (through `mask.select`, so undo and MCP see it) instead of painting a dab or sampling a
/// colour. A drag that starts on the pin is an ordinary stroke (or sample). The selected mask's own pin is nothing
/// special: painting over it works as anywhere else.
pub(super) fn pin_select(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, grips: &[(u32, usize, u8, Pos2)]) -> PinSelect {
    let active = app.session.active_mask;
    if resp.clicked()
        && let Some(mid) = resp.interact_pointer_pos().and_then(|q| other_pin_at(grips, active, q))
    {
        let _ = app.run("mask.select", json!({"id": mid}));
        return PinSelect::Taken;
    }
    let idle = app.gesture.is_none() && !ui.input(|i| i.pointer.any_down());
    match resp.hover_pos().and_then(|h| other_pin_at(grips, active, h)) {
        Some(_) if idle => {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            PinSelect::Over
        }
        _ => PinSelect::Away,
    }
}

/// After an Object click or box: the zoomed-in pass is due soon, or the error shows.
pub(super) fn object_sent(app: &mut LightcraftApp, ui: &egui::Ui, r: Result<serde_json::Value, crate::CommandError>) {
    match r {
        Ok(_) => {
            if let Some(mid) = app.session.active_mask {
                app.ui.detail_due = Some((app.tick_now() + 1.0, mid));
            }
        }
        Err(e) => app.ai_error(ui.ctx(), e, Some(("object", "new"))),
    }
}

fn radial_feather_drag_id() -> egui::Id {
    egui::Id::unique("radial-feather-drag")
}

pub(super) fn radial_feather_dragging(ctx: &egui::Context) -> bool {
    ctx.data(|x| x.get_temp::<bool>(radial_feather_drag_id())).unwrap_or(false)
}

pub(super) fn mask_handle_focused(ctx: &egui::Context, handles: &[MaskHandle]) -> bool {
    let Some(focused) = ctx.memory(|m| m.focused()) else { return false };
    handles.iter().any(|h| focused == crate::canvas_keys::id(&format!("mask:{}:{}:{}", h.mask, h.comp, h.handle)))
}

/// ⌃⌥-drag (or Alt+right-drag) over the photo with a radial gradient selected sets its feather, as
/// it sets a brush's: up softens, down hardens, 200 points for the whole range. One undo step; the
/// gradient does not move. True while the drag lasts (and on its last frame).
pub(super) fn radial_feather_drag(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, d: &DevelopSettings) -> bool {
    let id = radial_feather_drag_id();
    let was: bool = ui.data(|x| x.get_temp(id)).unwrap_or(false);
    let mods = ui.input(|i| i.modifiers);
    let radial = |mask: &lightcraft_develop::Mask| {
        let part = app.session.active_part().filter(|k| matches!(mask.components.get(*k).map(|c| &c.shape), Some(MaskShape::Radial { .. })));
        part.or_else(|| mask.components.iter().position(|c| matches!(c.shape, MaskShape::Radial { .. })))
    };
    let target = app.session.active_mask.and_then(|m| d.masks.iter().find(|x| x.id == m)).and_then(|m| radial(m).map(|k| (m.id, k)));
    let mut on = was;
    if resp.drag_started() {
        let right = resp.dragged_by(egui::PointerButton::Secondary);
        on = target.is_some() && app.gesture.is_none() && mods.alt && (mods.ctrl || (right && !mods.shift));
        if on {
            let _ = app.run("develop.beginInteraction", json!({"label": "Edit Mask"}));
        }
    }
    let Some((mask, comp)) = target.filter(|_| on) else {
        ui.data_mut(|x| x.remove::<bool>(id));
        return false;
    };
    if let Some(MaskShape::Radial { center, rx, ry, angle, feather, invert }) =
        d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).map(|c| c.shape.clone())
        && resp.dragged()
    {
        let feather = (feather - f64::from(resp.drag_delta().y) * 0.5).clamp(0.0, 100.0);
        let shape = MaskShape::Radial { center, rx, ry, angle, feather, invert };
        let _ = app.run("mask.update", json!({"id": mask, "component": comp, "shape": shape}));
    }
    let over = resp.drag_stopped() || (!resp.dragged() && !resp.drag_started() && !ui.input(|i| i.pointer.any_down()));
    if over {
        let _ = app.run("develop.endInteraction", json!({}));
    }
    ui.data_mut(|x| {
        if over {
            x.remove::<bool>(id);
        } else {
            x.insert_temp(id, true);
        }
    });
    true
}

/// A pin; `lit` (the pointer is over it) makes it larger, brighter and haloed.
pub(in crate::panels::detail) fn pin_lit(p: &egui::Painter, c: Pos2, sel: bool, lit: bool) {
    if lit {
        p.circle_filled(c, 11.0, Color32::from_white_alpha(70));
    }
    let fill = match (sel, lit) {
        (true, true) => Color32::from_rgb(60, 150, 255),
        (true, false) => Color32::from_rgb(1, 101, 221),
        (false, true) => Color32::from_rgb(150, 200, 255),
        (false, false) => Color32::from_gray(200),
    };
    let r = if lit { 7.5 } else { 6.0 };
    if lit {
        // a dark keyline outside the white ring, so the lit pin stands out on a light photo too
        p.circle_stroke(c, r + 1.5, Stroke::new(1.5, Color32::from_black_alpha(150)));
    }
    p.circle_filled(c, r, fill);
    p.circle_stroke(c, r, Stroke::new(if lit { 2.0 } else { 1.5 }, Color32::WHITE));
}

/// Object tool in Rectangle mode (issue #490): a drag draws a box and selects the object inside it. True when this frame's
/// input was the box's.
pub(super) fn object_box(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings, clip: Rect) -> bool {
    if !app.ui.object_click
        && let Some((a, b)) = super::super::object_box::drag(ui, resp)
    {
        // (one begun on the Before pane draws nothing)
        if !clip.contains(a) {
            return true;
        }
        // (a box goes into the selected mask, or a new one: in its coordinates)
        let exclude = ui.input(|i| i.modifiers.alt);
        if let Some(bx) = super::super::object_box::drawn_box(&map.for_mask_id(d, app.session.active_mask), a, b, exclude) {
            let r = app.run_typed("mask.objectPoint", json!({"box": {"x0": bx.x0, "y0": bx.y0, "x1": bx.x1, "y1": bx.y1}, "exclude": exclude}));
            object_sent(app, ui, r);
        }
        return true;
    }
    false
}
