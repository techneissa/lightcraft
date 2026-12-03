//! The Edit panel: histogram, the camera, Auto/B&W, profile, and the Light / Color / Effects / Detail / Optics
//! sections, built from the engine's control specs.

use egui::epaint::{Mesh, Vertex};
use egui::{Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, DevelopSettings, Section, Track, WbMode, controls};
use lightcraft_geom::Point;
use lightcraft_pipeline::{PARAM_AMOUNTS, ParametricCurve};
use lightcraft_raster::Histogram;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::panels::edit_sections::EditSection;
use crate::render::Slot;
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{BAND_COLORS, SliderOut, divider, flyout_row, hex, register, slider, text_button};

mod area_rows;
mod color_swap;
mod curve;
mod favorites;
mod grading;
mod hdr_flow;
mod histogram;
mod keep_color;
mod lens_blur;
mod mixer;
mod profile_search;
/// Fork (issue #288): the Relight section.
mod relight;
mod sliders;

pub(crate) use color_swap::{Side as ColorSwapSide, hover as color_swap_hover, overlay as color_swap_overlay, pick_target as color_swap_pick_target};
use curve::curve_editor;
use grading::grading;
pub(crate) use grading::{GRADING_TABS, GRADING_WHEELS, WheelCfg, interactive_wheel, wheel_pointer_frame_end};
#[cfg(test)]
pub(crate) use grading::{WheelGrab, WheelLock, WheelMods, wheel_pick};
pub(crate) use histogram::histogram;
use histogram::soft_proofing;
pub(crate) use keep_color::{hover as keep_color_hover, overlay as keep_color_overlay, pick_target as keep_color_pick_target};
use lens_blur::lens_blur;
use mixer::mixer;
pub(crate) use mixer::{MIXER_ADJUST, MIXER_GROUPS, MIXER_TABS, drop_hidden_mixer_tool};
pub(crate) use relight::{light_tint, paint_light, topmost};
use sliders::{REL_TEMP, REL_TINT, hdr_row, header_buttons, k_to_rel, profile_menu, quick_develop, rel_to_k, reset_tip, section};
pub use sliders::{apply_slider_out, sub_title};
pub(crate) use sliders::{control, reload_preview_only};

/// One label column, as wide as the common labels (Light, Color, Effects), open section or not (issues #21, #29);
/// longer labels (Noise Reduction, HDR) shrink and wrap inside it. The Portrait tab uses the same column, so its
/// sliders line up with Edit's and keep one length whichever sections are open.
pub(crate) fn fix_label_column(ui: &egui::Ui) {
    crate::widgets::label_column::fix(ui, "edit", || {
        let common =
            |c: &&controls::ControlSpec| matches!(c.section, Section::Light | Section::Color | Section::Effects) && !c.id.starts_with("hdr.");
        controls::CONTROLS.iter().filter(common).chain([&REL_TEMP, &REL_TINT]).map(|c| c.label).collect()
    });
}

/// The camera photo `id` was taken with, maker and model ([`lightcraft_catalog::Meta::camera_name`]), on its own line
/// above the Edit header (widget `edit:camera`). A label, so screen readers read it; a long name is cut short with …
/// and shown whole on hover. The line keeps its height for a photo that names no camera, so the controls below stay
/// in place from one photo to the next.
fn camera_line(app: &LightcraftApp, ui: &mut egui::Ui, id: PhotoId, t: &Tokens) {
    let font = t.font(12.5);
    let height = ui.ctx().fonts_mut(|f| f.row_height(&font));
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 12, bottom: 0 }).show(ui, |ui| {
        ui.set_min_size(vec2(ui.available_width(), height));
        if let Some(name) = app.session.catalog.photo(id).and_then(|p| p.meta.camera_name()) {
            let r = ui.add(egui::Label::new(RichText::new(name).font(font).color(t.text_label)).truncate());
            register(ui, "edit:camera", r.rect);
        }
    });
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    fix_label_column(ui);
    // every slider here can be right-clicked into the Favorites section (`crate::favorites`)
    crate::favorites::enter(ui.ctx(), app, crate::favorites::Tab::Edit);
    show_sections(app, ui, id);
    crate::favorites::leave(ui.ctx());
    crate::favorites::apply_pending(app, ui.ctx());
    crate::widgets::label_column::release(ui);
}

