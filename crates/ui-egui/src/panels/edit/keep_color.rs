//! Fork (issue #492, `fork/keep-color.md`): the Keep Color section of the Edit panel.
//!
//! Pick one or more colours on the photo (each colour has its own eyedropper; the empty one's ⇧-click adds up to 5; swatch picker, or `#rrggbb` field);
//! everything else turns black and white using the shared OkLab colour matcher (`lightcraft_pipeline::color_match`).
//! Includes Range, Amount, Boost, More (Hue / Saturation / Lightness Range, Edge Softness, Whole Photo / Radial Area with Invert),
//! B&W Style (8-band B&W mix and Tint colour + strength), and an ⌥ range view (`Overlay::KeepColorRange`).

use egui::{Align, Color32, CornerRadius, Layout, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_develop::keep_color::{KeepColor, MAX_COLORS, SECTION, TINT_COOL, TINT_SEPIA};
use lightcraft_develop::{DevelopSettings, controls};
use lightcraft_pipeline::recolor::{parse_hex, to_hex};
use serde_json::json;

use super::super::sliders::apply_slider_out;
use super::area_rows;
use crate::LightcraftApp;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{flyout_row, icon_button, register, slider, text_button};

/// The on-canvas eyedropper tool of the empty colour (click replaces the list, ⇧-click adds up to 5); a kept colour's own
/// eyedropper is [`pick_tool`].
pub const PICK_TOOL: &str = "keepColorPick";

/// The on-canvas tool of kept colour `index`'s eyedropper (`keepColorPick:<i>`; `None`: [`PICK_TOOL`]).
pub fn pick_tool(index: Option<usize>) -> String {
    match index {
        Some(i) => format!("{PICK_TOOL}:{i}"),
        None => PICK_TOOL.to_string(),
    }
}

/// What an on-canvas tool name asks for: the kept colour whose eyedropper it is (`Some(None)`: the empty colour's); `None`
/// when it is not a Keep Color eyedropper.
pub fn pick_target(tool: &str) -> Option<Option<usize>> {
    if tool == PICK_TOOL {
        return Some(None);
    }
    tool.strip_prefix(PICK_TOOL)?.strip_prefix(':')?.parse().ok().map(Some)
}

const SWATCH: [f32; 2] = [34.0, 24.0];

const AREA_FEATHER: controls::ControlSpec = controls::ControlSpec {
    id: "keepColor.areaFeather",
    label: "Feather",
    section: controls::Section::KeepColor,
    min: 0.0,
    max: 100.0,
    default: 50.0,
    step: 1.0,
    decimals: 0,
    track: controls::Track::Plain,
};

const BW_BANDS: [&str; 8] = [
    "keepColor.bw.red",
    "keepColor.bw.orange",
    "keepColor.bw.yellow",
    "keepColor.bw.green",
    "keepColor.bw.aqua",
    "keepColor.bw.blue",
    "keepColor.bw.purple",
    "keepColor.bw.magenta",
];

pub(in crate::panels::edit) fn keep_color(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let kc = &d.keep_color;

    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 8, bottom: 4 }).show(ui, |ui| {
        // Clear, + Color and the count
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if !kc.colors.is_empty() && text_button(ui, "keepColorClear", tr("Clear"), false).clicked() {
                let _ = app.run("keepColor.clear", json!({}));
            }
            if kc.colors.len() < MAX_COLORS && text_button(ui, "keepColorAdd", "+ Color", false).clicked() {
                let _ = app.run("keepColor.addColor", json!({"color": "#cc3020"}));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(egui::RichText::new(format!("{}/{}", kc.colors.len(), MAX_COLORS)).font(t.font(11.5)).color(t.text_dim));
            });
        });

        ui.add_space(6.0);
        if kc.colors.is_empty() {
            // Unset swatch + eyedropper + hex field so the user can also pick or type a colour directly
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                color_swatch(app, ui, None, None);
                dropper(app, ui, None);
                hex_field(app, ui, None, None);
            });
            ui.add_space(4.0);
        } else {
            let top = ui.cursor().top();
            for (i, &c) in kc.colors.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    color_swatch(app, ui, Some(i), Some(c));
                    dropper(app, ui, Some(i));
                    hex_field(app, ui, Some(i), Some(c));
                    if icon_button(ui, &format!("keepColorRemove:{i}"), Icon::Close, vec2(22.0, 22.0), false, true, "Remove Color").clicked() {
                        let _ = app.run("keepColor.removeColor", json!({"index": i}));
                    }
                });
                ui.add_space(3.0);
            }
            let rect = Rect::from_min_max(pos2(ui.max_rect().left(), top), pos2(ui.max_rect().right(), ui.cursor().top()));
            peek_over(app, ui, rect);
        }

        ui.add_space(4.0);
        // Main sliders: Range (⌥ peeks), Amount, Boost
        peek_control(app, ui, d, "keepColor.range");
        plain_control(app, ui, d, "keepColor.amount");
        plain_control(app, ui, d, "keepColor.boost");
        if range_dragging(ui) {
            peek(app, ui);
        }
    });

    // More: Hue / Saturation / Lightness Range, Edge Softness, Area
    more(app, ui, d, kc);

    // B&W Style: Tint and 8-band B&W Mix
    bw_style(app, ui, d, kc);
}

