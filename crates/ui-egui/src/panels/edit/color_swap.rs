//! Fork (issue #460, `fork/color-swap.md`): the Recolor section of the Edit panel. Each entry is a card: its name, its
//! on / off switch, move and remove buttons; the colour to replace and the colour it becomes (a swatch with the
//! colour picker, an eyedropper, a `#rrggbb` field each); Range and Intensity; and, folded under More, the range's hue,
//! saturation and lightness widths, Edge Softness, Keep Lightness and the Area (the whole photo or an oval drawn on it,
//! `detail::color_swap_area`). Every change goes through a `colorSwap.*` command or `develop.set`, so an automation client does everything a person does here.
//!
//! Holding ⌥ over an entry's From colour or Range, or over the photo, draws what that entry reaches over the photo
//! (`Overlay::ColorSwapRange`); the Before button draws the photo without the entry (`Overlay::ColorSwapBefore`).

use egui::{Align, Color32, CornerRadius, Layout, Rect, Sense, Stroke, StrokeKind, UiBuilder, pos2, vec2};
use lightcraft_develop::color_swap::{ColorSwap, MAX_SWAPS};
use lightcraft_develop::{DevelopSettings, controls};
use lightcraft_pipeline::recolor::{parse_hex, to_hex};
use serde_json::json;

use super::sliders::apply_slider_out;
use crate::LightcraftApp;
use crate::i18n::tr;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::{icon_button, register, slider, text_button};

/// The on-canvas tool that adds an entry from a click on the photo (`colorSwap.pick` with no entry).
pub const ADD_TOOL: &str = "colorSwapAdd";

/// Which colour of an entry an eyedropper sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    From,
    To,
}

impl Side {
    fn key(self) -> &'static str {
        match self {
            Side::From => "from",
            Side::To => "to",
        }
    }
}

/// The on-canvas tool of entry `i`'s eyedropper (`colorSwapPick:<i>:from`).
pub fn pick_tool(i: usize, side: Side) -> String {
    format!("colorSwapPick:{i}:{}", side.key())
}

/// What an on-canvas tool name asks for: the entry (`None`: add one) and the side. `None` when it is not a Recolor
/// eyedropper.
pub fn pick_target(tool: &str) -> Option<(Option<usize>, Side)> {
    if tool == ADD_TOOL {
        return Some((None, Side::From));
    }
    let mut it = tool.strip_prefix("colorSwapPick:")?.split(':');
    let i: usize = it.next()?.parse().ok()?;
    let side = match it.next()? {
        "from" => Side::From,
        "to" => Side::To,
        _ => return None,
    };
    Some((Some(i), side))
}

/// Width of a colour's swatch, and of its eyedropper.
const SWATCH: [f32; 2] = [46.0, 28.0];
const DROPPER: f32 = 28.0;

/// The entry's name as the panel shows it: its own, or "Recolor n" for place `i` (0-based).
fn display_name(i: usize, e: &ColorSwap) -> String {
    if e.name.trim().is_empty() { crate::i18n::tr_format!("Recolor {n}", n = (i + 1).to_string()) } else { e.name.clone() }
}

pub(super) fn color_swap(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let n = d.color_swaps.len();
    if app.ui.color_swap >= n && n > 0 {
        app.ui.color_swap = n - 1;
    }
    let full = n >= MAX_SWAPS;
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 8, bottom: 4 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if text_button(ui, "colorSwapAdd", "Add Recolor", false).clicked()
                && !full
                && let Ok(r) = app.run("colorSwap.add", json!({}))
            {
                app.ui.color_swap = r["index"].as_u64().unwrap_or(0) as usize;
            }
            let active = app.ui.tool == ADD_TOOL;
            if icon_button(ui, "colorSwapAddPicker", Icon::Picker, vec2(26.0, 26.0), active, !full, "Click a color on the photo to add a swap for it")
                .clicked()
            {
                app.ui.tool = if active { String::new() } else { ADD_TOOL.into() };
            }
            if full {
                ui.label(
                    egui::RichText::new(crate::i18n::tr_format!("At most {n} swaps", n = MAX_SWAPS.to_string())).font(t.font(11.5)).color(t.text_dim),
                );
            }
        });
    });
    if n == 0 {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 2, bottom: 8 }).show(ui, |ui| {
            let r = ui.add(
                egui::Label::new(
                    egui::RichText::new(tr(
                        "Add a swap, then choose the color to replace and the color it becomes. Hold ⌥ over the photo to see what a swap reaches.",
                    ))
                    .font(t.font(12.0))
                    .color(t.text_dim),
                )
                .wrap(),
            );
            register(ui, "label:colorSwapEmpty", r.rect);
        });
        return;
    }
    // (the last frame's rectangles of the entries: where a dragged header may drop)
    let rects_id = egui::Id::unique("lc-colorswap-rects");
    let prev: Vec<Rect> = ui.data(|data| data.get_temp(rects_id)).unwrap_or_default();
    let mut rects = Vec::with_capacity(n);
    for (i, e) in d.color_swaps.iter().enumerate() {
        rects.push(entry(app, ui, d, i, e, &prev));
        if i + 1 < n {
            crate::widgets::divider(ui);
        }
    }
    drop_line(ui, &prev);
    ui.data_mut(|data| data.insert_temp(rects_id, rects));
}

