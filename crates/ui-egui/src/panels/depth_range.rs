//! Controls for a Depth Range mask component: depth availability status, eyedropper picker,
//! horizontal near-to-far depth bar with independent range and feather handles, numeric readouts,
//! and Show Depth Map toggle.

use egui::{Align2, Color32, CornerRadius, Key, Mesh, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_develop::MaskShape;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::{focus_ring, register, text_button};

/// Minimum gap between `lo` and `hi` on the 0..1 depth bar.
const MIN_SPAN: f64 = 0.01;
/// Horizontal inset so outer handles at 0 and 100 sit cleanly inside the bar's allocated width.
const INSET: f32 = 8.0;
/// Height of the white-to-black depth track.
const TRACK_H: f32 = 12.0;

/// Draw the Depth Range component controls in the Masking panel.
pub(in crate::panels) fn controls(app: &mut LightcraftApp, ui: &mut egui::Ui, comp: usize, shape: &MaskShape) {
    let Some((lo, hi, lf, hf)) = shape.depth_range_params() else { return };
    let t = Tokens::get(ui.ctx());
    let photo = app.session.active();
    let made = photo.and_then(|id| app.session.relight_made(id));

    // When depth is unavailable or still computing, say so clearly (never present an empty mask as working).
    if let Some(id) = photo
        && made.is_none()
    {
        let status = app.session.relight_status(id);
        depth_status(app, ui, &status);
        ui.add_space(6.0);
    }

    // Header row: Title Case heading + eyedropper Pick button.
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Depth Range")).color(t.text_dim).size(11.5));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let picking = app.ui.tool == "depthRange";
            if text_button(ui, &format!("depthPick{comp}"), crate::i18n::tr("Pick"), picking)
                .on_hover_text(crate::i18n::tr(
                    "Click a point in the photo to centre the range on its depth, or drag a box to select its depth span.",
                ))
                .clicked()
            {
                app.ui.tool = if picking { String::new() } else { "depthRange".into() };
            }
        });
    });

    ui.add_space(2.0);
    depth_bar(app, ui, comp, lo, hi, lf, hf);
    ui.add_space(4.0);

    // Show Depth Map checkbox: greyscale depth map with the selected range tinted by the mask overlay colour.
    let mut show_map = app.ui.mask_depth_map;
    let r = ui.checkbox(&mut show_map, crate::i18n::tr("Show Depth Map"));
    register(ui, format!("check:depthMap{comp}"), r.rect);
    if r.changed() {
        let _ = app.run("view.maskDepthMap", json!({"show": show_map}));
    }

    if made.is_some_and(|m| m.source == lightcraft_engine::relight::Source::File) {
        ui.add_space(2.0);
        let label = ui.label(egui::RichText::new(crate::i18n::tr("Depth from the photo")).size(11.0).color(t.text_dim));
        register(ui, format!("depthSource:{comp}"), label.rect);
    }
}