/// The eyedropper beside a colour's swatch: the next click on the photo sets that colour (`keepColor.pick` with its `index`);
/// beside the empty colour it replaces the list (⇧-click adds).
fn dropper(app: &mut LightcraftApp, ui: &mut egui::Ui, index: Option<usize>) {
    let tool = pick_tool(index);
    let active = app.ui.tool == tool;
    let (id, tip) = match index {
        Some(i) => (format!("keepColorPicker:{i}"), "Click the photo to set this color"),
        None => ("keepColorPicker:new".to_string(), "Click a color on the photo to keep it. ⇧-click adds more, up to 5 colors."),
    };
    if icon_button(ui, &id, Icon::Picker, vec2(26.0, 26.0), active, true, tip).clicked() {
        app.ui.tool = if active { String::new() } else { tool };
    }
}

fn color_swatch(app: &mut LightcraftApp, ui: &mut egui::Ui, index: Option<usize>, colour: Option<[f64; 3]>) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(SWATCH[0], SWATCH[1]), Sense::click());
    let label = match index {
        Some(i) => format!("{} {}", tr("Kept Color"), i + 1),
        None => tr("Kept Color").to_string(),
    };
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ColorWell, true, &label));
    let reg = match index {
        Some(i) => format!("keepColorSwatch:{i}"),
        None => "keepColorSwatch:new".into(),
    };
    register(ui, reg, r);
    let rounding = CornerRadius::same(4);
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
    let resp = resp.on_hover_text(tr("Kept Color"));
    let before = colour.map_or([204u8, 48, 32], |c| c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
    let mut picked = Color32::from_rgb(before[0], before[1], before[2]);
    let mut changed = false;
    egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.spacing_mut().slider_width = 220.0;
        changed = egui::color_picker::color_picker_color32(ui, &mut picked, egui::color_picker::Alpha::Opaque);
    });
    let held = egui::Id::unique("lc-keepcolor-picking").with(index);
    let picking = ui.data(|d| d.get_temp::<bool>(held)).unwrap_or(false);
    if changed {
        if !picking {
            let _ = app.run("develop.beginInteraction", json!({"label": "Keep Color"}));
            ui.data_mut(|d| d.insert_temp(held, true));
        }
        let hex = to_hex([picked.r(), picked.g(), picked.b()].map(|v| f64::from(v) / 255.0));
        set_color_at(app, index, &hex);
    } else if picking && !ui.input(|inp| inp.pointer.any_down()) {
        let _ = app.run("develop.endInteraction", json!({}));
        ui.data_mut(|d| d.remove::<bool>(held));
    }
}

fn set_color_at(app: &mut LightcraftApp, index: Option<usize>, hex: &str) {
    let Some(id) = app.session.active() else { return };
    let mut colors: Vec<String> = app.session.develop_of(id).unwrap_or_default().keep_color.colors.iter().copied().map(to_hex).collect();
    match index {
        Some(i) if i < colors.len() => colors[i] = hex.to_string(),
        _ if colors.len() < MAX_COLORS => colors.push(hex.to_string()),
        _ => return,
    }
    let _ = app.run("keepColor.set", json!({"colors": colors}));
}