/// The key under which entry `i`'s folded state is kept in the UI state (`foldedSections`).
fn fold_key(i: usize) -> String {
    format!("colorSwap:{i}")
}

/// Moves the keys `<prefix><i>` of a list (folded sections, open flyouts) with entry `from`: to place `to`, or dropped when
/// it is removed (`to` `None`).
fn remap_keys(keys: &mut Vec<String>, prefix: &str, n: usize, from: usize, to: Option<usize>) {
    let mut flags: Vec<bool> = (0..n).map(|i| keys.iter().any(|k| *k == format!("{prefix}{i}"))).collect();
    if from < flags.len() {
        let f = flags.remove(from);
        if let Some(to) = to {
            flags.insert(to.min(flags.len()), f);
        }
    }
    keys.retain(|k| !k.starts_with(prefix));
    keys.extend(flags.iter().enumerate().filter(|(_, f)| **f).map(|(i, _)| format!("{prefix}{i}")));
}

/// The entry in use after entry `from` moved to place `to` (or was removed, `to` `None`): it stays the same entry.
fn shifted_active(a: usize, from: usize, to: Option<usize>) -> usize {
    match to {
        Some(t) if a == from => t,
        Some(t) if from < a && a <= t => a - 1,
        Some(t) if t <= a && a < from => a + 1,
        None if a > from => a - 1,
        _ => a,
    }
}

/// Entry `from` moved to place `to` (or removed, `to` `None`): its folded state, its More state and the entry in use follow it.
fn remap_folded(app: &mut LightcraftApp, n: usize, from: usize, to: Option<usize>) {
    remap_keys(&mut app.ui.folded_sections, "colorSwap:", n, from, to);
    remap_keys(&mut app.ui.open_flyouts, "colorSwapMore:", n, from, to);
    app.ui.color_swap = shifted_active(app.ui.color_swap, from, to);
}

/// Moves entry `i` to place `to` by the registered command; true when it moved.
fn move_entry(app: &mut LightcraftApp, n: usize, i: usize, to: usize) -> bool {
    if to == i || to >= n || app.run("colorSwap.move", json!({"index": i, "to": to})).is_err() {
        return false;
    }
    remap_folded(app, n, i, Some(to));
    true
}

/// Where a header dragged to height `y` would land: the slot (0 = above the first entry, `n` = below the last).
fn slot_at(rects: &[Rect], y: f32) -> usize {
    rects.iter().take_while(|r| r.center().y < y).count()
}

/// The place entry `i` takes when dropped in slot `slot`.
fn place_of(i: usize, slot: usize) -> usize {
    if slot > i { slot - 1 } else { slot }
}

/// While a header is dragged: the line where it would drop.
fn drop_line(ui: &mut egui::Ui, rects: &[Rect]) {
    if ui.data(|d| d.get_temp::<usize>(egui::Id::unique("lc-colorswap-drag"))).is_none() {
        return;
    }
    let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) else { return };
    let (Some(first), Some(last)) = (rects.first(), rects.last()) else { return };
    let slot = slot_at(rects, pointer.y);
    let y = if slot == 0 { first.top() } else { rects[slot - 1].bottom() };
    let t = Tokens::get(ui.ctx());
    let line = Rect::from_min_max(pos2(first.left() + 12.0, y - 1.0), pos2(last.right() - 12.0, y + 1.0));
    ui.painter().rect_filled(line, CornerRadius::same(1), t.pick);
    register(ui, "colorSwapDrop", line);
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
}

