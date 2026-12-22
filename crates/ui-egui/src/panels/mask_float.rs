//! The floating Masks list (fork issue #489, `fork/mask-switcher.md`): the Masking panel's list of masks, detached
//! into a small card over the photo's top-right corner. A grip to move it, a header (Masks, which folds it; the
//! overlay eye; the button that attaches it back), one row per mask, the picked mask's parts nested under it on a
//! guide line with a sign badge each, and a bar with Add, Subtract, Intersect and Create New Mask.
//!
//! The card is an area of its own above the photo: it takes the clicks inside its rectangle and none outside it, so
//! the photo's handles work all around it. It steps aside while a slider is dragged (in any panel), so it never
//! covers the photo while an edit is judged, and comes back on release. `masks.detach {on}` moves the list between
//! the panel and the card; where the card is and whether it is folded are kept in the UI state.

use std::sync::Arc;

use egui::accesskit::Role;
use egui::{Color32, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, Mask, MaskOp};
use serde_json::{Value, json};

use super::super::masking::{kind_label, menu_label};
use super::mask_list::{arrows, row_id};
use super::mask_parts::{click_part, paint_mode, part_mode, rename_field, renaming_part};
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{announce_selected, icon_button, register};

/// The card's width, its inner margin, and its distance from the photo area's edges.
const WIDTH: f32 = 290.0;
const PAD: i8 = 8;
const MARGIN: f32 = 12.0;
/// The least height of a mask's row and of a part's (a long name wraps and makes it taller).
const ROW: f32 = 30.0;
const PART_ROW: f32 = 24.0;
const THUMB: Vec2 = vec2(30.0, 22.0);
const PART_THUMB: Vec2 = vec2(20.0, 15.0);
/// Where a mask's name starts.
const NAME_LEFT: f32 = 42.0;
/// How far a part's row is indented, and where its guide line runs.
const INDENT: f32 = 16.0;
const GUIDE: f32 = 9.0;
const BADGE: f32 = 16.0;
/// The rows take at most this share of the photo area's height, then scroll.
const MOST_OF_VIEW: f32 = 0.6;
/// The least height of the card kept inside the photo area when it is moved to its bottom.
const KEEP: f32 = 40.0;

/// `masks.detach {on}`: the Masks list floats over the photo (`true`) or heads the Masking panel (`false`); without
/// `on` it changes over.
pub(crate) fn command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let on = match p.get("on") {
        None | Some(Value::Null) => !app.ui.mask_list_detached,
        Some(v) => v.as_bool().ok_or("masks.detach: `on` must be true or false")?,
    };
    app.ui.mask_list_detached = on;
    Ok(json!({"detached": on}))
}

/// The button on the panel's list header that floats the list over the photo.
pub(in crate::panels) fn detach_button(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if icon_button(ui, "maskListDetach", Icon::PopOut, vec2(24.0, 24.0), false, true, "Float Over Photo").clicked() {
        let _ = app.run("masks.detach", json!({"on": true}));
    }
}

/// What the Masking panel shows in the list's place while it floats: its title and the button that brings it back.
pub(in crate::panels) fn in_panel(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 0, bottom: 8 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Masks")).font(t.semibold(13.0)).color(t.text_label));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                attach_button(app, ui, "maskListAttach");
            });
        });
    });
    crate::widgets::divider(ui);
}

fn attach_button(app: &mut LightcraftApp, ui: &mut egui::Ui, id: &str) {
    if icon_button(ui, id, Icon::PopIn, vec2(24.0, 24.0), false, true, "Attach to Panel").clicked() {
        let _ = app.run("masks.detach", json!({"on": false}));
    }
}

/// Whether a slider is being dragged: a develop slider, or any drag that started outside the photo area and the card
/// (`last`, where the card was drawn last).
fn slider_dragged(app: &LightcraftApp, ctx: &egui::Context, canvas: Rect, last: Option<Rect>) -> bool {
    if app.ui.dragging_control.is_some() {
        return true;
    }
    let origin = ctx.input(|i| i.pointer.press_origin());
    ctx.dragged_id().is_some() && origin.is_some_and(|o| !canvas.contains(o) && !last.is_some_and(|r| r.contains(o)))
}