/// Depth status banner when no depth map is ready yet: finding spinner, cancelled retry, model download, or error.
fn depth_status(app: &mut LightcraftApp, ui: &mut egui::Ui, status: &Value) {
    let t = Tokens::get(ui.ctx());
    let finding = status["finding"].as_bool().unwrap_or(false);
    let model = &status["model"];
    let error = status["error"].as_str();

    egui::Frame::NONE.fill(t.inset).corner_radius(CornerRadius::same(4)).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if finding {
            ui.horizontal(|ui| {
                crate::progress::spinner(ui, 13.0);
                ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr("Finding Depth…")).size(11.5).color(t.text_label)).wrap());
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        if status["cancelled"].as_bool() == Some(true) {
            ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr("Finding Depth Cancelled")).size(11.5).color(t.text_label)).wrap());
            ui.add_space(4.0);
            if text_button(ui, "depthFindRetry", crate::i18n::tr("Find Depth"), false).clicked()
                && let Err(e) = app.run("relight.findDepth", json!({}))
            {
                app.toast(ui.ctx(), e);
            }
            return;
        }
        let needs_model = error.is_some_and(|e| e == lightcraft_engine::relight::MISSING) && model["available"].as_bool() == Some(true);
        if needs_model {
            if model["downloading"].as_bool() == Some(true) {
                let (done, total) = (model["done"].as_f64().unwrap_or(0.0), model["total"].as_f64().unwrap_or(1.0).max(1.0));
                let text = crate::i18n::tr_format!("Downloading Depth Model… {pct} %", pct = (100.0 * done / total).round() as i64);
                ui.add(egui::Label::new(egui::RichText::new(text).size(11.5).color(t.text_label)).wrap());
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                return;
            }
            let gb = model["bytes"].as_f64().unwrap_or(0.0) / 1e9;
            let armed_id = egui::Id::unique("depthMaskDownloadArmed");
            let armed = ui.ctx().data(|d| d.get_temp::<bool>(armed_id)).unwrap_or(false);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(crate::i18n::tr("No depth map is available until the depth model is installed."))
                        .size(11.5)
                        .color(t.text_label),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            let label = if armed {
                crate::i18n::tr_format!("Download {gb} GB From Hugging Face?", gb = format!("{gb:.2}"))
            } else {
                crate::i18n::tr_format!("Download Depth Model ({gb} GB)", gb = format!("{gb:.2}"))
            };
            if text_button(ui, "depthDownloadModel", &label, armed).clicked() {
                if armed {
                    if let Err(e) = app.run("relight.downloadModel", json!({"confirm": true})) {
                        app.toast(ui.ctx(), e);
                    }
                    ui.ctx().data_mut(|d| d.remove::<bool>(armed_id));
                } else {
                    ui.ctx().data_mut(|d| d.insert_temp(armed_id, true));
                }
            }
            if let Some(e) = model["error"].as_str() {
                ui.add_space(2.0);
                ui.add(egui::Label::new(egui::RichText::new(e).size(11.0).color(t.text_dim)).wrap());
            }
            return;
        }
        let text = match error {
            Some(e) => crate::i18n::tr_format!("Depth is not available: {e}", e = e),
            None => crate::i18n::tr("Finding Depth…").to_string(),
        };
        ui.add(egui::Label::new(egui::RichText::new(text).size(11.5).color(t.text_label)).wrap());
    });
}

/// Which of the 4 depth-bar handles is being edited.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Handle {
    Lo,
    Hi,
    LoFeather,
    HiFeather,
}