/// One entry, as wide as the panel: its header (a click folds it, a drag moves it), then its colours and sliders.
/// Returns its rectangle.
fn entry(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, i: usize, e: &ColorSwap, prev: &[Rect]) -> Rect {
    let n = d.color_swaps.len();
    let folded = app.ui.section_folded(&fold_key(i));
    let inner = egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 6, bottom: 6 }).show(ui, |ui| {
        // (each entry repeats the same sliders: its own scope, so their widget ids differ)
        crate::widgets::in_repeated_row(ui, i, |ui| {
            header(app, ui, i, n, e, folded, prev);
            if !folded {
                ui.add_space(8.0);
                colours(app, ui, i, e);
                ui.add_space(6.0);
                sliders(app, ui, d, i);
                more(app, ui, d, i, e);
            }
        });
    });
    let rect = inner.response.rect;
    register(ui, format!("colorSwapEntry:{i}"), rect);
    // a press anywhere on the entry makes it the one in use (the one ⌥ over the photo shows)
    if ui.rect_contains_pointer(rect) && ui.input(|inp| inp.pointer.any_pressed()) {
        app.ui.color_swap = i;
    }
    rect
}

/// The header row: the disclosure arrow, the name, the on / off switch and Remove. A click anywhere on the row folds the
/// entry, a drag anywhere moves it (`colorSwap.move`), a double-click on the name or Rename in the right-click menu
/// renames it (F2 with the row focused too); with the row focused Space or Enter folds it and ⌥↑ / ⌥↓ moves it.
fn header(app: &mut LightcraftApp, ui: &mut egui::Ui, i: usize, n: usize, e: &ColorSwap, folded: bool, prev: &[Rect]) {
    use egui::{Key, Modifiers};
    let t = Tokens::get(ui.ctx());
    let name_w = (ui.available_width() - 20.0 - 38.0 - 24.0 - 12.0).max(60.0);
    // (the name wraps: never cut off)
    let shown = display_name(i, e);
    let galley = ui.painter().layout(shown.clone(), t.semibold(13.0), t.text, name_w);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), (galley.size().y + 12.0).max(28.0)), Sense::hover());
    // (made before the widgets on it, so the switch and Remove are above it and keep their own clicks)
    let resp = ui.interact(rect, ui.scope_id().with("colorSwapHeader"), Sense::click_and_drag());
    crate::widgets::announce_disclosure(&resp, true, !folded, &shown);
    register(ui, format!("colorSwapHeader:{i}"), rect);
    let name_rect = Rect::from_min_size(pos2(rect.left() + 20.0, rect.top()), vec2(name_w, rect.height()));
    let focus_key = egui::Id::unique("lc-colorswap-focus");
    if ui.data(|d| d.get_temp::<usize>(focus_key)) == Some(i) {
        ui.data_mut(|d| d.remove::<usize>(focus_key));
        resp.request_focus();
    }
    let drag_key = egui::Id::unique("lc-colorswap-drag");
    let dragging = ui.data(|d| d.get_temp::<usize>(drag_key)) == Some(i);
    // renaming: the frame it began in, while the name is a text field
    let rename_key = egui::Id::unique("lc-colorswap-rename");
    let now = ui.ctx().cumulative_frame_nr();
    // a click on the name folds only once a double-click can no longer follow, so a double-click renames without
    // folding; a click elsewhere on the row (or Space / Enter) folds at once
    let fold_key_pending = egui::Id::unique("lc-colorswap-fold-later").with(i);
    let on_name = ui.input(|inp| inp.pointer.any_released() && inp.pointer.interact_pos().is_some_and(|q| name_rect.contains(q)));
    let double_on_name = resp.double_clicked() && on_name;
    let begin_rename = |ui: &egui::Ui| {
        ui.data_mut(|d| {
            d.insert_temp(rename_key, (i, now));
            d.remove::<f64>(fold_key_pending);
        });
    };
    if double_on_name || (resp.has_focus() && ui.input(|inp| inp.key_pressed(Key::F2))) {
        begin_rename(ui);
    }
    let renaming = ui.data(|d| d.get_temp::<(usize, u64)>(rename_key)).filter(|(r, _)| *r == i);
    let p = ui.painter();
    if dragging || resp.hovered() {
        p.rect_filled(rect, CornerRadius::same(4), t.hover.gamma_multiply(if dragging { 0.9 } else { 0.5 }));
    }
    if app.ui.color_swap == i {
        p.rect_filled(Rect::from_min_size(pos2(rect.left() - 12.0, rect.top() + 4.0), vec2(3.0, rect.height() - 8.0)), CornerRadius::same(1), t.pick);
    }
    paint(
        p,
        Rect::from_center_size(pos2(rect.left() + 9.0, rect.center().y), vec2(16.0, 16.0)),
        if folded { Icon::ChevronRight } else { Icon::ChevronDown },
        t.text_label,
    );
    if renaming.is_none() {
        let at = pos2(name_rect.left(), name_rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(at, galley, t.text);
    }
    if resp.has_focus() {
        crate::widgets::focus_ring(ui.painter(), rect, &t);
    }
    ui.scope_builder(UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(20.0);
        if let Some((_, since)) = renaming {
            let draft = egui::Id::unique("lc-colorswap-name").with(i);
            // (the edit begins on the frame after: egui takes the focus away from a field on the frame of a click)
            let first = now == since + 1;
            let mut text = ui.data(|d| d.get_temp::<String>(draft)).unwrap_or_else(|| e.name.clone());
            let widget = format!("field:colorSwapName:{i}");
            let field = crate::text_field::TextField::singleline(&widget, &mut text)
                .width(name_w)
                .hint(shown.clone())
                .font(t.semibold(13.0))
                .select_on_focus(true)
                .begin_edit(first)
                .show(ui);
            // (not over in the frame it began in: the field takes focus then)
            if field.ending.is_some() || (!field.editing && now > since + 1) {
                ui.data_mut(|d| {
                    d.remove::<String>(draft);
                    d.remove::<(usize, u64)>(rename_key);
                });
                if field.committed() && text.trim() != e.name.trim() {
                    let _ = app.run("colorSwap.set", json!({"index": i, "name": text.trim()}));
                }
            } else {
                ui.data_mut(|d| d.insert_temp(draft, text.clone()));
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icon_button(ui, &format!("colorSwapRemove:{i}"), Icon::Close, vec2(24.0, 24.0), false, true, "Remove Recolor").clicked()
                && app.run("colorSwap.remove", json!({"index": i})).is_ok()
            {
                remap_folded(app, n, i, None);
            }
            if switch(ui, &format!("colorSwapOn:{i}"), e.on, &crate::i18n::tr_format!("{name} on", name = display_name(i, e))).clicked() {
                let _ = app.run("colorSwap.set", json!({"index": i, "on": !e.on}));
            }
        });
    });
    // a click (or Space / Enter with the row focused) folds or unfolds; on the name, after the double-click delay
    let time = ui.input(|inp| inp.time);
    if resp.clicked() && !resp.double_clicked() {
        if on_name {
            let delay = ui.ctx().options(|o| o.input_options.max_double_click_delay);
            ui.data_mut(|d| d.insert_temp(fold_key_pending, time + delay));
            ui.ctx().request_repaint_after_secs(delay as f32);
        } else {
            app.ui.toggle_folded(&fold_key(i));
        }
    }
    if let Some(at) = ui.data(|d| d.get_temp::<f64>(fold_key_pending)) {
        if time >= at {
            ui.data_mut(|d| d.remove::<f64>(fold_key_pending));
            app.ui.toggle_folded(&fold_key(i));
        } else {
            ui.ctx().request_repaint_after_secs((at - time) as f32);
        }
    }
    // the right-click menu: Rename
    crate::widgets::context_menu(&resp, |ui| {
        let item = ui.button(tr("Rename…"));
        register(ui, format!("menu:colorSwapRename:{i}"), item.rect);
        if item.clicked() {
            begin_rename(ui);
            ui.close();
        }
    });
    // a drag moves: released where the line showed; the focus goes with the entry
    if resp.drag_started() {
        ui.data_mut(|d| d.insert_temp(drag_key, i));
        app.ui.color_swap = i;
    }
    if resp.drag_stopped() {
        ui.data_mut(|d| d.remove::<usize>(drag_key));
        if prev.len() == n
            && let Some(pointer) = ui.input(|inp| inp.pointer.interact_pos())
        {
            let to = place_of(i, slot_at(prev, pointer.y));
            if move_entry(app, n, i, to) {
                ui.data_mut(|d| d.insert_temp(focus_key, to));
            }
        }
    }
    // ⌥↑ / ⌥↓ with the row focused move it (and the focus goes with it)
    if resp.has_focus() {
        let up = ui.input_mut(|inp| inp.consume_key(Modifiers::ALT, Key::ArrowUp));
        let down = ui.input_mut(|inp| inp.consume_key(Modifiers::ALT, Key::ArrowDown));
        let to = if up {
            i.checked_sub(1)
        } else if down {
            Some(i + 1)
        } else {
            None
        };
        if let Some(to) = to
            && move_entry(app, n, i, to)
        {
            ui.data_mut(|d| d.insert_temp(focus_key, to));
        }
    }
}

