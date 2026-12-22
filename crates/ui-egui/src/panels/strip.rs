//! The vertical tool strip at the far right (Presets, Edit, Crop, Remove, Masking, Red Eye …).

use egui::vec2;
use serde_json::json;

use crate::LightcraftApp;
use crate::docking::Panel;
use crate::icons::Icon;
use crate::panels::tool_strip_order::{Placed, Tool};
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{icon_button, icon_button_dimmed};

/// Height of one tool button.
const BUTTON_H: f32 = 40.0;
/// Space between tool buttons.
const GAP: f32 = 6.0;
/// The shortest a button gets in a short strip.
const MIN_BUTTON_H: f32 = 24.0;

/// The button height and gap that fit `top` icons (and the About button, after a divider) above the bottom pair in a
/// strip `avail` tall: the usual ones when they fit, else both shrunk alike.
fn fit(avail: f32, top: usize) -> (f32, f32) {
    let dividers = DIVIDERS_BEFORE.iter().filter(|i| **i < top).count() + 1;
    let (buttons, items) = (top + 1 + BOTTOM_PLACES, top + 1 + dividers + BOTTOM_PLACES);
    // (one gap between every two items, the space between the groups included)
    let need = buttons as f32 * BUTTON_H + dividers as f32 + items.saturating_sub(1) as f32 * GAP;
    let k = if avail.is_finite() && need > 0.0 { ((avail - dividers as f32) / (need - dividers as f32)).clamp(0.0, 1.0) } else { 1.0 };
    ((BUTTON_H * k).max(MIN_BUTTON_H), GAP * k)
}

/// Keep one definition of the actual Panel frame for drawing and its intrinsic reservation.
fn panel_frame(t: &Tokens) -> egui::Frame {
    egui::Frame::NONE
        .fill(t.chrome)
        .inner_margin(egui::Margin::symmetric(0, craft::theme::Space::S8.px() as i8))
        .stroke(egui::Stroke::new(1.0, t.divider))
}

/// Panel's documented separator is outside the frame, in its inner-facing outer margin.
/// Resolve that public style metric without drawing controls or creating an egui hit owner.
fn frame_with_separator(mut frame: egui::Frame, style: &egui::Style) -> egui::Frame {
    let separator = style.visuals.widgets.noninteractive.bg_stroke.width.round() as i8;
    frame.outer_margin.left = frame.outer_margin.left.saturating_add(separator);
    frame
}

fn centered_reservation(outer_width: f32, child_width: f32, frame: egui::Frame) -> f32 {
    let content_width = (outer_width - frame.total_margin().sum().x).max(0.0);
    let centered_overflow = (child_width - content_width).max(0.0) / 2.0;
    (outer_width - centered_overflow).max(0.0)
}

/// The room the existing fixed-width, centered-content Panel actually leaves unavailable to
/// its neighbor. Its frame response can extend past the host; shell reservation must not
/// confuse this consumed extent with the Panel's requested presentation width.
pub(crate) fn shell_extent(ctx: &egui::Context) -> f32 {
    let t = Tokens::get(ctx);
    let frame = frame_with_separator(panel_frame(&t), &ctx.global_style());
    centered_reservation(t.strip_w, t.strip_w, frame)
}

fn presentation_rect(mut slot: egui::Rect, width: f32, rtl: bool) -> egui::Rect {
    if rtl {
        slot.max.x = slot.min.x + width;
    } else {
        slot.min.x = slot.max.x - width;
    }
    slot
}