/// The card's top-right corner as an offset from the photo area's: where it was put (`at`), else the corner (under
/// `badge`, the camera-preview label, when that is there). Kept inside the area.
fn place(canvas: Rect, at: Option<[f32; 2]>, badge: Option<Rect>) -> Vec2 {
    let below_badge = badge.filter(|b| b.right() > canvas.right() - MARGIN - WIDTH).map_or(0.0, |b| (b.bottom() - canvas.top() + 6.0).max(0.0));
    let [x, y] = at.unwrap_or([-MARGIN, MARGIN.max(below_badge)]);
    let x = x.clamp((WIDTH - canvas.width()).min(0.0), 0.0);
    let y = y.clamp(0.0, (canvas.height() - KEEP).max(0.0));
    vec2(x, y)
}

/// Draw the card over the photo area `canvas` of `photo`, while the list floats and the Masking panel is open.
pub(crate) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect, photo: PhotoId) {
    if !app.ui.mask_list_detached || app.ui.right != RightPanel::Masking || app.ui.fullscreen || !canvas.is_positive() {
        return;
    }
    let ctx = ui.ctx().clone();
    let last_id = egui::Id::unique("mask-float-rect");
    let last: Option<Rect> = ctx.data(|d| d.get_temp(last_id));
    if slider_dragged(app, &ctx, canvas, last) {
        return;
    }
    let t = Tokens::get(&ctx);
    let d = app.session.develop_of(photo).unwrap_or_default();
    let badge = app.widgets.iter().find(|(w, _)| w == "loupe:cameraPreview").map(|(_, r)| *r);
    let offset = place(canvas, app.ui.mask_float_at, badge);
    let corner = canvas.right_top() + offset;
    let max_list = (canvas.height() * MOST_OF_VIEW).max(2.0 * ROW);
    // the card's own look: the chrome a little see-through, a light hairline, rounded, with the theme's shadow
    let [r, g, b, _] = t.chrome.to_array();
    let frame = egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(r, g, b, 232))
        .stroke(Stroke::new(1.0, t.button_border))
        .corner_radius(8.0)
        .shadow(ui.style().visuals.window_shadow)
        .inner_margin(egui::Margin::same(PAD));
    let shown = egui::Area::new(egui::Id::unique("mask-float"))
        .order(egui::Order::Middle)
        .fixed_pos(pos2(corner.x - WIDTH, corner.y))
        .constrain(false)
        .sense(Sense::click())
        .show(&ctx, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(WIDTH - 2.0 * f32::from(PAD));
                ui.spacing_mut().item_spacing = vec2(4.0, 2.0);
                grip(app, ui, offset);
                header(app, ui);
                if !app.ui.mask_float_folded {
                    list(app, ui, photo, &d, max_list);
                    bottom(app, ui, &d);
                }
            });
        });
    let rect = shown.response.rect;
    crate::widgets::screen_reader_name(&ctx, shown.response.id, crate::i18n::tr("Masks"));
    ctx.data_mut(|m| m.insert_temp(last_id, rect));
    register(ui, "maskFloat:card", rect);
}

/// The bar at the top that moves the card.
fn grip(app: &mut LightcraftApp, ui: &mut egui::Ui, offset: Vec2) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::drag());
    register(ui, "maskFloat:grip", r);
    crate::widgets::announce(&resp, crate::i18n::tr("Move Masks Panel"));
    let lit = resp.hovered() || resp.dragged();
    ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(28.0, 3.0)), 1.5, if lit { t.text } else { t.text_dim });
    if resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        let to = offset + resp.drag_delta();
        app.ui.mask_float_at = Some([to.x, to.y]);
    } else if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
}

/// Masks (a click folds the card to its header or opens it), the overlay eye and the attach button.
fn header(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        let folded = app.ui.mask_float_folded;
        let label = crate::i18n::tr("Masks");
        let g = ui.painter().layout_no_wrap(label.to_string(), t.semibold(13.0), t.text_label);
        let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 22.0, 24.0), Sense::click());
        register(ui, "maskFloat:fold", r);
        crate::widgets::announce_disclosure(&resp, true, !folded, label);
        if resp.hovered() {
            ui.painter().rect_filled(r, 4.0, t.hover);
        }
        let chevron = if folded { Icon::ChevronRight } else { Icon::ChevronDown };
        paint(ui.painter(), Rect::from_center_size(pos2(r.left() + 8.0, r.center().y), vec2(12.0, 12.0)), chevron, t.text_dim);
        ui.painter().galley(pos2(r.left() + 18.0, r.center().y - g.size().y / 2.0), g, t.text_label);
        if resp.on_hover_text(crate::i18n::tr(if folded { "Show Masks" } else { "Fold to Header" })).clicked() {
            app.ui.mask_float_folded = !folded;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            attach_button(app, ui, "maskFloat:attach");
            let on = app.ui.mask_overlay;
            if icon_button(ui, "maskFloat:overlay", Icon::Eye, vec2(24.0, 24.0), on, true, "Show overlay (O)").clicked() {
                app.ui.mask_overlay = !on;
            }
        });
    });
}

