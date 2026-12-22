//! The Masking panel's local Color Grading block (`section:maskGrading`): shadows / midtones /
//! highlights colour wheels and luminance sliders plus Blending and Balance, applied only inside
//! the selected mask and blended by its alpha and Amount.

use egui::{Pos2, Sense, pos2, vec2};
use lightcraft_develop::{ColorGrading, ControlSpec, Mask, Section, Track, Wheel};
use serde_json::json;

use super::super::edit::{GRADING_TABS, GRADING_WHEELS, WheelCfg, apply_slider_out, interactive_wheel};
use crate::LightcraftApp;
use crate::i18n::{tr, tr_format};
use crate::widgets::{icon_button, section_header, slider};

const fn spec(id: &'static str, label: &'static str, min: f64, max: f64, default: f64, track: Track) -> ControlSpec {
    ControlSpec { id, label, section: Section::Grading, min, max, default, step: 1.0, decimals: 0, track }
}

const SHADOWS_HUE: ControlSpec = spec("mask.grading.shadows.hue", "Shadows Hue", 0.0, 360.0, 0.0, Track::Rainbow);
const SHADOWS_SAT: ControlSpec = spec("mask.grading.shadows.sat", "Shadows Saturation", 0.0, 100.0, 0.0, Track::Plain);
const SHADOWS_LUM: ControlSpec = spec("mask.grading.shadows.lum", "Shadows Luminance", -100.0, 100.0, 0.0, Track::Centered);

const MIDTONES_HUE: ControlSpec = spec("mask.grading.midtones.hue", "Midtones Hue", 0.0, 360.0, 0.0, Track::Rainbow);
const MIDTONES_SAT: ControlSpec = spec("mask.grading.midtones.sat", "Midtones Saturation", 0.0, 100.0, 0.0, Track::Plain);
const MIDTONES_LUM: ControlSpec = spec("mask.grading.midtones.lum", "Midtones Luminance", -100.0, 100.0, 0.0, Track::Centered);

const HIGHLIGHTS_HUE: ControlSpec = spec("mask.grading.highlights.hue", "Highlights Hue", 0.0, 360.0, 0.0, Track::Rainbow);
const HIGHLIGHTS_SAT: ControlSpec = spec("mask.grading.highlights.sat", "Highlights Saturation", 0.0, 100.0, 0.0, Track::Plain);
const HIGHLIGHTS_LUM: ControlSpec = spec("mask.grading.highlights.lum", "Highlights Luminance", -100.0, 100.0, 0.0, Track::Centered);

const BLENDING: ControlSpec = spec("mask.grading.blending", "Blending", 0.0, 100.0, 50.0, Track::Plain);
const BALANCE: ControlSpec = spec("mask.grading.balance", "Balance", -100.0, 100.0, 0.0, Track::Centered);

/// Every slider of the block, for the Masks tab's Favorites (`super::mask_favorites`).
pub(crate) const SLIDERS: [&ControlSpec; 11] = [
    &SHADOWS_HUE,
    &SHADOWS_SAT,
    &SHADOWS_LUM,
    &MIDTONES_HUE,
    &MIDTONES_SAT,
    &MIDTONES_LUM,
    &HIGHLIGHTS_HUE,
    &HIGHLIGHTS_SAT,
    &HIGHLIGHTS_LUM,
    &BLENDING,
    &BALANCE,
];

/// The value of the block's slider `id` (`mask.grading.<range>.<part>` or `mask.grading.<field>`) on `g`.
pub(crate) fn value_of(g: &ColorGrading, id: &str) -> Option<f64> {
    let rest = id.strip_prefix("mask.grading.")?;
    Some(match rest {
        "blending" => g.blending,
        "balance" => g.balance,
        _ => {
            let (range, part) = rest.split_once('.')?;
            let w = wheel_for(g, range);
            match part {
                "hue" => w.hue,
                "sat" => w.sat,
                "lum" => w.lum,
                _ => return None,
            }
        }
    })
}

/// The `mask.adjust` values that set the block's slider `id` to `v`.
pub(crate) fn values_for(id: &str, v: f64) -> Option<serde_json::Value> {
    let rest = id.strip_prefix("mask.grading.")?;
    Some(match rest.split_once('.') {
        Some((range, part)) => json!({"grading": {range: {part: v}}}),
        None => json!({"grading": {rest: v}}),
    })
}

fn wheel_for(g: &ColorGrading, key: &str) -> Wheel {
    match key {
        "shadows" => g.shadows,
        "midtones" => g.midtones,
        _ => g.highlights,
    }
}

fn wheel_specs(key: &str) -> (&'static ControlSpec, &'static ControlSpec, &'static ControlSpec) {
    match key {
        "shadows" => (&SHADOWS_HUE, &SHADOWS_SAT, &SHADOWS_LUM),
        "midtones" => (&MIDTONES_HUE, &MIDTONES_SAT, &MIDTONES_LUM),
        _ => (&HIGHLIGHTS_HUE, &HIGHLIGHTS_SAT, &HIGHLIGHTS_LUM),
    }
}