/// Draw exactly once in the original presentation footprint, independently of the consumed
/// extent. Merely narrowing the parent would narrow the content again and move every button.
/// The outside edge stays fixed in both directions; only the inside clip grows to the same
/// footprint the old declared-width slot supplied. The viewport still bounds every hit/paint.
pub(crate) fn show_in_shell(app: &mut LightcraftApp, ui: &mut egui::Ui, rtl: bool) {
    let width = Tokens::get(ui.ctx()).strip_w;
    let rect = presentation_rect(ui.max_rect(), width, rtl);
    let mut clip = ui.clip_rect();
    if rtl {
        clip.max.x = clip.max.x.max(rect.max.x);
    } else {
        clip.min.x = clip.min.x.min(rect.min.x);
    }
    let clip = clip.intersect(rect).intersect(ui.ctx().content_rect());
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("legacy-tool-strip-frame").max_rect(rect));
    child.set_clip_rect(clip);
    show(app, &mut child);
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Panel::right("tool_strip").exact_size(t.strip_w).resizable(false).frame(panel_frame(&t)).show(ui, |ui| {
        crate::widgets::announce_region(ui, egui::accesskit::Role::Toolbar, crate::i18n::tr("Tool strip"));
        let has_photo = app.session.active().is_some();
        let order = app.ui.tool_strip.tools().to_vec();
        let (top, bottom) = order.split_at(order.len().saturating_sub(BOTTOM_PLACES));
        let mut placed: Placed = Vec::with_capacity(order.len());
        // (a short window: shorter buttons, so the top group never runs into the bottom pair)
        let (button_h, gap) = fit(ui.max_rect().height(), top.len());
        let sz = vec2(t.strip_w, button_h);
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = gap;
            for (i, tool) in top.iter().enumerate() {
                // the dividers stay in their places while the icons move
                if DIVIDERS_BEFORE.contains(&i) {
                    separator(ui, &t);
                }
                placed.push((*tool, tool_button(app, ui, *tool, sz, has_photo)));
            }
            separator(ui, &t);
            if icon_button(ui, "more", Icon::More, sz, false, true, "About LightCraft").clicked() {
                app.ui.dialog = Some(crate::state::Dialog::About);
            }
        });
        // bottom icons: two buttons and one gap tall, so the last ends at the bottom margin as
        // the first starts at the top one
        let bottom_edge = ui.max_rect().bottom();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(
            egui::pos2(ui.max_rect().left(), bottom_edge - (2.0 * button_h + gap)),
            ui.max_rect().right_bottom(),
        )));
        child.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = gap;
            for tool in bottom {
                placed.push((*tool, tool_button(app, ui, *tool, sz, has_photo)));
            }
        });
        crate::panels::tool_strip_order::drag(app, ui, &placed);
    });
}

/// How many icons are pinned to the bottom of the strip.
const BOTTOM_PLACES: usize = 2;
/// Before which place (counted from the top) a divider is drawn.
const DIVIDERS_BEFORE: [usize; 2] = [2, 7];

/// One icon: a click opens its panel, a drag moves it (see `tool_strip_order`), its right-click
/// menu moves it too. Returns where it is.
fn tool_button(app: &mut LightcraftApp, ui: &mut egui::Ui, tool: Tool, sz: egui::Vec2, has_photo: bool) -> egui::Rect {
    let (icon, tip, panel) = match tool {
        Tool::Presets => (Icon::Presets, "Presets (Shift+P)", None),
        Tool::Edit => (Icon::Sliders, "Edit (E)", Some(RightPanel::Edit)),
        Tool::Crop => (Icon::Crop, "Crop & Geometry (C)", Some(RightPanel::Crop)),
        Tool::Remove => (Icon::Eraser, "Remove (H)", Some(RightPanel::Remove)),
        Tool::Masking => (Icon::Mask, "Masking (M)", Some(RightPanel::Masking)),
        Tool::RedEye => (Icon::Eye, "Red Eye", Some(RightPanel::RedEye)),
        Tool::Portrait => (Icon::Subject, "Portrait (T)", Some(RightPanel::Portrait)),
        Tool::Versions => (Icon::Versions, "Versions (Shift+V)", Some(RightPanel::Versions)),
        Tool::Activity => (Icon::Activity, "History & Activity (Y)", Some(RightPanel::Activity)),
        Tool::Keywords => (Icon::Tag, "Keywords (K)", Some(RightPanel::Keywords)),
        Tool::Info => (Icon::Info, "Info (I)", Some(RightPanel::Info)),
    };
    let on = match panel {
        None => app.ui.presets,
        Some(p) => app.ui.right == p || (p == RightPanel::Edit && app.ui.right == RightPanel::Profiles),
    };
    // (Portrait: dimmed, still clickable, once nobody is seen in the photo: its tab says so and can search again)
    let no_people = tool == Tool::Portrait && app.session.active().is_some_and(|p| app.session.retouch_no_people(p));
    // (an open panel's icon stays live, so its click can close the panel with no photo open)
    let enabled = has_photo || on || tool == Tool::Activity;
    let tip = if no_people { "Portrait: No People in This Photo" } else { tip };
    let id = tool.id();
    let resp = icon_button_dimmed(ui, id, icon, sz, on, enabled, no_people, tip);
    // (the release of a drag is no click)
    if resp.clicked() && app.ui.dragging_tool.is_none() {
        run_panel(app, ui, &format!("panel.{id}"));
    }
    if crate::panels::tool_strip_order::drag_began(ui, &resp) {
        app.ui.dragging_tool = Some(tool);
    }
    // Esc ends the button's press, and with it the drag; the key itself goes no further
    if enabled && app.ui.dragging_tool == Some(tool) && ui.input(|i| i.pointer.primary_down()) && !craft::ui::contract::pressed(&resp) {
        app.ui.dragging_tool = None;
    }
    icon_menu(app, ui, &resp, tool);
    resp.rect
}