/// One row per mask, the picked one's parts under it; scrolls past `max` points.
fn list(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, d: &Arc<DevelopSettings>, max: f32) {
    if d.masks.is_empty() {
        return;
    }
    super::mask_thumbs::update(app, ui.ctx(), photo, d);
    egui::ScrollArea::vertical().id_salt("mask-float-list").max_height(max).auto_shrink([false, true]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        crate::widgets::announce_region(ui, Role::ListBox, crate::i18n::tr("Masks"));
        for (index, m) in d.masks.iter().enumerate() {
            mask_row(app, ui, photo, &d.masks, index);
            if app.session.active_mask == Some(m.id) {
                parts(app, ui, m);
            }
        }
    });
}

fn mask_row(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, masks: &[Mask], index: usize) {
    let Some(m) = masks.get(index) else { return };
    let t = Tokens::get(ui.ctx());
    let sel = app.session.active_mask == Some(m.id);
    // the whole name, wrapped, clear of the eye (and Invert on the picked row)
    let color = if m.visible { t.text } else { t.text_disabled };
    let font = if sel { t.semibold(12.5) } else { t.font(12.5) };
    let width = ui.available_width();
    let room = (width - NAME_LEFT - if sel { 52.0 } else { 28.0 }).max(24.0);
    let name = ui.painter().layout(m.name.clone(), font.clone(), color, room);
    let (r, _) = ui.allocate_exact_size(vec2(width, (name.size().y + 8.0).max(ROW)), Sense::hover());
    let rid = row_id(m.id);
    let resp = ui.interact(r, rid, Sense::click());
    app.mask_list.rows.push(rid);
    announce_selected(&resp, m.name.clone(), sel);
    ui.ctx().accesskit_node_builder(rid, |node| {
        node.set_role(Role::ListBoxOption);
        node.set_selected(sel);
        node.clear_toggled();
    });
    register(ui, format!("maskFloat:mask:{}", m.id), r);
    // (the picked mask is lit in the accent colour and its name is heavier, not marked by colour alone)
    if sel {
        ui.painter().rect(r, 5.0, t.accent.gamma_multiply(0.35), Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 5.0, t.hover.gamma_multiply(0.7));
    }
    if resp.has_focus() {
        crate::widgets::focus_ring(ui.painter(), r, &t);
    }
    mask_thumb(app, ui, photo, m, pos2(r.left() + 4.0 + THUMB.x / 2.0, r.center().y));
    // while renamed, the name is a field in the label's own place; the rest of the row stays
    let name_at = pos2(r.left() + NAME_LEFT, r.center().y - name.size().y / 2.0);
    if app.ui.renaming_mask.as_ref().is_some_and(|(id, _)| *id == m.id) {
        rename_mask(app, ui, masks, m, Rect::from_min_size(name_at, vec2(room, name.size().y)), font);
    } else {
        ui.painter().galley(name_at, name, color);
    }
    // show / hide on hover (and always while hidden)
    if ui.rect_contains_pointer(r) || !m.visible {
        let er = Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(22.0, 22.0));
        register(ui, format!("maskFloat:visible:{}", m.id), er);
        let eye = ui.interact(er, egui::Id::unique(("maskFloatVisible", m.id)), Sense::click());
        announce_selected(&eye, crate::i18n::tr("Show mask"), m.visible);
        let eye = eye.on_hover_text(crate::i18n::tr(if m.visible { "Hide Mask" } else { "Show Mask" }));
        paint(ui.painter(), er.shrink(3.0), if m.visible { Icon::Eye } else { Icon::EyeOff }, if eye.hovered() { t.text } else { t.text_dim });
        if eye.clicked() {
            let _ = app.run("mask.visible", json!({"id": m.id}));
        }
    }
    if sel {
        super::mask_parts::mask_invert_button(app, ui, r, m.id, m.invert);
    }
    if resp.clicked() {
        let _ = app.run("mask.select", json!({"id": m.id}));
    }
    if resp.double_clicked() {
        app.ui.renaming_mask = Some((m.id, m.name.clone()));
    }
    if resp.has_focus() {
        arrows(app, ui.ctx(), masks, index, rid);
    }
    crate::widgets::context_menu(&resp, |ui| super::mask_menus::mask_menu(app, ui, m.id, &m.name, m.visible, index, masks.len()));
}

