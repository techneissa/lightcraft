//! The Masks tab's Favorites section: the whole-mask sliders right-clicked into `UiState::mask_favorites`
//! (`crate::favorites`), drawn together above Adjust the Whole Mask for whichever mask is selected. They are the real
//! sliders (the same commands and values); each also stays where it is.

use lightcraft_develop::{ControlSpec, Mask};
use serde_json::json;

use super::super::edit::apply_slider_out;
use super::super::masking::{AMOUNT, LENS_BLUR, LOCAL, REFINE, local_get};
use super::{decontaminate, mask_grading};
use crate::LightcraftApp;
use crate::widgets::{divider, section_header, slider_named};

/// The Favorites section, when the tab has favourites: its header (which folds it) and one slider each, then a divider.
pub(in crate::panels) fn section(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask) {
    if app.ui.mask_favorites.is_empty() {
        return;
    }
    let open = !app.ui.section_folded("maskFavorites");
    let (resp, _) = section_header(ui, "maskFavorites", "Favorites", open, None, false);
    if resp.clicked() {
        app.ui.toggle_folded("maskFavorites");
    }
    if open {
        // (their own widget ids: the same sliders are drawn again where they belong)
        ui.push_id("favorite-sliders", |ui| {
            for key in app.ui.mask_favorites.clone() {
                favorite(app, ui, m, &key);
            }
        });
        ui.add_space(8.0);
    }
    divider(ui);
}

/// The slider for `key`: its spec, value, whether it can be moved, the name it is listed under, and the command that
/// sets it.
struct Row {
    spec: ControlSpec,
    value: f64,
    enabled: bool,
    label: &'static str,
    command: &'static str,
}

fn row(m: &Mask, key: &str) -> Option<Row> {
    let a = &m.adjust;
    let lens_blur =
        |spec: &ControlSpec, label| Row { spec: *spec, value: local_get(a, spec.id), enabled: !a.lens_blur_off, label, command: "mask.adjust" };
    Some(match key {
        "amount" => Row { spec: AMOUNT, value: a.amount, enabled: true, label: "Amount", command: "mask.adjust" },
        "refine" => Row { spec: REFINE, value: m.refine, enabled: true, label: "Refine Edges", command: "mask.refine" },
        "decontaminate" => {
            Row { spec: decontaminate::spec_for(m), value: m.decontaminate, enabled: true, label: "Decontaminate", command: "mask.decontaminate" }
        }
        // (the Lens Blur block's sliders are named by their block there; here they stand alone)
        "lens_blur" => lens_blur(LENS_BLUR.iter().find(|s| s.id == key)?, "Lens Blur"),
        "lens_blur_boost" => lens_blur(LENS_BLUR.iter().find(|s| s.id == key)?, "Lens Blur Boost"),
        "lens_blur_transition" => lens_blur(LENS_BLUR.iter().find(|s| s.id == key)?, "Lens Blur Transition"),
        _ if key.starts_with("mask.grading.") => {
            let spec = mask_grading::SLIDERS.iter().find(|s| s.id == key)?;
            let value = mask_grading::value_of(&a.grading, key)?;
            Row { spec: **spec, value, enabled: !a.grading_off, label: spec.label, command: "mask.adjust" }
        }
        _ => {
            let spec = LOCAL.iter().find(|s| s.id == key)?;
            Row { spec: *spec, value: local_get(a, key), enabled: true, label: spec.label, command: "mask.adjust" }
        }
    })
}

fn favorite(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask, key: &str) {
    let Some(r) = row(m, key) else { return };
    // (a screen reader hears the slider's name as where it belongs, and that it is the Favorites copy)
    let spoken = crate::i18n::tr_format!("{name} (Favorite)", name = crate::i18n::tr(r.label));
    let out = slider_named(ui, &r.spec, r.value, r.enabled, Some(r.label), Some(&spoken));
    apply_slider_out(app, &r.spec, out, |app, v| {
        let params = match r.command {
            "mask.adjust" => json!({"values": mask_grading::values_for(key, v).unwrap_or_else(|| json!({key: v}))}),
            _ => json!({"value": v}),
        };
        app.run(r.command, params)
    });
}