/// The mask's Color Grading block (`section:maskGrading`): a header that folds it and whose eye
/// switches it off (keeping the values), mode tabs (`3way` / `shadows` / `midtones` / `highlights`),
/// colour wheels, range sliders, Blending and Balance.
pub fn block(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask) {
    let a = &m.adjust;
    let open = !app.ui.section_folded("maskGrading");
    let (resp, toggled) = section_header(ui, "maskGrading", "Color Grading", open, Some(!a.grading_off), false);
    if let Some(on) = toggled {
        let _ = app.run("mask.adjust", json!({"values": {"grading_off": !on}}));
    } else if resp.clicked() {
        app.ui.toggle_folded("maskGrading");
    }
    if !open {
        return;
    }
    let enabled = !a.grading_off;
    let g = a.grading;
    ui.add_enabled_ui(enabled, |ui| {
        let mode = GRADING_TABS.iter().find(|(k, ..)| *k == app.ui.mask_grading_mode).map_or("3way", |(k, ..)| *k);
        egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 6, bottom: 2 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (key, tip, icon) in GRADING_TABS {
                    if icon_button(ui, &format!("maskGrading-{key}"), icon, vec2(28.0, 28.0), key == mode, enabled, tr(tip)).clicked() {
                        app.ui.mask_grading_mode = key.to_string();
                    }
                }
            });
        });
        let w = ui.available_width();
        if mode == "3way" {
            let rad = 40.0;
            let (area, _) = ui.allocate_exact_size(vec2(w, 276.0), Sense::hover());
            let at = [
                pos2(area.left() + w * 0.28, area.top() + 196.0),
                pos2(area.center().x, area.top() + 70.0),
                pos2(area.left() + w * 0.72, area.top() + 196.0),
            ];
            for (i, c) in at.into_iter().enumerate() {
                mask_wheel(app, ui, &g, i, (c, rad), true, enabled);
            }
            for (key, s) in [("shadows", &SHADOWS_LUM), ("midtones", &MIDTONES_LUM), ("highlights", &HIGHLIGHTS_LUM)] {
                wheel_slider(app, ui, s, wheel_for(&g, key).lum, key, "lum", enabled);
            }
        } else {
            let i = GRADING_WHEELS.iter().position(|(k, _)| *k == mode).unwrap_or(1);
            let rad = (w * 0.3).clamp(40.0, 80.0);
            let (area, _) = ui.allocate_exact_size(vec2(w, rad * 2.0 + 40.0), Sense::hover());
            mask_wheel(app, ui, &g, i, (pos2(area.center().x, area.top() + rad + 10.0), rad), false, enabled);
            let wh = wheel_for(&g, mode);
            let (hue_s, sat_s, lum_s) = wheel_specs(mode);
            wheel_slider(app, ui, hue_s, wh.hue, mode, "hue", enabled);
            wheel_slider(app, ui, sat_s, wh.sat, mode, "sat", enabled);
            wheel_slider(app, ui, lum_s, wh.lum, mode, "lum", enabled);
        }
        let out = slider(ui, &BLENDING, g.blending, enabled, None);
        apply_slider_out(app, &BLENDING, out, |app, v| app.run("mask.adjust", json!({"values": {"grading": {"blending": v}}})));
        let out = slider(ui, &BALANCE, g.balance, enabled, None);
        apply_slider_out(app, &BALANCE, out, |app, v| app.run("mask.adjust", json!({"values": {"grading": {"balance": v}}})));
    });
}

fn wheel_slider(app: &mut LightcraftApp, ui: &mut egui::Ui, s: &ControlSpec, v: f64, range: &str, part: &str, enabled: bool) {
    let out = slider(ui, s, v, enabled, None);
    apply_slider_out(app, s, out, |app, val| app.run("mask.adjust", json!({"values": {"grading": {range: {part: val}}}})));
}

fn mask_wheel(app: &mut LightcraftApp, ui: &mut egui::Ui, g: &ColorGrading, i: usize, (c, rad): (Pos2, f32), readout: bool, enabled: bool) {
    let Some(&(key, label)) = GRADING_WHEELS.get(i) else { return };
    let wh = wheel_for(g, key);
    let out = interactive_wheel(
        ui,
        &WheelCfg {
            widget_id: &format!("maskWheel:{key}"),
            id_salt: &format!("mask-{key}"),
            label,
            announce_name: format!("{} {}", tr(label), tr("Color wheel")),
            wheel: wh,
            center: c,
            rad,
            readout,
            hidden: !enabled,
            input: enabled,
        },
    );
    if !enabled {
        return;
    }
    if out.drag_started {
        let _ = app.run("develop.beginInteraction", json!({"label": tr_format!("{label} Grading", label = label)}));
    }
    if let Some((hue, sat)) = out.value {
        let _ = app.run("mask.adjust", json!({"values": {"grading": {key: {"hue": hue, "sat": sat}}}}));
    }
    if out.drag_stopped || out.clicked {
        let _ = app.run("develop.endInteraction", json!({}));
    }
    if out.double_clicked || out.key_reset {
        let _ = app.run("mask.adjust", json!({"values": {"grading": {key: {"hue": 0, "sat": 0}}}}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A favourite colour grading slider sets the same field it reads, so moving it in Favorites moves the real one.
    #[test]
    fn each_favorite_slider_sets_the_field_it_shows() {
        for s in SLIDERS {
            let mut g = serde_json::to_value(ColorGrading::default()).unwrap_or_default();
            let set = values_for(s.id, 7.0).and_then(|v| v.get("grading").cloned()).unwrap_or_default();
            merge(&mut g, &set);
            let g: ColorGrading = serde_json::from_value(g).unwrap_or_default();
            assert_eq!(value_of(&g, s.id), Some(7.0), "{}", s.id);
        }
    }

    fn merge(a: &mut serde_json::Value, b: &serde_json::Value) {
        match (a, b) {
            (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
                for (k, v) in b {
                    merge(a.entry(k.clone()).or_insert(serde_json::Value::Null), v);
                }
            }
            (a, b) => *a = b.clone(),
        }
    }
}