/// The inline rename field in mask `m`'s row, in the place of its name `label`, while it is being renamed.
fn rename_mask(app: &mut LightcraftApp, ui: &mut egui::Ui, masks: &[Mask], m: &Mask, label: Rect, font: egui::FontId) {
    let Some((renaming, mut name)) = app.ui.renaming_mask.clone().filter(|(r, _)| *r == m.id) else { return };
    let others = masks.iter().filter(|o| o.id != renaming).map(|o| o.name.as_str());
    let verdict = crate::inline_rename::verdict(&name, others);
    let unchanged = name.trim() == m.name;
    let outcome = crate::inline_rename::edit_label(ui, &format!("field:maskRename:{renaming}"), &mut name, label, font, &verdict, unchanged);
    crate::inline_rename::finish_with(app, ui.ctx(), outcome, "mask.rename", json!({"id": renaming}), "name", name, |app, name| {
        app.ui.renaming_mask = name.map(|n| (renaming, n));
    });
}

/// What the mask selects (white on black), fitted in its frame; its kind's icon until that picture is made.
fn mask_thumb(app: &LightcraftApp, ui: &egui::Ui, photo: PhotoId, m: &Mask, center: Pos2) {
    let t = Tokens::get(ui.ctx());
    let frame = Rect::from_center_size(center, THUMB);
    match app.mask_list.thumbs.get(photo, m.id) {
        Some(texture) => {
            let size = texture.size_vec2();
            let scale = (THUMB.x / size.x.max(1.0)).min(THUMB.y / size.y.max(1.0));
            let at = Rect::from_center_size(center, size * scale);
            let tint = Color32::from_white_alpha(if m.visible { 255 } else { 96 });
            ui.painter().image(texture.id(), at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
            ui.painter().rect_stroke(at, 2.0, Stroke::new(1.0, t.divider), egui::StrokeKind::Outside);
        }
        None => {
            let icon = m.components.first().map(|c| kind_label(&c.shape).1).unwrap_or(Icon::Mask);
            ui.painter().rect_filled(frame, 3.0, t.inset);
            paint(ui.painter(), Rect::from_center_size(center, vec2(14.0, 14.0)), icon, t.text_label);
        }
    }
}

/// The colour of a mode's sign badge.
fn mode_color(t: &Tokens, op: MaskOp) -> Color32 {
    match op {
        MaskOp::Add => t.mask_add,
        MaskOp::Subtract => t.mask_subtract,
        MaskOp::Intersect => t.mask_intersect,
    }
}

/// The parts of the picked mask `m`, indented on a guide line: a sign badge, the kind's icon and the name each. A
/// click picks the part (⌘ and ⇧ as in the panel), a double-click renames it, a right-click opens its menu.
fn parts(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask) {
    if m.components.is_empty() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let selected = app.session.active_part();
    let chosen = super::mask_menus::selected_parts(app, m.id, m.components.len());
    let left = ui.max_rect().left();
    let top = ui.cursor().top();
    let mut last_mid = top;
    for (i, c) in m.components.iter().enumerate() {
        let label = lightcraft_engine::cmd::mask_names::submask_name(m, i);
        let sel = selected == Some(i) || chosen.contains(&i);
        let width = ui.available_width();
        let name_left = INDENT + BADGE + 4.0 + PART_THUMB.x + 6.0;
        let color = if sel { t.text } else { t.text_label };
        let name = ui.painter().layout(label.clone(), t.font(12.0), color, (width - name_left - 4.0).max(24.0));
        let (r, resp) = ui.allocate_exact_size(vec2(width, (name.size().y + 6.0).max(PART_ROW)), Sense::click());
        announce_selected(&resp, label.clone(), sel);
        register(ui, format!("maskFloat:part:{i}"), r);
        let body = Rect::from_min_max(pos2(r.left() + INDENT, r.top()), r.max);
        if sel {
            ui.painter().rect_filled(body, 4.0, t.tool_active);
        } else if resp.hovered() {
            ui.painter().rect_filled(body, 4.0, t.hover.gamma_multiply(0.7));
        }
        if resp.has_focus() {
            crate::widgets::focus_ring(ui.painter(), body, &t);
        }
        let op = part_mode(m, i);
        let col = mode_color(&t, op);
        let badge = Rect::from_center_size(pos2(body.left() + 2.0 + BADGE / 2.0, r.center().y), vec2(BADGE, BADGE));
        ui.painter().circle(badge.center(), BADGE / 2.0, col.gamma_multiply(0.22), Stroke::new(1.0, col));
        paint_mode(ui.painter(), badge, op, col);
        let thumb = Rect::from_min_size(pos2(badge.right() + 4.0, r.center().y - PART_THUMB.y / 2.0), PART_THUMB);
        ui.painter().rect_filled(thumb, 2.0, t.inset);
        paint(ui.painter(), Rect::from_center_size(thumb.center(), vec2(11.0, 11.0)), kind_label(&c.shape).1, t.text_label);
        let name_at = pos2(r.left() + name_left, r.center().y - name.size().y / 2.0);
        if renaming_part(app, m, i) {
            rename_field(app, ui, m, i, c, Rect::from_min_size(name_at, vec2((width - name_left - 4.0).max(24.0), name.size().y)), t.font(12.0));
        } else {
            ui.painter().galley(name_at, name, color);
        }
        last_mid = r.center().y;
        if resp.clicked() {
            let mods = ui.input(|input| input.modifiers);
            click_part(app, m, i, mods);
        }
        if resp.double_clicked() {
            app.ui.renaming_component = Some((m.id, i, label.clone()));
        }
        crate::widgets::context_menu(&resp, |ui| {
            let chosen = super::mask_menus::selected_parts(app, m.id, m.components.len());
            let targets = if chosen.contains(&i) { chosen } else { vec![i] };
            super::mask_menus::part_menu(app, ui, m, &targets);
        });
    }
    // the guide line, from the mask's row down to the last part
    let x = left + GUIDE;
    ui.painter().line_segment([pos2(x, top), pos2(x, last_mid)], Stroke::new(1.0, t.divider));
    ui.add_space(2.0);
}

/// The small size of the Add, Subtract and Intersect labels, the icon beside each, and the gap between them.
const OP_FONT: f32 = 11.0;
const OP_ICON: f32 = 14.0;
const OP_GAP: f32 = 4.0;

/// What the three buttons show, the same for all so they match: icon and label, the label alone when the pair does
/// not fit, the icon alone when no label does (the label is then the button's name and hover text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::panels) enum OpShow {
    Both,
    Label,
    Icon,
}