/// A switch, blue and to the right while on.
fn switch(ui: &mut egui::Ui, id: &str, on: bool, label: &str) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(38.0, 22.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, true, on, label));
    register(ui, format!("switch:{id}"), r);
    let t_on = ui.ctx().animate_bool_with_time(resp.id, on, 0.12);
    let track = crate::widgets::lerp(t.button, t.accent, t_on);
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(11), track);
    let x = r.left() + 11.0 + t_on * (r.width() - 22.0);
    p.circle_filled(pos2(x, r.center().y), 8.5, t.thumb);
    if resp.hovered() {
        p.rect_stroke(r, CornerRadius::same(11), Stroke::new(1.0, t.text_dim), StrokeKind::Inside);
    }
    if resp.has_focus() {
        crate::widgets::focus_ring(ui.painter(), r, &t);
    }
    resp.on_hover_text(tr(if on { "Turn Swap Off" } else { "Turn Swap On" }))
}

/// The two colours: swatch and eyedropper, with a `#rrggbb` field under each swatch.
fn colours(app: &mut LightcraftApp, ui: &mut egui::Ui, i: usize, e: &ColorSwap) {
    let t = Tokens::get(ui.ctx());
    let group_w = SWATCH[0] + 4.0 + DROPPER;
    let width = ui.available_width();
    let h = SWATCH[1] + 4.0 + 24.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let left = Rect::from_min_size(rect.min, vec2(group_w, h));
    let right = Rect::from_min_size(pos2(rect.right() - group_w, rect.top()), vec2(group_w, h));
    ui.painter().text(pos2(rect.center().x, rect.top() + SWATCH[1] / 2.0), egui::Align2::CENTER_CENTER, tr("to"), t.font(13.0), t.text_dim);
    for (r, side, colour) in [(left, Side::From, e.from), (right, Side::To, e.to)] {
        ui.scope_builder(UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Min)), |ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                swatch(app, ui, i, side, colour);
                let tool = pick_tool(i, side);
                let active = app.ui.tool == tool;
                let tip = if side == Side::From { "Pick the Color to Replace from the Photo" } else { "Pick the New Color from the Photo" };
                if icon_button(ui, &format!("colorSwapPicker:{i}:{}", side.key()), Icon::Picker, vec2(DROPPER, DROPPER), active, true, tip).clicked()
                {
                    app.ui.tool = if active { String::new() } else { tool };
                }
            });
            hex_field(app, ui, i, side, colour);
        });
    }
    // ⌥ over the From colour shows what the entry reaches
    peek_over(app, ui, i, left);
}