fn hex_field(app: &mut LightcraftApp, ui: &mut egui::Ui, index: Option<usize>, colour: Option<[f64; 3]>) {
    let draft = egui::Id::unique("lc-keepcolor-hex").with(index);
    let current = colour.map(to_hex).unwrap_or_default();
    let mut text = ui.data(|d| d.get_temp::<String>(draft)).unwrap_or_else(|| current.clone());
    let widget = match index {
        Some(i) => format!("field:keepColorHex:{i}"),
        None => "field:keepColorHex:new".into(),
    };
    let t = Tokens::get(ui.ctx());
    let field =
        crate::text_field::TextField::singleline(&widget, &mut text).width(80.0).hint("#rrggbb").font(t.font(12.0)).select_on_focus(true).show(ui);
    if field.ending.is_some() || !field.editing {
        ui.data_mut(|d| d.remove::<String>(draft));
        if field.committed() && text.trim() != current {
            if text.trim().is_empty() {
                if let Some(i) = index {
                    let _ = app.run("keepColor.removeColor", json!({"index": i}));
                }
            } else if let Some(c) = parse_hex(&text) {
                set_color_at(app, index, &to_hex(c));
            } else {
                app.toast(ui.ctx(), tr("Enter a color as #rrggbb"));
            }
        }
    } else {
        ui.data_mut(|d| d.insert_temp(draft, text.clone()));
    }
}

fn plain_control(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str) {
    let Some(spec) = controls::find(id) else { return };
    let v = controls::get(d, id).unwrap_or(spec.default);
    let out = slider(ui, spec, v, true, None);
    apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": id, "value": v})));
}

fn peek_control(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str) {
    let Some(spec) = controls::find(id) else { return };
    let v = controls::get(d, id).unwrap_or(spec.default);
    let top = ui.cursor().top();
    let out = slider(ui, spec, v, true, None);
    let rect = Rect::from_min_max(pos2(ui.max_rect().left(), top), pos2(ui.max_rect().right(), ui.cursor().top()));
    let key = egui::Id::unique("lc-keepcolor-range-drag");
    if out.drag_started && !out.reset {
        ui.data_mut(|data| data.insert_temp(key, true));
    }
    if out.drag_stopped || out.reset {
        ui.data_mut(|data| data.remove::<bool>(key));
    }
    peek_over(app, ui, rect);
    apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": id, "value": v})));
}

fn range_dragging(ui: &egui::Ui) -> bool {
    ui.data(|d| d.get_temp::<bool>(egui::Id::unique("lc-keepcolor-range-drag"))).unwrap_or(false)
}

fn peek_over(app: &mut LightcraftApp, ui: &egui::Ui, rect: Rect) {
    if ui.rect_contains_pointer(rect) {
        peek(app, ui);
    }
}

fn peek(app: &mut LightcraftApp, ui: &egui::Ui) {
    if app.ui.alt_held {
        app.ui.keep_color_peek = Some(ui.ctx().cumulative_frame_nr());
    }
}

/// The More row (a collapsible row, like Relight's Advanced) and, open, the range's widths, Edge Softness and the Area.
fn more(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, kc: &KeepColor) {
    let open = app.ui.flyout_open("keepColorMore");
    if flyout_row(ui, "keepColorMore", "More", Icon::Sliders, open).clicked() {
        app.ui.toggle_flyout("keepColorMore");
    }
    if !open {
        return;
    }
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 2, bottom: 4 }).show(ui, |ui| {
        for id in ["keepColor.hueRange", "keepColor.satRange", "keepColor.lumRange", "keepColor.softness"] {
            peek_control(app, ui, d, id);
        }
        if range_dragging(ui) {
            peek(app, ui);
        }
        area_rows::area_controls(app, ui, "keepColor", kc.area, &AREA_FEATHER, "keepColor.set", |area| json!({"area": area}));
    });
}

fn bw_style(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, kc: &KeepColor) {
    let t = Tokens::get(ui.ctx());
    let open = app.ui.flyout_open("keepColorBwStyle");
    if flyout_row(ui, "keepColorBwStyle", "B&W Style", Icon::GradeMidtones, open).clicked() {
        app.ui.toggle_flyout("keepColorBwStyle");
    }
    if !open {
        return;
    }
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 2, bottom: 4 }).show(ui, |ui| bw_style_body(app, ui, d, kc, &t));
}