/// Horizontal near (white, left) to far (black, right) depth bar with two inner range handles (`lo`, `hi`)
/// on the track and two outer feather handles (`lo_feather`, `hi_feather`) below the track, plus end numbers.
fn depth_bar(app: &mut LightcraftApp, ui: &mut egui::Ui, comp: usize, lo: f64, hi: f64, lf: f64, hf: f64) {
    let t = Tokens::get(ui.ctx());
    let total_w = ui.available_width().clamp(120.0, 240.0);
    let font_sm = t.font(10.5);

    // Near / Far labels above the bar.
    let (hdr_rect, _) = ui.allocate_exact_size(vec2(total_w, 14.0), Sense::hover());
    ui.painter().text(pos2(hdr_rect.left() + INSET, hdr_rect.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Near"), font_sm.clone(), t.text_dim);
    ui.painter().text(pos2(hdr_rect.right() - INSET, hdr_rect.center().y), Align2::RIGHT_CENTER, crate::i18n::tr("Far"), font_sm.clone(), t.text_dim);

    // Bar area: top half holds the white→black track + inner range thumbs; bottom holds the outer feather triangles.
    let (bar_rect, _) = ui.allocate_exact_size(vec2(total_w, 34.0), Sense::hover());
    register(ui, format!("depthRange:{comp}"), bar_rect);
    let track_x0 = bar_rect.left() + INSET;
    let track_x1 = (bar_rect.right() - INSET).max(track_x0 + 16.0);
    let track_w = track_x1 - track_x0;
    let track = Rect::from_min_max(pos2(track_x0, bar_rect.top() + 4.0), pos2(track_x1, bar_rect.top() + 4.0 + TRACK_H));
    let x_of = |v: f64| track_x0 + v.clamp(0.0, 1.0) as f32 * track_w;
    let v_of = |x: f32| f64::from(((x - track_x0) / track_w).clamp(0.0, 1.0));
    let lo_outer = (lo - lf).max(0.0);
    let hi_outer = (hi + hf).min(1.0);
    let feather_y = track.bottom() + 9.0;

    paint_depth_track(ui.painter(), &t, track, (x_of(lo_outer), x_of(lo), x_of(hi), x_of(hi_outer)), feather_y);

    let params = (lo, hi, lf, hf);
    let mut next = drag_range_body(app, ui, comp, track, (x_of(lo), x_of(hi)), params, &v_of);

    // 4 interactive, individually focusable & accessible handles.
    let handles: [(Handle, &str, &str, Pos2, f64); 4] = [
        (Handle::Lo, "Near Limit", "depthRangeLo", pos2(x_of(lo), track.center().y), lo),
        (Handle::Hi, "Far Limit", "depthRangeHi", pos2(x_of(hi), track.center().y), hi),
        (Handle::LoFeather, "Near Feather", "depthRangeLoFeather", pos2(x_of(lo_outer), feather_y), lo_outer),
        (Handle::HiFeather, "Far Feather", "depthRangeHiFeather", pos2(x_of(hi_outer), feather_y), hi_outer),
    ];
    for h in handles {
        if let Some(updated) = interact_handle(app, ui, &t, comp, h, params, &v_of) {
            next = Some(updated);
        }
    }

    if let Some((nlo, nhi, nlf, nhf)) = next {
        let _ = app.run("mask.update", json!({"component": comp, "shape": MaskShape::depth_range(nlo, nhi, nlf, nhf)}));
    }

    // Numeric readouts at each end below the bar.
    let (lo_p, hi_p) = ((lo * 100.0).round() as i32, (hi * 100.0).round() as i32);
    let (lo_out_p, hi_out_p) = ((lo_outer * 100.0).round() as i32, (hi_outer * 100.0).round() as i32);
    let left_txt = if lo_out_p < lo_p { format!("{lo_out_p} · {lo_p}") } else { format!("{lo_p}") };
    let right_txt = if hi_out_p > hi_p { format!("{hi_p} · {hi_out_p}") } else { format!("{hi_p}") };
    let (num_rect, _) = ui.allocate_exact_size(vec2(total_w, 14.0), Sense::hover());
    ui.painter().text(pos2(num_rect.left() + INSET, num_rect.center().y), Align2::LEFT_CENTER, left_txt, font_sm.clone(), t.text_label);
    ui.painter().text(pos2(num_rect.right() - INSET, num_rect.center().y), Align2::RIGHT_CENTER, right_txt, font_sm, t.text_label);
}

/// Paint a horizontal linear gradient quad between two colours.
fn paint_hgrad(p: &egui::Painter, r: Rect, left: Color32, right: Color32) {
    let mut m = Mesh::default();
    m.colored_vertex(r.left_top(), left);
    m.colored_vertex(r.right_top(), right);
    m.colored_vertex(r.right_bottom(), right);
    m.colored_vertex(r.left_bottom(), left);
    m.add_triangle(0, 1, 2);
    m.add_triangle(0, 2, 3);
    p.add(m);
}

/// Paint the white-to-black depth track, soft feather bands, selected highlight, and outer feather ticks.
fn paint_depth_track(p: &egui::Painter, t: &Tokens, track: Rect, (x_lo_out, x_lo, x_hi, x_hi_out): (f32, f32, f32, f32), feather_y: f32) {
    paint_hgrad(p, track, Color32::from_gray(240), Color32::from_gray(22));
    p.rect_stroke(track, CornerRadius::same(2), Stroke::new(1.0, t.button_border), StrokeKind::Outside);

    let accent_mid = t.accent.gamma_multiply(0.45);
    let accent_clear = Color32::from_rgba_unmultiplied(t.accent.r(), t.accent.g(), t.accent.b(), 0);
    if x_lo > x_lo_out + 0.5 {
        paint_hgrad(p, Rect::from_min_max(pos2(x_lo_out, track.top()), pos2(x_lo, track.bottom())), accent_clear, accent_mid);
    }
    if x_hi_out > x_hi + 0.5 {
        paint_hgrad(p, Rect::from_min_max(pos2(x_hi, track.top()), pos2(x_hi_out, track.bottom())), accent_mid, accent_clear);
    }

    let sel_rect = Rect::from_min_max(pos2(x_lo, track.top()), pos2(x_hi, track.bottom()));
    p.rect_filled(sel_rect, CornerRadius::ZERO, accent_mid);
    p.rect_stroke(sel_rect, CornerRadius::same(1), Stroke::new(1.5, t.accent), StrokeKind::Middle);

    p.line_segment([pos2(x_lo_out, track.bottom()), pos2(x_lo_out, feather_y - 3.0)], Stroke::new(1.0, t.accent));
    p.line_segment([pos2(x_hi_out, track.bottom()), pos2(x_hi_out, feather_y - 3.0)], Stroke::new(1.0, t.accent));
}

/// Dragging inside the selected `[lo, hi]` band shifts the range rigidly while preserving width and feathers.
fn drag_range_body(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    comp: usize,
    track: Rect,
    (x_lo, x_hi): (f32, f32),
    (lo, hi, lf, hf): (f64, f64, f64, f64),
    v_of: &impl Fn(f32) -> f64,
) -> Option<(f64, f64, f64, f64)> {
    let body_rect = Rect::from_min_max(pos2((x_lo + 7.0).min(x_hi), track.top()), pos2((x_hi - 7.0).max(x_lo), track.bottom()));
    if body_rect.width() < 6.0 {
        return None;
    }
    let body_id = ui.scope_id().with(("depthRangeBody", comp));
    let body_resp = ui.interact(body_rect, body_id, Sense::drag());
    let anchor_id = body_id.with("anchor");
    if body_resp.drag_started() {
        if let Some(pos) = body_resp.interact_pointer_pos() {
            ui.data_mut(|d| d.insert_temp(anchor_id, (v_of(pos.x), lo, hi)));
        }
        let _ = app.run("develop.beginInteraction", json!({"label": "Depth Range"}));
    }
    let mut out = None;
    if body_resp.dragged()
        && let Some(pos) = body_resp.interact_pointer_pos()
        && let Some((start_v, start_lo, start_hi)) = ui.data(|d| d.get_temp::<(f64, f64, f64)>(anchor_id))
    {
        let span = start_hi - start_lo;
        let nlo = (start_lo + v_of(pos.x) - start_v).clamp(0.0, (1.0 - span).max(0.0));
        out = Some((nlo, (nlo + span).min(1.0), lf, hf));
    }
    if body_resp.drag_stopped() {
        ui.data_mut(|d| d.remove::<(f64, f64, f64)>(anchor_id));
        let _ = app.run("develop.endInteraction", json!({}));
    }
    if body_resp.hovered() || body_resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    out
}

/// Keyboard stepping for a focused depth-bar handle: Left/Right (Shift for 5× step), Home/End.
fn handle_keyboard(ui: &mut egui::Ui, id: egui::Id, val: f64) -> Option<f64> {
    ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
    let (left, right, s_left, s_right, home, end) = ui.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowLeft),
            i.consume_key(Modifiers::NONE, Key::ArrowRight),
            i.consume_key(Modifiers::SHIFT, Key::ArrowLeft),
            i.consume_key(Modifiers::SHIFT, Key::ArrowRight),
            i.consume_key(Modifiers::NONE, Key::Home),
            i.consume_key(Modifiers::NONE, Key::End),
        )
    });
    if left || right || s_left || s_right {
        ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
    let step = if s_left || s_right { 0.05 } else { 0.01 };
    if home {
        Some(0.0)
    } else if end {
        Some(1.0)
    } else if left || s_left {
        Some((val - step).clamp(0.0, 1.0))
    } else if right || s_right {
        Some((val + step).clamp(0.0, 1.0))
    } else {
        None
    }
}