/// Each translated label on one line at the small size, and what fits a button `w` wide.
pub(in crate::panels) fn op_layout(ctx: &egui::Context, labels: [&str; 3], w: f32) -> (OpShow, Vec<Arc<egui::Galley>>) {
    let t = Tokens::get(ctx);
    let painter = ctx.layer_painter(egui::LayerId::background());
    let gs: Vec<_> = labels.iter().map(|l| painter.layout_no_wrap(crate::i18n::tr(l).to_string(), t.font(OP_FONT), t.text)).collect();
    let widest = gs.iter().map(|g| g.size().x).fold(0.0, f32::max);
    let show = if OP_ICON + OP_GAP + widest + 8.0 <= w {
        OpShow::Both
    } else if widest + 8.0 <= w {
        OpShow::Label
    } else {
        OpShow::Icon
    };
    (show, gs)
}

/// Add, Subtract and Intersect for the picked mask (each opens the menu of kinds), and Create New Mask under them.
fn bottom(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    ui.add_space(4.0);
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0.0, t.divider);
    ui.add_space(4.0);
    let mask = app.session.active_mask.filter(|id| d.masks.iter().any(|m| m.id == *id));
    let ops = [(MaskOp::Add, "Add"), (MaskOp::Subtract, "Subtract"), (MaskOp::Intersect, "Intersect")];
    let gap = 4.0;
    let w = (ui.available_width() - 2.0 * gap) / 3.0;
    // one line each, at the small size; a narrow bar drops the icons, then the labels
    let (show, labels) = op_layout(ui.ctx(), ["Add", "Subtract", "Intersect"], w);
    let h = labels.iter().map(|g| g.size().y).fold(OP_ICON, f32::max) + 10.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for ((op, label), g) in ops.iter().zip(&labels) {
            let (r, resp) = ui.allocate_exact_size(vec2(w, h), if mask.is_some() { Sense::click() } else { Sense::hover() });
            register(ui, format!("maskFloat:{}", super::mask_parts::op_name(*op)), r);
            crate::widgets::announce(&resp, crate::i18n::tr(label));
            let on = mask.is_some();
            let fill = if on && resp.hovered() { t.hover } else { t.button };
            ui.painter().rect(r, 4.0, fill, Stroke::new(1.0, t.button_border), egui::StrokeKind::Inside);
            let col = if on { mode_color(&t, *op) } else { t.text_disabled };
            // the icon and the label, as one group centred in the button both ways
            let icon_w = if show == OpShow::Label { 0.0 } else { OP_ICON };
            let text_w = if show == OpShow::Icon { 0.0 } else { g.size().x };
            let gap = if icon_w > 0.0 && text_w > 0.0 { OP_GAP } else { 0.0 };
            let left = r.center().x - (icon_w + gap + text_w) / 2.0;
            if show != OpShow::Label {
                let icon = Rect::from_min_size(pos2(left, r.center().y - OP_ICON / 2.0), vec2(OP_ICON, OP_ICON));
                paint_mode(ui.painter(), icon, *op, col);
            }
            if show != OpShow::Icon {
                let at = pos2(left + icon_w + gap, r.center().y - g.size().y / 2.0);
                ui.painter().galley(at, g.clone(), if on { t.text } else { t.text_disabled });
            }
            let tip = match op {
                MaskOp::Add => "Add to Mask",
                MaskOp::Subtract => "Subtract from Mask",
                MaskOp::Intersect => "Intersect Mask with",
            };
            let resp = resp.on_hover_text(crate::i18n::tr(if on { tip } else { "Pick a mask first" }));
            if let Some(mask) = mask {
                egui::Popup::menu(&resp).show(|ui| super::mask_menus::kinds_menu(app, ui, mask, *op));
            }
        }
    });
    ui.add_space(6.0);
    let resp = crate::widgets::button::Button::new("Create New Mask").primary().min_width(ui.available_width()).widget("maskFloat:new").show(ui);
    egui::Popup::menu(&resp).show(|ui| {
        for (g, group) in super::mask_menus::GROUPS.iter().enumerate() {
            if g > 0 {
                ui.separator();
            }
            for (kind, label) in group.iter() {
                let b = ui.button(menu_label(label));
                register(ui, format!("maskFloat:new:{kind}"), b.rect);
                if b.clicked() {
                    if let Some(photo) = app.session.active() {
                        super::super::masking::new_mask(app, ui.ctx(), photo, kind, true);
                    }
                    ui.close();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_stays_inside_the_photo_area_wherever_it_was_put() {
        let canvas = Rect::from_min_size(pos2(100.0, 50.0), vec2(800.0, 600.0));
        for at in [None, Some([-5000.0, -300.0]), Some([400.0, 9000.0]), Some([-120.0, 80.0])] {
            let corner = canvas.right_top() + place(canvas, at, None);
            assert!(corner.x - WIDTH >= canvas.left() && corner.x <= canvas.right(), "{at:?}: {corner:?}");
            assert!(corner.y >= canvas.top() && corner.y <= canvas.bottom() - KEEP, "{at:?}: {corner:?}");
        }
        // the camera-preview label at the corner pushes the card under it
        let badge = Rect::from_min_size(pos2(800.0, 58.0), vec2(90.0, 18.0));
        assert!(canvas.top() + place(canvas, None, Some(badge)).y > badge.bottom());
    }

    #[test]
    fn the_op_buttons_keep_labels_on_one_line_and_drop_icons_then_labels_as_the_card_narrows() {
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::theme::font_definitions(lightcraft_engine::CRAFT_FONTS));
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        let names = ["Add", "Subtract", "Intersect"];
        let button = |card: f32| (card - 2.0 * f32::from(PAD) - 8.0) / 3.0;
        let (show, gs) = op_layout(&ctx, names, button(WIDTH));
        assert_eq!(show, OpShow::Both);
        assert!(gs.iter().all(|g| g.rows.len() == 1), "one line each at the default width");
        let narrower = |s: OpShow| (150..WIDTH as i32).rev().find(|c| op_layout(&ctx, names, button(*c as f32)).0 == s);
        let label_only = narrower(OpShow::Label).expect("a width that drops the icons");
        let icon_only = narrower(OpShow::Icon).expect("a width that drops the labels");
        assert!(icon_only < label_only && label_only < WIDTH as i32);
    }
}