/// B&W Style's content: Tint (presets, colour, strength) and the B&W Mix.
fn bw_style_body(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, kc: &KeepColor, t: &Tokens) {
    // Tint presets + colour swatch + hex + strength
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(egui::RichText::new(tr("Tint")).size(12.0).color(t.text_label));
        let sepia_hex = to_hex(TINT_SEPIA);
        let cool_hex = to_hex(TINT_COOL);
        let cur_hex = kc.tint_color.map(to_hex);
        if text_button(ui, "keepColorTintNone", tr("None"), kc.tint_color.is_none() || kc.tint_amount <= 0.0).clicked() {
            let _ = app.run("keepColor.set", json!({"tintColor": null, "tintAmount": 0.0}));
        }
        if text_button(ui, "keepColorTintSepia", tr("Sepia"), cur_hex.as_deref() == Some(&sepia_hex) && kc.tint_amount > 0.0).clicked() {
            let amt = if kc.tint_amount > 0.0 { kc.tint_amount } else { 50.0 };
            let _ = app.run("keepColor.set", json!({"tintColor": sepia_hex, "tintAmount": amt}));
        }
        if text_button(ui, "keepColorTintCool", tr("Cool"), cur_hex.as_deref() == Some(&cool_hex) && kc.tint_amount > 0.0).clicked() {
            let amt = if kc.tint_amount > 0.0 { kc.tint_amount } else { 50.0 };
            let _ = app.run("keepColor.set", json!({"tintColor": cool_hex, "tintAmount": amt}));
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        tint_swatch(app, ui, kc);
        tint_hex_field(app, ui, kc);
    });
    plain_control(app, ui, d, "keepColor.tintAmount");
    ui.add_space(4.0);
    ui.label(egui::RichText::new(tr("B&W Mix")).size(12.0).color(t.text_label));
    for id in BW_BANDS {
        plain_control(app, ui, d, id);
    }
}

fn tint_swatch(app: &mut LightcraftApp, ui: &mut egui::Ui, kc: &KeepColor) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(SWATCH[0], SWATCH[1]), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ColorWell, true, tr("B&W Tint Color")));
    register(ui, "keepColorTintSwatch", r);
    let rounding = CornerRadius::same(4);
    let p = ui.painter();
    match kc.tint_color {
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
    let before = kc.tint_color.unwrap_or(TINT_SEPIA).map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    let mut picked = Color32::from_rgb(before[0], before[1], before[2]);
    let mut changed = false;
    egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.spacing_mut().slider_width = 220.0;
        changed = egui::color_picker::color_picker_color32(ui, &mut picked, egui::color_picker::Alpha::Opaque);
    });
    let held = egui::Id::unique("lc-keepcolor-tint-picking");
    let picking = ui.data(|d| d.get_temp::<bool>(held)).unwrap_or(false);
    if changed {
        if !picking {
            let _ = app.run("develop.beginInteraction", json!({"label": "Keep Color Tint"}));
            ui.data_mut(|d| d.insert_temp(held, true));
        }
        let hex = to_hex([picked.r(), picked.g(), picked.b()].map(|v| f64::from(v) / 255.0));
        let amt = if kc.tint_amount > 0.0 { kc.tint_amount } else { 50.0 };
        let _ = app.run("keepColor.set", json!({"tintColor": hex, "tintAmount": amt}));
    } else if picking && !ui.input(|inp| inp.pointer.any_down()) {
        let _ = app.run("develop.endInteraction", json!({}));
        ui.data_mut(|d| d.remove::<bool>(held));
    }
}

