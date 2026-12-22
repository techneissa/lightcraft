//! Fork (issues #460, #492): the rows Recolor's More and Keep Color's More share: a checkbox row with the same row height
//! as a slider (so it is not tight against the slider above or the buttons below), and the Area (Whole Photo or Radial,
//! Invert and Feather).

use egui::{Align, Layout, Response, vec2};
use lightcraft_develop::{ControlSpec, SwapArea};
use serde_json::{Value, json};

use super::super::sliders::apply_slider_out;
use crate::LightcraftApp;
use crate::i18n::tr;
use crate::theme::Tokens;
use crate::widgets::{register, slider};

/// A row as tall as a slider's, its content centred on the left.
pub(in crate::panels::edit) fn row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let h = Tokens::get(ui.ctx()).slider_row_h;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::left_to_right(Align::Center), add).inner
}

/// A checkbox in its own row; `id` is its registered widget name (`check:<id>`).
pub(in crate::panels::edit) fn check_row(ui: &mut egui::Ui, id: &str, label: &str, value: &mut bool) -> Response {
    row(ui, |ui| {
        let r = ui.checkbox(value, label);
        register(ui, format!("check:{id}"), r.rect);
        r
    })
}

/// The Area controls: Whole Photo / Radial; with Radial, Invert (the effect works outside the oval) and the oval's Feather.
/// `id` names the widgets, `feather` is the Feather slider's spec, `cmd` the registered command that changes the area and
/// `params` the command's parameters for an `area` value (an object of the keys to change, or null for the whole photo).
pub(in crate::panels::edit) fn area_controls(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    id: &str,
    area: Option<SwapArea>,
    feather: &ControlSpec,
    cmd: &str,
    params: impl Fn(Value) -> Value,
) {
    let t = Tokens::get(ui.ctx());
    let mut radial = area.is_some();
    let changed = row(ui, |ui| {
        ui.label(egui::RichText::new(tr("Area")).size(12.0).color(t.text_label));
        crate::dialogs::settings::choices(ui, &format!("{id}.area"), &[(false, "Whole Photo"), (true, "Radial")], &mut radial)
    });
    if changed {
        // (an empty area is an oval centred on the photo)
        let value = if radial { json!({}) } else { Value::Null };
        if let Err(err) = app.run(cmd, params(value)) {
            app.toast(ui.ctx(), err);
        }
    }
    let Some(a) = area else { return };
    let mut invert = a.invert;
    let r = check_row(ui, &format!("{id}.areaInvert"), tr("Invert"), &mut invert).on_hover_text(tr("Work outside the oval instead of inside it"));
    if r.changed()
        && let Err(err) = app.run(cmd, params(json!({"invert": invert})))
    {
        app.toast(ui.ctx(), err);
    }
    let out = slider(ui, feather, a.feather, true, None);
    apply_slider_out(app, feather, out, |app, v| app.run(cmd, params(json!({"feather": v}))));
}