/// The colour swatch with egui's colour picker; a drag in the picker is one undo step. An unset colour is a white
/// swatch with a red slash.
fn swatch(app: &mut LightcraftApp, ui: &mut egui::Ui, i: usize, side: Side, colour: Option<[f64; 3]>) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(SWATCH[0], SWATCH[1]), Sense::click());
    let name = format!("{} {}", tr(if side == Side::From { "Color to Replace" } else { "New Color" }), i + 1);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ColorWell, true, &name));
    register(ui, format!("colorSwapSwatch:{i}:{}", side.key()), r);
    let rounding = CornerRadius::same(5);
    let p = ui.painter();
    match colour {
        Some(c) => {
            let [r8, g8, b8] = c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
            p.rect_filled(r, rounding, Color32::from_rgb(r8, g8, b8));
        }
        None => {
            p.rect_filled(r, rounding, t.thumb);
            p.line_segment([r.left_bottom() + vec2(3.0, -3.0), r.right_top() + vec2(-3.0, 3.0)], Stroke::new(1.5, t.reject));
        }
    }
    p.rect_stroke(r, rounding, Stroke::new(1.0, if resp.hovered() { t.text_dim } else { t.button_border }), StrokeKind::Inside);
    if resp.has_focus() {
        crate::widgets::focus_ring(ui.painter(), r, &t);
    }
    let resp = resp.on_hover_text(tr(if side == Side::From { "Color to Replace" } else { "New Color" }));
    let before = colour.map_or([255u8; 3], |c| c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
    let mut picked = Color32::from_rgb(before[0], before[1], before[2]);
    let mut changed = false;
    egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.spacing_mut().slider_width = 240.0;
        changed = egui::color_picker::color_picker_color32(ui, &mut picked, egui::color_picker::Alpha::Opaque);
    });
    let held = egui::Id::unique("lc-colorswap-picking").with((i, side.key()));
    let picking = ui.data(|d| d.get_temp::<bool>(held)).unwrap_or(false);
    if changed {
        if !picking {
            let _ = app.run("develop.beginInteraction", json!({"label": "Recolor"}));
            ui.data_mut(|d| d.insert_temp(held, true));
        }
        let hex = to_hex([picked.r(), picked.g(), picked.b()].map(|v| f64::from(v) / 255.0));
        let _ = app.run("colorSwap.set", json!({"index": i, side.key(): hex}));
    } else if picking && !ui.input(|inp| inp.pointer.any_down()) {
        let _ = app.run("develop.endInteraction", json!({}));
        ui.data_mut(|d| d.remove::<bool>(held));
    }
}