fn tint_hex_field(app: &mut LightcraftApp, ui: &mut egui::Ui, kc: &KeepColor) {
    let draft = egui::Id::unique("lc-keepcolor-tint-hex");
    let current = kc.tint_color.map(to_hex).unwrap_or_default();
    let mut text = ui.data(|d| d.get_temp::<String>(draft)).unwrap_or_else(|| current.clone());
    let t = Tokens::get(ui.ctx());
    let field = crate::text_field::TextField::singleline("field:keepColorTintHex", &mut text)
        .width(80.0)
        .hint("#rrggbb")
        .font(t.font(12.0))
        .select_on_focus(true)
        .show(ui);
    if field.ending.is_some() || !field.editing {
        ui.data_mut(|d| d.remove::<String>(draft));
        if field.committed() && text.trim() != current {
            if text.trim().is_empty() {
                let _ = app.run("keepColor.set", json!({"tintColor": null, "tintAmount": 0.0}));
            } else if let Some(c) = parse_hex(&text) {
                let amt = if kc.tint_amount > 0.0 { kc.tint_amount } else { 50.0 };
                let _ = app.run("keepColor.set", json!({"tintColor": to_hex(c), "tintAmount": amt}));
            } else {
                app.toast(ui.ctx(), tr("Enter a color as #rrggbb"));
            }
        }
    } else {
        ui.data_mut(|d| d.insert_temp(draft, text.clone()));
    }
}

/// ⌥ over the photo while Keep Color is open and has colours picked (when Recolor is not also open with entries).
pub(crate) fn hover(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, d: &DevelopSettings) {
    if app.ui.right == crate::state::RightPanel::Edit
        && app.ui.alt_held
        && resp.hovered()
        && app.ui.section_open(SECTION)
        && !d.keep_color.colors.is_empty()
        && (d.color_swaps.is_empty() || !app.ui.section_open(lightcraft_develop::color_swap::SECTION))
    {
        app.ui.keep_color_peek = Some(ui.ctx().cumulative_frame_nr());
    }
}

/// The ⌥ range overlay asked for by Keep Color (`Overlay::KeepColorRange`).
pub(crate) fn overlay(app: &LightcraftApp, d: &DevelopSettings, frame: u64) -> Option<lightcraft_pipeline::Overlay> {
    if d.keep_color.colors.is_empty() || !d.section_enabled(SECTION) {
        return None;
    }
    let at = app.ui.keep_color_peek?;
    let fresh = app.ui.alt_held && frame.saturating_sub(at) <= 1;
    fresh.then_some(lightcraft_pipeline::Overlay::KeepColorRange)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use crate::headless::Headless;
    use crate::{LightcraftApp, Services};

    const T: Duration = Duration::from_secs(20);

    #[test]
    fn keep_color_section_controls_tint_more_and_alt_view() {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1200.0, 1400.0], 1.0);
        h.request("ui.set", json!({"view": "detail"}), T);
        h.app.ui.right = crate::state::RightPanel::Edit;
        h.app.run("section.keepColor", json!({"solo": true})).unwrap();
        h.step();
        h.step();
        // Add a kept colour and open More and B&W Style
        h.app.run("keepColor.addColor", json!({"color": "#cc3020"})).unwrap();
        h.step();
        // each colour has its own eyedropper: the second one arms the tool that sets the second colour
        h.app.run("keepColor.addColor", json!({"color": "#2030cc"})).unwrap();
        h.step();
        assert_eq!(h.request("ui.clickWidget", json!({"id": "icon:keepColorPicker:1"}), T)["ok"], true);
        assert_eq!(super::pick_target(&h.app.ui.tool), Some(Some(1)));
        h.app.ui.tool.clear();
        assert_eq!(h.request("ui.clickWidget", json!({"id": "flyout:keepColorMore"}), T)["ok"], true);
        assert_eq!(h.request("ui.clickWidget", json!({"id": "flyout:keepColorBwStyle"}), T)["ok"], true);
        h.step();
        h.step();
        assert_eq!(h.request("ui.clickWidget", json!({"id": "button:keepColorTintSepia"}), T)["ok"], true);
        h.step();
        let id = h.app.session.active().unwrap();
        let d = h.app.session.develop_of(id).unwrap();
        assert!(d.keep_color.tint_color.is_some() && d.keep_color.tint_amount > 0.0);
        // ⌥ over Range activates `Overlay::KeepColorRange`
        let rect = h.app.widgets.iter().find(|(w, _)| w == "slider:keepColor.range").expect("Range slider").1;
        h.app.synthetic.push(egui::Event::PointerMoved(rect.center()));
        h.app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
        h.step();
        h.step();
        let frame = h.view.ctx.cumulative_frame_nr();
        assert_eq!(crate::panels::detail::view_overlay(&h.app, &d, frame), lightcraft_pipeline::Overlay::KeepColorRange);
    }
}