/// A click on a strip icon: its panel command, whose refusal (a locked workspace keeps its panels) is said in a toast.
fn run_panel(app: &mut LightcraftApp, ui: &egui::Ui, command: &str) {
    if let Err(error) = app.run(command, json!({})) {
        app.toast_error(ui.ctx(), error);
    }
}

/// An icon's right-click menu. The fixed tool rail remains reachable when a panel is an icon, a background tab or
/// floating: Close Panel and Move to Group reuse the docking commands, so closing keeps the other panel and grouping
/// remembers its place. The fork's rows (Move Up, Move Down …) follow.
fn icon_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, response: &egui::Response, tool: Tool) {
    let panel = if tool == Tool::Presets { Panel::Presets } else { Panel::Tools };
    let (label, open, target, target_open, target_label) = match panel {
        Panel::Presets => ("Presets", app.ui.presets, Panel::Tools, app.ui.right != RightPanel::None, "Tools"),
        _ => ("Tools", app.ui.right != RightPanel::None, Panel::Presets, app.ui.presets, "Presets"),
    };
    let can_close = open && app.ui.docking.as_ref().is_none_or(|workspace| !workspace.locked);
    let mut action = None;
    crate::panels::detail::host::context_menu(ui, response, crate::i18n::tr(label), |ui| {
        let close_name = format!("menu:panel-close-{}", panel.id());
        if crate::widgets::menu_row(ui, &close_name, Some(&close_name), crate::i18n::tr("Close panel"), None, false, can_close) {
            action = Some(json!({"operation": "close", "panel": panel}));
        }
        let group = craft::ui::menu::Menu::submenu_row_enabled(ui, crate::i18n::tr("Move to group"), can_close && target_open, |ui, _| {
            let target_name = format!("menu:panel-target-{}", target.id());
            if crate::widgets::menu_row(ui, &target_name, Some(&target_name), crate::i18n::tr(target_label), None, false, can_close && target_open) {
                action = Some(json!({"operation": "move", "panel": panel, "target": target, "zone": "center"}));
            }
        });
        if crate::panels::detail::host::live(ui) {
            crate::widgets::register_response(format!("menu:panel-group-{}", panel.id()), group.response.rect, &group.response);
        }
        crate::widgets::menu_divider(ui);
        crate::panels::tool_strip_order::menu(app, ui, tool);
    });
    if let Some(params) = action
        && let Err(error) = app.run("ui.dock", params)
    {
        app.toast_error(ui.ctx(), error);
    }
}

fn separator(ui: &mut egui::Ui, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(t.strip_w - 16.0, 1.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, t.button_border.gamma_multiply(0.7));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;
    use crate::headless::HeadlessView;

    #[test]
    fn info_ends_as_far_above_the_bottom_as_presets_starts_below_the_top() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        let mut view = HeadlessView::new();
        let mut widgets = vec![];
        for frame in 0..3 {
            let raw = HeadlessView::raw_input(vec2(300.0, 700.0), 1.0, frame as f64 / 60.0, vec![]);
            view.run(raw, |ui| show(&mut app, ui));
            widgets = crate::widgets::take_registry(&view.ctx);
        }
        let rect = |id: &str| widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("{id} not registered")).1;
        let (presets, keywords, info) = (rect("icon:presets"), rect("icon:keywords"), rect("icon:info"));
        let (top, bottom) = (presets.top(), 700.0 - info.bottom());
        assert!((top - bottom).abs() < 0.5, "Presets starts {top} below the top, Info ends {bottom} above the bottom");
        assert_eq!(info.top() - keywords.bottom(), GAP, "the bottom buttons are spaced like the top ones");
    }

    /// Eleven icons need about 575 pt: in a shorter strip (the window's 560 pt minimum leaves less) the buttons get
    /// shorter, so the top group never runs into the two icons pinned to the bottom, and every icon stays inside.
    #[test]
    fn a_short_strip_keeps_the_top_group_clear_of_the_bottom_icons() {
        for h in [440.0, 480.0, 520.0, 560.0, 600.0, 700.0] {
            let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
            let mut view = HeadlessView::new();
            let mut widgets = vec![];
            for frame in 0..3 {
                let raw = HeadlessView::raw_input(vec2(300.0, h), 1.0, frame as f64 / 60.0, vec![]);
                view.run(raw, |ui| show(&mut app, ui));
                widgets = crate::widgets::take_registry(&view.ctx);
            }
            let rect = |id: &str| widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("{id} not registered: {widgets:?}")).1;
            let (about, keywords, info) = (rect("icon:more"), rect("icon:keywords"), rect("icon:info"));
            assert!(about.bottom() <= keywords.top() - 1.0, "at {h} pt About ends at {} and Keywords starts at {}", about.bottom(), keywords.top());
            assert!(info.bottom() <= h && rect("icon:presets").top() >= 0.0, "at {h} pt every icon is inside");
        }
    }
}