/// The colour as `#rrggbb`, editable; Return or leaving the field sets it, a bad value is refused, an empty one clears it.
fn hex_field(app: &mut LightcraftApp, ui: &mut egui::Ui, i: usize, side: Side, colour: Option<[f64; 3]>) {
    let draft = egui::Id::unique("lc-colorswap-hex").with((i, side.key()));
    let current = colour.map(to_hex).unwrap_or_default();
    let mut text = ui.data(|d| d.get_temp::<String>(draft)).unwrap_or_else(|| current.clone());
    let widget = format!("field:colorSwapHex:{i}:{}", side.key());
    let t = Tokens::get(ui.ctx());
    let field = crate::text_field::TextField::singleline(&widget, &mut text)
        .width(SWATCH[0] + 4.0 + DROPPER)
        .hint("#rrggbb")
        .font(t.font(12.0))
        .select_on_focus(true)
        .show(ui);
    if field.ending.is_some() || !field.editing {
        ui.data_mut(|d| d.remove::<String>(draft));
        if field.committed() && text.trim() != current {
            if text.trim().is_empty() {
                let _ = app.run("colorSwap.set", json!({"index": i, side.key(): null}));
            } else if let Some(c) = parse_hex(&text) {
                let _ = app.run("colorSwap.set", json!({"index": i, side.key(): to_hex(c)}));
            } else {
                app.toast(ui.ctx(), tr("Enter a color as #rrggbb"));
            }
        }
    } else {
        ui.data_mut(|d| d.insert_temp(draft, text.clone()));
    }
}

/// Range and Intensity.
fn sliders(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, i: usize) {
    // ⌥ over Range, or dragging it, shows what the entry reaches
    let top = ui.cursor().top();
    control(app, ui, d, i, "range");
    let rect = Rect::from_min_max(pos2(ui.max_rect().left(), top), pos2(ui.max_rect().right(), ui.cursor().top()));
    peek_over(app, ui, i, rect);
    if range_dragging(ui, i) {
        peek(app, ui, i);
    }
    control(app, ui, d, i, "intensity");
}