/// Interact with and paint one depth-bar handle (inner pill thumb or outer feather triangle).
fn interact_handle(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    t: &Tokens,
    comp: usize,
    (kind, label, reg_prefix, center, val): (Handle, &str, &str, Pos2, f64),
    (lo, hi, lf, hf): (f64, f64, f64, f64),
    v_of: &impl Fn(f32) -> f64,
) -> Option<(f64, f64, f64, f64)> {
    let is_inner = matches!(kind, Handle::Lo | Handle::Hi);
    let hit = Rect::from_center_size(center, if is_inner { vec2(14.0, TRACK_H + 8.0) } else { vec2(14.0, 14.0) });
    let id = ui.scope_id().with((reg_prefix, comp));
    let resp = ui.interact(hit, id, Sense::click_and_drag());
    register(ui, format!("{reg_prefix}:{comp}"), hit);

    let tr_label = crate::i18n::tr(label);
    let pct = (val * 100.0).round();
    resp.widget_info(|| egui::WidgetInfo::slider(true, pct, tr_label));

    if resp.clicked() || resp.drag_started() {
        resp.request_focus();
    }
    if resp.drag_started() {
        let _ = app.run("develop.beginInteraction", json!({"label": "Depth Range"}));
    }
    let mut out = None;
    if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        out = Some(apply_handle(kind, v_of(pos.x), lo, hi, lf, hf));
    }
    if resp.drag_stopped() {
        let _ = app.run("develop.endInteraction", json!({}));
    }
    if resp.has_focus()
        && let Some(v) = handle_keyboard(ui, resp.id, val)
    {
        out = Some(apply_handle(kind, v, lo, hi, lf, hf));
    }

    let active = resp.hovered() || resp.dragged() || resp.has_focus();
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    let p = ui.painter();
    if is_inner {
        let thumb = Rect::from_center_size(center, vec2(6.0, TRACK_H + 5.0));
        let fill = if active { Color32::WHITE } else { Color32::from_gray(235) };
        let stroke = if active { Stroke::new(1.5, t.accent) } else { Stroke::new(1.0, Color32::from_gray(45)) };
        p.rect(thumb, CornerRadius::same(2), fill, stroke, StrokeKind::Outside);
    } else {
        let pts = vec![pos2(center.x, center.y - 4.5), pos2(center.x - 4.5, center.y + 4.0), pos2(center.x + 4.5, center.y + 4.0)];
        let fill = if active { t.accent } else { t.inset };
        let stroke = Stroke::new(1.25, if active { t.text } else { t.accent });
        p.add(egui::Shape::convex_polygon(pts, fill, stroke));
    }
    if resp.has_focus() {
        focus_ring(p, hit.shrink(1.0), t);
    }
    resp.on_hover_text(format!("{tr_label}: {:.0}", pct));
    out
}

/// Apply a moved handle position `v` (0..=1) to `(lo, hi, lo_feather, hi_feather)`.
fn apply_handle(kind: Handle, v: f64, lo: f64, hi: f64, lf: f64, hf: f64) -> (f64, f64, f64, f64) {
    let v = v.clamp(0.0, 1.0);
    match kind {
        Handle::Lo => (v.min((hi - MIN_SPAN).max(0.0)), hi, lf, hf),
        Handle::Hi => (lo, v.max((lo + MIN_SPAN).min(1.0)), lf, hf),
        Handle::LoFeather => {
            let outer = v.min(lo);
            (lo, hi, (lo - outer).max(0.0), hf)
        }
        Handle::HiFeather => {
            let outer = v.max(hi);
            (lo, hi, lf, (outer - hi).max(0.0))
        }
    }
}
