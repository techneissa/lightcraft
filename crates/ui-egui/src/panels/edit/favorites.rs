//! The Edit tab's Favorites section: the sliders right-clicked into `UiState::edit_favorites` (`crate::favorites`),
//! drawn together above the other sections. They are the real sliders (the same `develop.set` commands and values);
//! each also stays in its own section.

use super::super::{DevelopSettings, LightcraftApp, REL_TEMP, REL_TINT, apply_slider_out, controls, divider, json};
use crate::panels::edit::sliders::{k_to_rel, rel_to_k};

/// The group that tells apart two sliders drawn with the same label (Highlights of Light, Curve and Vignette), for
/// the Favorites list, where they sit side by side without their sections' headings.
fn group_of(id: &str) -> Option<&'static str> {
    const GROUPS: &[(&str, &str)] = &[
        ("profile.", "Profile"),
        ("keepColor.", "Keep Color"),
        ("reflection.", "Reflections"),
        ("enhance.", "AI Denoise"),
        ("optics.aiDefringe", "AI Defringe"),
        ("optics.vignetting", "Vignette"),
        ("detail.nr", "Noise Reduction"),
        ("detail.sharpen", "Sharpening"),
        ("curve.", "Curve"),
        ("vignette.", "Vignette"),
        ("calibration.", "Calibration"),
        ("mixer.", "Mixer"),
        ("bw.", "B&W"),
        ("lensBlur.", "Lens Blur"),
    ];
    GROUPS.iter().find(|(prefix, _)| id.starts_with(prefix)).map(|(_, group)| *group)
}

/// The name a favourite is listed under: its label, led by its group when another control has the same label.
fn listed_label(id: &str, label: &str) -> String {
    let shared = controls::CONTROLS.iter().filter(|c| c.label == label).count() > 1;
    match group_of(id).filter(|_| shared) {
        Some(group) => format!("{} {}", crate::i18n::tr(group), crate::i18n::tr(label)),
        None => crate::i18n::tr(label).to_string(),
    }
}

/// Whether the control can be moved now, as in its own section (Vignette's other sliders wait for an Amount, and so on).
fn enabled(app: &LightcraftApp, d: &DevelopSettings, id: &str) -> bool {
    let on = |amount: f64| amount != 0.0;
    match id {
        "vignette.midpoint" | "vignette.feather" | "vignette.roundness" | "vignette.highlights" => on(d.vignette.amount),
        "grain.size" | "grain.roughness" => on(d.grain.amount),
        "detail.sharpenRadius" | "detail.sharpenDetail" | "detail.sharpenMasking" => d.detail.sharpen_amount > 0.0,
        "optics.vignettingMidpoint" => on(d.optics.vignetting),
        "optics.defringePurpleHueLo" | "optics.defringePurpleHueHi" => d.optics.defringe_purple_amount > 0.0,
        "optics.defringeGreenHueLo" | "optics.defringeGreenHueHi" => d.optics.defringe_green_amount > 0.0,
        "optics.profileDistortion" | "optics.profileVignetting" => {
            d.optics.lens_profile && app.session.active().and_then(|id| app.session.catalog.photo(id)).is_some_and(|p| p.embedded_lens.is_some())
        }
        "enhance.denoise" => {
            let photo = app.session.active();
            photo.is_some_and(|p| !matches!(app.session.denoise_photo_state(p), lightcraft_engine::denoise::PhotoState::NotApplicable))
                && d.enhance.denoise_enabled()
        }
        _ => true,
    }
}

/// The Favorites section, when the tab has favourites: its header (which folds it) and one slider each, then a divider.
/// `raw` is whether Temp and Tint are on the Kelvin scale (a raw) or the relative one (a rendered file).
pub(in crate::panels::edit) fn section(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, raw: bool) {
    if app.ui.edit_favorites.is_empty() {
        return;
    }
    let open = !app.ui.section_folded("editFavorites");
    let (resp, _) = crate::widgets::section_header(ui, "editFavorites", "Favorites", open, None, false);
    if resp.clicked() {
        app.ui.toggle_folded("editFavorites");
    }
    if open {
        // (their own widget ids: the same sliders are drawn again in their sections)
        ui.push_id("favorite-sliders", |ui| {
            for id in app.ui.edit_favorites.clone() {
                favorite(app, ui, d, &id, raw);
            }
        });
        ui.add_space(8.0);
    }
    divider(ui);
}

/// One favourite, drawn as its section draws it. A control this photo has none of (a Point Color that was deleted)
/// stays in the list and shows nothing.
fn favorite(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str, raw: bool) {
    let Some(spec) = controls::find(id) else { return };
    let Some(v) = controls::get(d, id) else { return };
    let label = listed_label(id, spec.label);
    // (a screen reader hears the slider's name as in its section, and that it is the Favorites copy)
    let spoken = crate::i18n::tr_format!("{name} (Favorite)", name = label.clone());
    let can = enabled(app, d, id);
    let (spec, v, set): (_, _, Box<dyn Fn(f64) -> serde_json::Value>) = match id {
        "wb.temp" if !raw => (&REL_TEMP, k_to_rel(d.wb.temp), Box::new(|v| json!({"control": id, "value": rel_to_k(v)}))),
        "wb.tint" if !raw => (&REL_TINT, d.wb.tint.clamp(-100.0, 100.0), Box::new(|v| json!({"control": id, "value": v}))),
        _ => (spec, v, Box::new(|v| json!({"control": id, "value": v}))),
    };
    let out = crate::widgets::slider_named(ui, spec, v, can, Some(&label), Some(&spoken));
    apply_slider_out(app, spec, out, |app, v| app.run("develop.set", set(v)));
}