/// An entry's slider `field`; a drag of Range, a width or Edge Softness is noted for the ⌥ view.
fn control(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, i: usize, field: &str) {
    let id = format!("colorSwap.{i}.{field}");
    let Some(spec) = controls::find(&id) else { return };
    let v = controls::get(d, &id).unwrap_or(spec.default);
    let out = slider(ui, spec, v, true, None);
    if field != "intensity" {
        let key = egui::Id::unique("lc-colorswap-range-drag").with(i);
        if out.drag_started && !out.reset {
            ui.data_mut(|data| data.insert_temp(key, true));
        }
        if out.drag_stopped || out.reset {
            ui.data_mut(|data| data.remove::<bool>(key));
        }
    }
    apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": id, "value": v})));
}

fn range_dragging(ui: &egui::Ui, i: usize) -> bool {
    ui.data(|d| d.get_temp::<bool>(egui::Id::unique("lc-colorswap-range-drag").with(i))).unwrap_or(false)
}

/// ⌥ is held and the pointer is on `rect`: entry `i`'s range is asked for.
fn peek_over(app: &mut LightcraftApp, ui: &egui::Ui, i: usize, rect: Rect) {
    if ui.rect_contains_pointer(rect) {
        peek(app, ui, i);
    }
}

fn peek(app: &mut LightcraftApp, ui: &egui::Ui, i: usize) {
    if app.ui.alt_held {
        app.ui.color_swap_peek = Some((i, ui.ctx().cumulative_frame_nr()));
    }
}

/// The footer (More, Before) and the folded part: the range's three widths, Edge Softness, Keep Lightness and the
/// Area.
fn more(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, i: usize, e: &ColorSwap) {
    let t = Tokens::get(ui.ctx());
    let key = format!("colorSwapMore:{i}");
    let open = app.ui.flyout_open(&key);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (r, resp) = ui.allocate_exact_size(vec2(60.0, 24.0), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr("More")));
        register(ui, format!("button:{key}"), r);
        let p = ui.painter();
        let chevron = if open { Icon::ChevronDown } else { Icon::ChevronRight };
        paint(p, Rect::from_center_size(pos2(r.left() + 8.0, r.center().y), vec2(14.0, 14.0)), chevron, t.text_label);
        let colour = if resp.hovered() { t.text } else { t.text_label };
        p.text(pos2(r.left() + 20.0, r.center().y), egui::Align2::LEFT_CENTER, tr("More"), t.font(12.0), colour);
        if resp.has_focus() {
            crate::widgets::focus_ring(ui.painter(), r, &t);
        }
        if resp.clicked() {
            app.ui.toggle_flyout(&key);
        }
        // hold to see the photo without this swap
        let before = icon_button(
            ui,
            &format!("colorSwapBefore:{i}"),
            Icon::BeforeAfter,
            vec2(24.0, 24.0),
            false,
            true,
            "Hold to see the photo without this swap",
        );
        if before.is_pointer_button_down_on() {
            app.ui.color_swap_before = Some(i);
        } else if app.ui.color_swap_before == Some(i) {
            app.ui.color_swap_before = None;
        }
    });
    if !open {
        return;
    }
    // (the widths and Edge Softness change the range: ⌥ over them, or while dragging them, shows it too)
    for field in ["hueRange", "satRange", "lumRange", "softness"] {
        let top = ui.cursor().top();
        control(app, ui, d, i, field);
        let rect = Rect::from_min_max(pos2(ui.max_rect().left(), top), pos2(ui.max_rect().right(), ui.cursor().top()));
        peek_over(app, ui, i, rect);
    }
    if range_dragging(ui, i) {
        peek(app, ui, i);
    }
    let mut keep = e.keep_lightness;
    let label = tr("Keep Lightness");
    let r = ui.checkbox(&mut keep, label).on_hover_text(crate::control_help::develop_hover_text("colorSwap.keepLightness", label));
    register(ui, format!("check:colorSwap.keepLightness.{i}"), r.rect);
    if r.changed() {
        let _ = app.run("colorSwap.set", json!({"index": i, "keepLightness": keep}));
    }
    area(app, ui, i, e);
}