fn show_sections(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let d = app.session.develop_of(id).unwrap_or_default();
    // a raw shown from its embedded JPEG (preview only) gets the rendered-file white balance scale
    let raw = app.session.catalog.photo(id).is_some_and(|p| p.develops_raw() && !lightcraft_engine::files::relative_wb(p));
    let mut d = d;
    if d.wb.mode == WbMode::AsShot && app.session.catalog.photo(id).is_some_and(|p| lightcraft_engine::files::relative_wb(p)) {
        let wb = &mut std::sync::Arc::make_mut(&mut d).wb;
        wb.temp = 6500.0;
        wb.tint = 0.0;
    } else if raw {
        // the Kelvin sliders show the white balance in effect: As Shot reads the file's as-shot white (the stored
        // numbers can predate a decoder update, or the camera's matrices giving the file its Kelvin scale), a
        // preset its Kelvin value, and a value written on the old relative scale the Kelvin it renders as
        let info = app.session.source_info(id);
        let (temp, tint) = lightcraft_engine::pipeline::local::effective_wb(&info, &d);
        let wb = &mut std::sync::Arc::make_mut(&mut d).wb;
        wb.temp = temp;
        wb.tint = tint;
    }
    let preview_only = app.session.catalog.photo(id).and_then(|p| p.preview_only.clone());

    if app.ui.soft_proof {
        soft_proofing(app, ui, id);
    }
    camera_line(app, ui, id, &t);
    // header: Edit + Auto / B&W / HDR
    let mut reset_clicked = false;
    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(pos2(hr.left() + 24.0, hr.bottom() - 10.0), Align2::LEFT_CENTER, crate::i18n::tr("Edit"), t.semibold(15.0), t.text);
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 8, bottom: 14 }).show(ui, |ui| {
        let tip = reset_tip(&app.ui.settings.keymap, ui.ctx().os() == egui::os::OperatingSystem::Mac);
        let clicks = header_buttons(ui, crate::is_bw(&d), d.hdr.enabled, &tip);
        if clicks.auto {
            let _ = app.run("develop.auto", json!({}));
            app.toast(ui.ctx(), crate::i18n::tr("Auto settings applied"));
        }
        if clicks.bw {
            let _ = app.run("develop.treatment", json!({}));
        }
        if clicks.hdr {
            let _ = app.run("develop.hdr", json!({"enabled": !d.hdr.enabled}));
        }
        reset_clicked = clicks.reset;
    });
    if let Some(why) = &preview_only {
        let reload = egui::Frame::NONE
            .inner_margin(egui::Margin { left: 24, right: 22, top: 0, bottom: 12 })
            .show(ui, |ui| crate::widgets::preview_only_notice(ui, "edit", why))
            .inner;
        if reload {
            reload_preview_only(app, ui.ctx(), id);
        }
    }
    let n = app.session.selection.ids.len();
    if n > 1 {
        super::edit_all::switch(app, ui, n);
    }
    if n > 1 && matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid) {
        quick_develop(app, ui, n);
    }
    divider(ui);
    // profile row
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 14, bottom: 14 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Profile")).font(t.font(13.0)).color(t.text_dim));
            let name = app.session.profile_info(&d.profile.id).map(|(name, _)| name).unwrap_or("Color");
            // a long name is cut short before Browse Profiles: a wider row would widen the whole panel's
            // content, and the sliders below would run past its edge
            let max = ui.available_width() - 28.0 - ui.spacing().item_spacing.x;
            let r = crate::widgets::dropdown_within(ui, "profile", crate::i18n::profile_label(&d.profile.id, name), t.font(15.0), t.text_label, max)
                .on_hover_text(crate::i18n::tr("Choose Profile"));
            let below = r.rect.bottom();
            let profiles = profile_search::items(app);
            let find = crate::widgets::dropdown_search::before_menu(ui, &r, || profiles.iter().map(|(_, name)| name.clone()).collect());
            crate::widgets::dropdown_search::menu(&r, &find, |ui| profile_menu(app, ui, &d, below, &find, &profiles));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::widgets::icon_button(
                    ui,
                    "profileBrowser",
                    Icon::ProfileGrid,
                    vec2(28.0, 28.0),
                    false,
                    true,
                    crate::i18n::tr("Browse Profiles"),
                )
                .clicked()
                {
                    let _ = app.run("panel.profiles", json!({}));
                }
            });
        });
        // a raw whose colour is matched to the camera's JPEG: say which way it starts (the choice is in the menu)
        if super::camera_colour::offered(app, id) {
            let row = super::camera_colour::current(app, id, &d);
            let shown = if row.profile.is_some() { row.label.clone() } else { crate::i18n::tr(&row.label).to_string() };
            let r = ui.label(egui::RichText::new(shown).font(t.font(12.0)).color(t.text_dim));
            crate::widgets::register(ui, "label:profile.cameraColour", r.rect);
            r.on_hover_text(row.tip);
        }
    });
    // a local profile this photo can't use (the file is missing, damaged or for another camera): it renders as Camera
    // Matching, and says so for as long as that is so
    if d.profile.camera_colour == lightcraft_develop::CameraColour::Local
        && let Some(note) = app.session.source_info(id).colour_note
    {
        let text = local_profile_note(&note);
        egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 0, bottom: 8 }).show(ui, |ui| {
            let r = ui.add(egui::Label::new(egui::RichText::new(text).font(t.font(12.0)).color(t.text_dim)).wrap());
            crate::widgets::register(ui, "label:profile.cameraColourNote", r.rect);
        });
    }
    crate::macos_colour::picker::show_note(app, ui, &t, id, &d);
    if d.profile.id != "lc.color" {
        control(app, ui, &d, "profile.amount", true);
        ui.add_space(6.0);
    }
    // Match Look's residual Look (fork): its Amount, while the photo has one
    if !d.look.is_identity() {
        control(app, ui, &d, "look.amount", true);
        ui.add_space(6.0);
    }
    // a raw carrying its own local tone mapping (Apple ProRAW's gain table map): off renders it as
    // Lightroom Classic does, on as the camera does
    if app.session.source_info(id).local_tone.is_some() {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 0, bottom: 10 }).show(ui, |ui| {
            let mut on = d.profile.camera_local_tone;
            let r = ui.checkbox(&mut on, crate::i18n::tr("Camera local tone mapping"));
            crate::widgets::register(ui, "check:profile.cameraLocalTone", r.rect);
            if r.on_hover_text(crate::i18n::tr("Apply the local tone mapping stored in the raw (Apple ProRAW), as the camera renders it")).changed() {
                let _ = app.run("develop.merge", json!({"settings": {"profile": {"camera_local_tone": on}}, "label": "Camera Local Tone Mapping"}));
            }
        });
    }
    divider(ui);
    favorites::section(app, ui, &d, raw);

    let light = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "light", "Light", |app, ui, d| {
            hdr_row(app, ui, d, id);
            for c in ["light.exposure", "light.contrast", "light.highlights", "light.shadows", "light.whites", "light.blacks"] {
                control(app, ui, d, c, true);
            }
            ui.add_space(6.0);
            if d.hdr.enabled {
                let open = app.ui.flyout_open("sdrRendition");
                if flyout_row(ui, "sdrRendition", "SDR Rendition", Icon::Sliders, open).clicked() {
                    app.ui.toggle_flyout("sdrRendition");
                }
                if open {
                    for c in ["hdr.sdrBrightness", "hdr.sdrContrast", "hdr.sdrHighlights", "hdr.sdrShadows", "hdr.sdrWhites", "hdr.sdrClarity"] {
                        control(app, ui, d, c, true);
                    }
                    ui.add_space(6.0);
                }
            }
            let open = app.ui.flyout_open("curve");
            if flyout_row(ui, "curve", crate::i18n::tr("Curve"), Icon::Curve, open).clicked() {
                app.ui.toggle_flyout("curve");
            }
            if open {
                curve_editor(app, ui, id, d);
            }
            ui.add_space(8.0);
        })
    };
    let color = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "color", "Color", |app, ui, d| {
            // White balance row
            egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 2, bottom: 2 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(crate::i18n::tr("White Balance")).font(t.font(13.0)).color(t.text_dim));
                    let r = crate::widgets::dropdown(ui, "wbMode", crate::i18n::tr(d.wb.mode.label()), t.font(14.0), t.text_label)
                        .on_hover_text(crate::i18n::tr("White Balance Mode"));
                    let modes: Vec<WbMode> = WbMode::ALL.into_iter().filter(|m| *m != WbMode::Custom).collect();
                    if let Some(m) = crate::widgets::dropdown_search::menu_pick(
                        &mut *ui,
                        &r,
                        &modes,
                        |m| d.wb.mode == *m,
                        |m| crate::i18n::tr(m.label()).to_string(),
                    )
                    .and_then(|i| modes.get(i))
                    {
                        let mode = serde_json::to_value(m).unwrap_or_default();
                        let _ = app.run("develop.wb", json!({"mode": mode}));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let active = app.ui.tool == "wbPicker";
                        if crate::widgets::icon_button(
                            ui,
                            "wbPicker",
                            Icon::Picker,
                            vec2(28.0, 28.0),
                            active,
                            true,
                            crate::i18n::tr("White Balance Selector (W)"),
                        )
                        .clicked()
                        {
                            if active {
                                app.ui.tool.clear();
                            } else if let Err(e) = app.run("tool.wbPicker", json!({})) {
                                // the same as W: from Compare, Survey or the grid it opens the photo in Detail
                                app.toast(ui.ctx(), e);
                            }
                        }
                    });
                });
            });
            if raw {
                control(app, ui, d, "wb.temp", true);
                control(app, ui, d, "wb.tint", true);
            } else {
                let out = slider(ui, &REL_TEMP, k_to_rel(d.wb.temp), true, None);
                apply_slider_out(app, &REL_TEMP, out, |app, v| app.run("develop.set", json!({"control": "wb.temp", "value": rel_to_k(v)})));
                let out = slider(ui, &REL_TINT, d.wb.tint.clamp(-100.0, 100.0), true, None);
                apply_slider_out(app, &REL_TINT, out, |app, v| app.run("develop.set", json!({"control": "wb.tint", "value": v})));
            }
            control(app, ui, d, "color.vibrance", true);
            control(app, ui, d, "color.saturation", true);
            ui.add_space(6.0);
            let open = app.ui.flyout_open("mixer");
            if flyout_row(ui, "mixer", if crate::is_bw(d) { "B&W Mixer" } else { "Color Mixer" }, Icon::Radial, open).clicked() {
                app.ui.toggle_flyout("mixer");
            }
            if open {
                mixer(app, ui, d);
            }
            // (Point Color is a tab of the mixer: `mixer`)
            let open = app.ui.flyout_open("grading");
            if flyout_row(ui, "grading", crate::i18n::tr("Color Grading"), Icon::Presets, open).clicked() {
                app.ui.toggle_flyout("grading");
            }
            if open {
                grading(app, ui, d, id);
            }
            ui.add_space(8.0);
        })
    };
    // fork (issue #460): Recolor, after Color
    let color_swap_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, lightcraft_develop::color_swap::SECTION, "Recolor", |app, ui, d| {
            color_swap::color_swap(app, ui, d);
            ui.add_space(8.0);
        })
    };
    // fork (issue #492): Keep Color, after Recolor
    let keep_color_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, lightcraft_develop::keep_color::SECTION, "Keep Color", |app, ui, d| {
            keep_color::keep_color(app, ui, d);
            ui.add_space(8.0);
        })
    };
    let effects = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "effects", "Effects", |app, ui, d| {
            for c in ["effects.texture", "effects.clarity", "effects.dehaze"] {
                control(app, ui, d, c, true);
            }
            sub_title(ui, crate::i18n::tr("Vignette"));
            {
                use lightcraft_develop::VignetteStyle as V;
                let styles = [
                    (V::HighlightPriority, "Highlight", "highlightPriority"),
                    (V::ColorPriority, "Color", "colorPriority"),
                    (V::PaintOverlay, "Paint", "paintOverlay"),
                ];
                let items: Vec<(&str, &str)> = styles.iter().map(|(_, l, k)| (*l, *k)).collect();
                let active = styles.iter().position(|(v, _, _)| *v == d.vignette.style);
                let mut chosen = None;
                egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 2, bottom: 4 }).show(ui, |ui| {
                    chosen = crate::widgets::segmented_tips(
                        ui,
                        "vignetteStyle",
                        &items,
                        &["Highlight Priority", "Color Priority", "Paint Overlay"],
                        active,
                        3,
                    );
                });
                if let Some(i) = chosen {
                    let _ = app.run(
                        "develop.merge",
                        serde_json::json!({"settings": {"vignette": {"style": serde_json::to_value(styles[i].0).unwrap_or_default()}}}),
                    );
                }
            }
            for c in ["vignette.amount", "vignette.midpoint", "vignette.feather", "vignette.roundness", "vignette.highlights"] {
                let enabled = c == "vignette.amount" || d.vignette.amount != 0.0;
                control(app, ui, d, c, enabled);
            }
            sub_title(ui, crate::i18n::tr("Grain"));
            for c in ["grain.amount", "grain.size", "grain.roughness"] {
                control(app, ui, d, c, c == "grain.amount" || d.grain.amount != 0.0);
            }
            ui.add_space(8.0);
        })
    };
    let detail = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "detail", "Detail", |app, ui, d| {
            for c in ["detail.sharpenAmount", "detail.sharpenRadius", "detail.sharpenDetail", "detail.sharpenMasking"] {
                control(app, ui, d, c, c == "detail.sharpenAmount" || d.detail.sharpen_amount > 0.0);
            }
            // AI Denoise is its own tool, apart from the manual noise reduction sliders below it
            sub_title(ui, crate::i18n::tr("AI Denoise"));
            // AI Denoise: how much of the photo's cleaned picture to mix in (raw files only), and what that picture is doing
            let applicable = !matches!(app.session.denoise_photo_state(id), lightcraft_engine::denoise::PhotoState::NotApplicable);
            let on = d.enhance.denoise_enabled();
            super::denoise::detail_toggle(app, ui, id, on, applicable);
            control(app, ui, d, "enhance.denoise", applicable && on);
            super::denoise::detail_status(app, ui, id, if on { d.enhance.denoise } else { 0.0 });
            sub_title(ui, crate::i18n::tr("Noise Reduction"));
            for c in
                ["detail.nrLuminance", "detail.nrDetail", "detail.nrContrast", "detail.nrColor", "detail.nrColorDetail", "detail.nrColorSmoothness"]
            {
                // a thin divider between the luminance group and the colour group
                if c == "detail.nrColor" {
                    slider_group_divider(ui);
                }
                control(app, ui, d, c, true);
            }
            // single outlier photosites, replaced in the raw mosaic (#1345): raws only
            if app.session.catalog.photo(id).is_some_and(|p| p.develops_raw()) {
                egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 4, bottom: 0 }).show(ui, |ui| {
                    let mut on = d.detail.nr_outliers;
                    if crate::dialogs::settings::check(ui, "detail.nrOutliers", &mut on, "Remove Hot Pixels") {
                        let _ = app.run("develop.merge", json!({"settings": {"detail": {"nr_outliers": on}}, "label": "Remove Hot Pixels"}));
                    }
                });
            }
            ui.add_space(8.0);
        })
    };
    let optics = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "optics", "Optics", |app, ui, d| {
            let has_lens = app.session.catalog.photo(id).is_some_and(|p| p.embedded_lens.is_some());
            egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 4, bottom: 4 }).show(ui, |ui| {
                let mut ca = d.optics.remove_ca;
                if ui.checkbox(&mut ca, crate::i18n::tr("Remove Chromatic Aberration")).changed() {
                    let _ = app.run("develop.merge", json!({"settings": {"optics": {"remove_ca": ca}}, "label": "Remove CA"}));
                }
                let mut lp = d.optics.lens_profile;
                if ui.checkbox(&mut lp, crate::i18n::tr("Enable Lens Corrections")).changed() {
                    let ok = app.run("develop.merge", json!({"settings": {"optics": {"lens_profile": lp}}, "label": "Lens Corrections"})).is_ok();
                    // ticked on photos without a profile: look their lenses up again (a database that arrived
                    // since they were imported may know them now)
                    if ok && lp {
                        let without = crate::lens_db::to_look_up(&app.session, id);
                        app.ui.lens_lookup_ids.extend(without);
                    }
                }
                if lp && let Some(p) = app.session.catalog.photo(id).cloned() {
                    let text = crate::lens_db::readout(app, &p);
                    if !text.is_empty() {
                        let r = ui.label(egui::RichText::new(text).size(11.0).color(Tokens::get(ui.ctx()).text_dim));
                        crate::widgets::register(ui, "optics:lensProfile", r.rect);
                    }
                }
            });
            if d.optics.lens_profile {
                for c in ["optics.profileDistortion", "optics.profileVignetting"] {
                    control(app, ui, d, c, has_lens);
                }
            }
            sub_title(ui, crate::i18n::tr("Manual"));
            for c in ["optics.distortion", "optics.vignetting"] {
                control(app, ui, d, c, true);
            }
            control(app, ui, d, "optics.vignettingMidpoint", d.optics.vignetting != 0.0);
            ui.add_space(6.0);
            let open = app.ui.flyout_open("defringe");
            if flyout_row(ui, "defringe", crate::i18n::tr("Defringe"), Icon::Picker, open).clicked() {
                app.ui.toggle_flyout("defringe");
            }
            if open {
                crate::panels::aidefringe::section(app, ui, id, d);
                sub_title(ui, crate::i18n::tr("Manual"));
                control(app, ui, d, "optics.defringePurple", true);
                let on = d.optics.defringe_purple_amount > 0.0;
                control(app, ui, d, "optics.defringePurpleHueLo", on);
                control(app, ui, d, "optics.defringePurpleHueHi", on);
                control(app, ui, d, "optics.defringeGreen", true);
                let on = d.optics.defringe_green_amount > 0.0;
                control(app, ui, d, "optics.defringeGreenHueLo", on);
                control(app, ui, d, "optics.defringeGreenHueHi", on);
                sub_title(ui, crate::i18n::tr("Lateral Chromatic Aberration"));
                control(app, ui, d, "optics.caRed", true);
                control(app, ui, d, "optics.caBlue", true);
            }
            ui.add_space(8.0);
        })
    };
    // Lens Blur (official 2026-11-12), between Optics and Calibration as there
    let lens_blur_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "lensBlur", "Lens Blur", |app, ui, d| {
            lens_blur(app, ui, d);
            ui.add_space(8.0);
        })
    };
    // fork (issue #288): Relight, after Lens Blur
    let relight_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, lightcraft_develop::relight::SECTION, "Relight", |app, ui, d| {
            relight::relight(app, ui, d, id);
            ui.add_space(8.0);
        })
    };
    // Lightroom Classic's Calibration panel (the cloud app hides it): last, like there.
    let calibration = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "calibration", "Calibration", |app, ui, d| {
            sub_title(ui, crate::i18n::tr("Shadows"));
            control(app, ui, d, "calibration.shadowsTint", true);
            for (title, k) in [("Red Primary", "red"), ("Green Primary", "green"), ("Blue Primary", "blue")] {
                sub_title(ui, title);
                control(app, ui, d, &format!("calibration.{k}Hue"), true);
                control(app, ui, d, &format!("calibration.{k}Sat"), true);
            }
            ui.add_space(8.0);
        })
    };
    // the sections in the order the user arranged, without the ones taken off the panel (their
    // adjustments stay in the settings and still apply)
    crate::panels::edit_sections::drag::begin_frame(ui);
    for shown in app.ui.edit_sections.shown() {
        match shown {
            EditSection::Light => light(app, ui),
            EditSection::Color => color(app, ui),
            EditSection::ColorSwap => color_swap_section(app, ui),
            EditSection::KeepColor => keep_color_section(app, ui),
            EditSection::Effects => effects(app, ui),
            EditSection::Detail => detail(app, ui),
            EditSection::Optics => optics(app, ui),
            EditSection::LensBlur => lens_blur_section(app, ui),
            EditSection::Relight => relight_section(app, ui),
            EditSection::Calibration => calibration(app, ui),
        }
    }
    crate::panels::edit_sections::drag::show(app, ui);
    ui.add_space(40.0);
    // A pending numeric edit commits on blur before the explicit Reset takes precedence.
    if reset_clicked {
        let _ = app.run("develop.reset", json!({}));
    }
}

/// The note under the Profile picker for a local profile the photo cannot use, in the app's language.
fn local_profile_note(note: &lightcraft_pipeline::ColourNote) -> String {
    use lightcraft_pipeline::LocalUnavailable;
    let profile = note.profile.as_str();
    match note.why {
        LocalUnavailable::Missing => crate::i18n::tr_format!(
            "Edited with the profile '{profile}', which isn't available on this computer. This picture uses Camera Matching.",
            profile = profile
        ),
        LocalUnavailable::Invalid => {
            crate::i18n::tr_format!(
                "Edited with the profile '{profile}', whose file can't be used. This picture uses Camera Matching.",
                profile = profile
            )
        }
        LocalUnavailable::OtherCamera => crate::i18n::tr_format!(
            "Edited with the profile '{profile}', which is made for another camera. This picture uses Camera Matching.",
            profile = profile
        ),
    }
}

/// A thin horizontal line between two groups of slider rows.
fn slider_group_divider(ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 7.0), egui::Sense::hover());
    let y = r.center().y.round() + 0.5;
    ui.painter().line_segment([egui::pos2(r.left() + 24.0, y), egui::pos2(r.right() - 22.0, y)], egui::Stroke::new(1.0, t.divider));
}