/// Area Feather: not a develop control (the area is not a slider's), so it goes through `colorSwap.set`.
const AREA_FEATHER: controls::ControlSpec = controls::ControlSpec {
    id: "colorSwap.areaFeather",
    label: "Feather",
    section: controls::Section::ColorSwap,
    min: 0.0,
    max: 100.0,
    default: 50.0,
    step: 1.0,
    decimals: 0,
    track: controls::Track::Plain,
};

/// Issue #481: where the entry works, the whole photo or an oval drawn on it (`detail::color_swap_area`), and the
/// oval's feather.
fn area(app: &mut LightcraftApp, ui: &mut egui::Ui, i: usize, e: &ColorSwap) {
    let t = Tokens::get(ui.ctx());
    let mut radial = e.area.is_some();
    let changed = ui
        .horizontal(|ui| {
            ui.label(egui::RichText::new(tr("Area")).size(12.0).color(t.text_label));
            crate::dialogs::settings::choices(ui, &format!("colorSwap.area.{i}"), &[(false, "Whole Photo"), (true, "Radial")], &mut radial)
        })
        .inner;
    if changed {
        // (an empty area is an oval centred on the photo)
        let area = if radial { json!({}) } else { serde_json::Value::Null };
        if let Err(err) = app.run("colorSwap.set", json!({"index": i, "area": area})) {
            app.toast(ui.ctx(), err);
        }
    }
    if let Some(a) = e.area {
        let out = slider(ui, &AREA_FEATHER, a.feather, true, None);
        apply_slider_out(app, &AREA_FEATHER, out, |app, v| app.run("colorSwap.set", json!({"index": i, "area": {"feather": v}})));
    }
}

/// ⌥ over the photo: the entry in use is asked for (the photo's own hover; the panel sets it for its controls).
pub(crate) fn hover(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response) {
    if app.ui.right == crate::state::RightPanel::Edit && app.ui.alt_held && resp.hovered() {
        app.ui.color_swap_peek = Some((app.ui.color_swap, ui.ctx().cumulative_frame_nr()));
    }
}

/// The overlay Recolor asks the loupe for: the Before button's, or the range of the entry ⌥ is over this frame (or
/// the last: the panel and the photo are drawn in either order). Only an entry with a From colour has a range.
pub(crate) fn overlay(app: &LightcraftApp, d: &DevelopSettings, frame: u64) -> Option<lightcraft_pipeline::Overlay> {
    use lightcraft_pipeline::Overlay;
    if d.color_swaps.is_empty() || !d.section_enabled(lightcraft_develop::color_swap::SECTION) {
        return None;
    }
    if let Some(i) = app.ui.color_swap_before.filter(|i| *i < d.color_swaps.len()) {
        return Some(Overlay::ColorSwapBefore(i as u8));
    }
    let (i, at) = app.ui.color_swap_peek?;
    let fresh = app.ui.alt_held && frame.saturating_sub(at) <= 1;
    (fresh && d.color_swaps.get(i).is_some_and(|e| e.from.is_some())).then_some(Overlay::ColorSwapRange(i as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moving or removing an entry keeps the entry in use, and an entry's folded and More states, with the entry.
    #[test]
    fn the_entry_in_use_and_the_per_entry_states_follow_a_move_and_a_remove() {
        // entries 0..4: the one in use before and after the move 1 → 3, and after removing 1
        let moved: Vec<usize> = (0..4).map(|a| shifted_active(a, 1, Some(3))).collect();
        assert_eq!(moved, [0, 3, 1, 2]);
        let back: Vec<usize> = (0..4).map(|a| shifted_active(a, 3, Some(1))).collect();
        assert_eq!(back, [0, 2, 3, 1]);
        let removed: Vec<usize> = [0, 2, 3].map(|a| shifted_active(a, 1, None)).to_vec();
        assert_eq!(removed, [0, 1, 2]);
        let mut keys = vec!["colorSwap:1".to_string(), "other".to_string()];
        remap_keys(&mut keys, "colorSwap:", 4, 1, Some(3));
        assert!(keys.contains(&"colorSwap:3".to_string()) && !keys.contains(&"colorSwap:1".to_string()) && keys.contains(&"other".to_string()));
        remap_keys(&mut keys, "colorSwap:", 4, 3, None);
        assert!(!keys.iter().any(|k| k.starts_with("colorSwap:")));
    }
}
