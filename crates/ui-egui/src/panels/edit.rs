//! The Edit panel: histogram, the camera, Auto/B&W, profile, and the Light / Color / Effects / Detail / Optics
//! sections, built from the engine's control specs.

use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _};
use egui::epaint::{Mesh, Vertex};
use egui::{Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, DevelopSettings, Section, Track, WbMode, controls};
use lightcraft_geom::Point;
use lightcraft_pipeline::{PARAM_AMOUNTS, ParametricGraph};
use lightcraft_raster::Histogram;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::panels::edit_sections::EditSection;
use crate::render::Slot;
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{
    BAND_COLORS, PANEL_LEFT, SliderOut, divider, flyout_row, hex, panel_margin, panel_row, register, slider, text_button, text_button_quiet,
};
use craft::theme::TypeRole;

mod area_rows;
mod color_controls;
mod color_swap;
pub(crate) use color_controls::frame_begin as color_frame_begin;
mod curve;
mod favorites;
mod grading;
mod hdr_flow;
mod histogram;
mod keep_color;
mod lens_blur;
mod lens_profile_picker;
mod light_controls;
mod menu_level;
mod mixer;
mod profile_search;
/// Fork (issue #288): the Relight section.
mod relight;
mod sliders;
mod value_keys;
pub(crate) use value_keys::{slider_command, take_horizontal};

/// The Edit panel's key hooks over host input, in the order that keeps one arrow press from nudging twice: the
/// hovered value readout takes its keys first, then the Light and Color rows' hovered-or-focused ones.
pub(crate) fn prepare_keys(app: &mut LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    let before = raw.events.len();
    value_keys::prepare_keys(app, ctx, raw);
    light_controls::prepare_keys(app, ctx, raw);
    color_controls::prepare_keys(app, ctx, raw);
    // Routed keys leave the event list before the background workers' input
    // pumps see it. Count them as activity just like keys passed on to egui.
    if raw.events.len() < before {
        let now = app.tick_now();
        app.caches.last_input = now;
        app.caches.last_move = now;
    }
}

/// Drops a hovered-value nudge that has nothing to land on.
pub(crate) fn guard_value_nudge(app: &LightcraftApp, ctx: &egui::Context) {
    value_keys::guard(app, ctx);
}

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
use sliders::{REL_TEMP, REL_TINT, hdr_row, header_buttons, profile_menu, quick_develop, reset_tip, section};
pub use sliders::{apply_slider_out, sub_title};
pub(crate) use sliders::{control, control_override, end_hidden_drag, reload_preview_only};

/// The source-info gate and existing merge command stay at the original photo's row.
/// A binding proposes only this pass's bool; no UI copy of the develop value is kept.
fn camera_local_tone_checkbox(ui: &mut egui::Ui, owner: PhotoId, current: bool) -> Option<bool> {
    use craft::behavior::Proposal;
    use craft::ui::contract::Sizing;

    let key = "check:profile.cameraLocalTone";
    let label = crate::i18n::tr("Camera local tone mapping");
    let tooltip = crate::i18n::tr("Apply the local tone mapping stored in the raw (Apple ProRAW), as the camera renders it");
    let checkbox = || {
        Checkbox::new(Bind::given(current))
            .id_salt(("camera-local-tone", owner))
            .label(label.to_owned())
            .tooltip(tooltip.to_owned())
            .sizing(Sizing::FillWidth)
    };
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        // Measurement must not mount a live target or consume an old owner's release.
        let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
        let size = checkbox().measure_in(&child, Proposal::Ideal);
        ui.allocate_exact_size(size, egui::Sense::hover());
        return None;
    }
    let shown = checkbox().show(ui);
    // The SDK's interaction rectangle includes the whole localized label, not just its mark.
    crate::widgets::register_response(key, shown.response.interact_rect, &shown.response);
    shown.events.committed().copied().filter(|on| ui.is_enabled() && *on != current)
}

/// One-shot SDK proposals: develop.merge remains the only owner of the photo value.
fn optics_checkbox(ui: &mut egui::Ui, key: &str, label: &str, value: bool) -> Option<bool> {
    let shown = Checkbox::new(Bind::given(value)).id_salt(key).label(crate::i18n::tr(label).to_owned()).show(ui);
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return None;
    }
    crate::widgets::register_response(key, shown.response.rect, &shown.response);
    shown.events.committed().copied().filter(|on| ui.is_enabled() && *on != value)
}

fn optics_checkboxes(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings) -> bool {
    if let Some(ca) = optics_checkbox(ui, "check:optics.removeCA", "Remove Chromatic Aberration", d.optics.remove_ca) {
        let _ = app.run("develop.merge", json!({"settings": {"optics": {"remove_ca": ca}}, "label": "Remove CA"}));
    }
    let mut lp = d.optics.lens_profile;
    if let Some(on) = optics_checkbox(ui, "check:optics.lensProfile", "Enable Lens Corrections", lp) {
        lp = on;
        let ok = app.run("develop.merge", json!({"settings": {"optics": {"lens_profile": lp}}, "label": "Lens Corrections"})).is_ok();
        // Only a successfully enabled target may enter the existing deferred lookup path.
        if ok && lp {
            let without = crate::lens_db::to_look_up(&app.session, id);
            app.ui.lens_lookup_queue(app.session.library_generation()).extend(without);
        }
    }
    lp
}

/// One real radio arena owns the complete localized style labels; the engine still owns every edit.
fn vignette_style(
    app: &LightcraftApp,
    ui: &mut egui::Ui,
    owner: PhotoId,
    current: lightcraft_develop::VignetteStyle,
) -> Option<lightcraft_develop::VignetteStyle> {
    use craft::behavior::{NavShape, Proposal};
    use craft::ui::choice::{Radio, RadioGroup};
    use craft::ui::contract::ShowContainer as _;
    use lightcraft_develop::VignetteStyle as V;

    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;

    let styles = [
        (V::HighlightPriority, "Highlight", "highlightPriority"),
        (V::ColorPriority, "Color", "colorPriority"),
        (V::PaintOverlay, "Paint", "paintOverlay"),
    ];
    let active = styles.iter().position(|(style, _, _)| *style == current);
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let interactive = real && ui.is_enabled() && app.session.active() == Some(owner);
    let picked = egui::Frame::NONE
        .inner_margin(panel_row(ui))
        .show(ui, |ui| {
            if !interactive {
                ui.disable();
            }
            let width = ui.available_width().min((ui.clip_rect().right() - ui.cursor().left()).max(1.0)).max(1.0);
            let cells = choice_widths(ui, (width - 2.0 * gap.inline).max(3.0), styles.map(|(_, label, _)| crate::i18n::tr(label)));
            let mut activated = None;
            let mut body = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap.inline;
                    for (index, ((_, label, key), cell_width)) in styles.iter().zip(cells).enumerate() {
                        ui.allocate_ui_with_layout(egui::vec2(cell_width, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.set_min_width(cell_width);
                            ui.set_max_width(cell_width);
                            let response = Radio::new(index as u8)
                                .id_salt(("vignette-style-choice", owner, key))
                                .label(crate::i18n::tr(label).to_owned())
                                .tooltip(crate::i18n::tr(match *key {
                                    "highlightPriority" => "Highlight Priority",
                                    "colorPriority" => "Color Priority",
                                    _ => "Paint Overlay",
                                }))
                                .show(ui);
                            if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                                // rect is the mark; the actual SDK interaction rectangle includes its whole label.
                                crate::widgets::register_response(format!("button:vignetteStyle-{key}"), response.interact_rect, &response);
                                // The original action also runs when its current style is genuinely reactivated.
                                // Read that real response, never infer activation from a changed binding or focus.
                                if interactive && response.enabled() && response.clicked() {
                                    activated = Some(index);
                                }
                            }
                        });
                    }
                });
            };
            let selected = active.unwrap_or_default() as u8;
            let child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_size(ui.cursor().min, egui::vec2(width, f32::INFINITY)))
                    .sizing_pass()
                    .invisible(),
            );
            let size = RadioGroup::new(crate::i18n::tr("Vignette").to_owned(), Bind::given(selected))
                .id_salt(("vignette-style", owner))
                .nav(NavShape::Flat)
                .enabled(interactive)
                .measure_in(&child, Proposal::Ideal, &mut body);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, size.y.max(24.0)), egui::Sense::hover());
            if !real {
                // External SDK measurement can use a non-sizing egui Ui. Allocate, but never mount members.
                return None;
            }
            let shown = RadioGroup::new(crate::i18n::tr("Vignette").to_owned(), Bind::given(selected))
                .id_salt(("vignette-style", owner))
                .nav(NavShape::Flat)
                .enabled(interactive)
                .show_at(ui, rect, &mut body);
            shown.output.events.committed().copied().map(usize::from).or(activated)
        })
        .inner;
    if interactive && app.session.active() == Some(owner) { picked.and_then(|index| styles.get(index).map(|(style, _, _)| *style)) } else { None }
}

/// How wide each of three radio choices in a row of `width` is: room for its own label, with the rest shared equally,
/// so a longer word isn't broken while its neighbours have room to spare. Equal thirds when the labels don't all fit.
fn choice_widths(ui: &egui::Ui, width: f32, labels: [&str; 3]) -> [f32; 3] {
    let font = Tokens::role(ui, TypeRole::Body);
    let texts = labels.map(|label| ui.painter().layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::PLACEHOLDER).size().x.ceil());
    let rest = (width - texts.iter().sum::<f32>()) / 3.0;
    // the mark and its gap take less than a control's height
    let mark = craft::ui::runtime::env::Env::of(ui).tokens.size.control.md;
    if rest >= mark { texts.map(|text| text + rest) } else { [width / 3.0; 3] }
}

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
    let font = Tokens::role(ui, TypeRole::Body);
    // a drawn line is rounded to whole pixels, which the font's own row height is not
    let height = ui.painter().layout_no_wrap(" ".to_owned(), font.clone(), t.text_label).size().y;
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(panel_margin(gap.section, 0.0)).show(ui, |ui| {
        ui.set_min_size(vec2(ui.available_width(), height));
        if let Some(name) = app.session.catalog.photo(id).and_then(|p| p.meta.camera_name()) {
            let r = ui.add(egui::Label::new(RichText::new(name).font(font).color(t.text_label)).truncate());
            register(ui, "edit:camera", r.rect);
        }
    });
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    value_keys::guard(app, ui.ctx());
    light_controls::apply_pending(app, ui);
    color_controls::apply_pending(app, ui.ctx());
    fix_label_column(ui);
    // every slider here can be right-clicked into the Favorites section (`crate::favorites`)
    crate::favorites::enter(ui.ctx(), app, crate::favorites::Tab::Edit);
    show_sections(app, ui, id);
    crate::favorites::leave(ui.ctx());
    crate::favorites::apply_pending(app, ui.ctx());
    crate::widgets::label_column::release(ui);
}

fn show_sections(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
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
    ui.painter().text(
        pos2(hr.left() + PANEL_LEFT, hr.bottom() - 10.0),
        Align2::LEFT_CENTER,
        crate::i18n::tr("Edit"),
        Tokens::role(ui, TypeRole::Heading),
        t.text,
    );
    egui::Frame::NONE.inner_margin(panel_margin(gap.item, gap.section)).show(ui, |ui| {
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
        // Auto Fix (#4856) on a row of its own: one more header button would push Reset onto a second row.
        // The wand and a wider button make it the panel's one-click start, not one more toggle.
        ui.add_space(6.0);
        if crate::button::Button::new("Auto Fix")
            .icon(Icon::Wand)
            .small()
            .widget("button:fix")
            .tooltip("Correct light and colour cast in one step")
            .show(ui)
            .clicked()
        {
            // (a second one while the first runs is refused: say so, as the white balance picker does)
            if let Err(e) = app.run("develop.autoFix", json!({})) {
                app.toast(ui.ctx(), e);
            }
        }
    });
    if let Some(why) = &preview_only {
        let reload =
            egui::Frame::NONE.inner_margin(panel_margin(0.0, gap.section)).show(ui, |ui| crate::widgets::preview_only_notice(ui, "edit", why)).inner;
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
    egui::Frame::NONE.inner_margin(panel_margin(gap.section, gap.section)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Profile")).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
            // a long name is cut short before Browse Profiles: a wider row would widen the whole panel's
            // content, and the sliders below would run past its edge
            let max = ui.available_width() - 28.0 - ui.spacing().item_spacing.x;
            let r = crate::widgets::dropdown_within(
                ui,
                "profile",
                super::profiles::applied_profile_label(app, &d.profile.id),
                Tokens::role(ui, TypeRole::Body),
                t.text_label,
                max,
            )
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
                    // a measuring run of the panel (the framework sizes it before placing it) never acts
                    && !ui.is_sizing_pass()
                    && !craft::ui::runtime::measure::active(ui.ctx())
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
        egui::Frame::NONE.inner_margin(panel_margin(0.0, gap.item)).show(ui, |ui| {
            let r = ui.add(egui::Label::new(egui::RichText::new(text).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim)).wrap());
            crate::widgets::register(ui, "label:profile.cameraColourNote", r.rect);
        });
    }
    crate::macos_colour::picker::show_note(app, ui, &t, id, &d);
    let local_tone = app.session.source_info(id).local_tone.is_some();
    if super::profiles::shows_profile_amount(app, &d.profile.id) {
        control(app, ui, &d, "profile.amount", true);
        // the check box below belongs to the same group
        ui.add_space(if local_tone { gap.row } else { gap.section });
    } else {
        end_hidden_drag(app, "profile.amount");
    }
    // Match Look's residual Look (fork): its Amount, while the photo has one
    if !d.look.is_identity() {
        control(app, ui, &d, "look.amount", true);
        ui.add_space(6.0);
    }
    // a raw carrying its own local tone mapping (Apple ProRAW's gain table map): off renders it as
    // Lightroom Classic does, on as the camera does
    if local_tone {
        egui::Frame::NONE.inner_margin(panel_margin(0.0, gap.section)).show(ui, |ui| {
            if let Some(on) = camera_local_tone_checkbox(ui, id, d.profile.camera_local_tone) {
                let _ = app.run("develop.merge", json!({"settings": {"profile": {"camera_local_tone": on}}, "label": "Camera Local Tone Mapping"}));
            }
        });
    }
    divider(ui);
    favorites::section(app, ui, &d, raw);

    let bw = crate::is_bw(&d);
    let light = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "light", "Light", |app, ui, d| {
            hdr_row(app, ui, d, id);
            for c in ["light.exposure", "light.contrast", "light.highlights", "light.shadows", "light.whites", "light.blacks"] {
                light_controls::control(app, ui, d, c, true);
            }
            ui.add_space(gap.stack);
            if d.hdr.enabled {
                let open = app.ui.flyout_open("sdrRendition");
                if flyout_row(ui, "sdrRendition", "SDR Rendition", Icon::Sliders, open).clicked() {
                    app.ui.toggle_flyout("sdrRendition");
                }
                if open {
                    for c in ["hdr.sdrBrightness", "hdr.sdrContrast", "hdr.sdrHighlights", "hdr.sdrShadows", "hdr.sdrWhites", "hdr.sdrClarity"] {
                        control(app, ui, d, c, true);
                    }
                    ui.add_space(gap.stack);
                }
            }
            let open = app.ui.flyout_open("curve");
            if flyout_row(ui, "curve", crate::i18n::tr("Curve"), Icon::Curve, open).clicked() {
                app.ui.toggle_flyout("curve");
            }
            if open {
                curve_editor(app, ui, id, d);
            }
            ui.add_space(gap.section);
        })
    };
    let color = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "color", if bw { "Black & White" } else { "Color" }, |app, ui, d| {
            // White balance row
            egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(crate::i18n::tr("White Balance")).font(Tokens::role(ui, TypeRole::Body)).color(t.text_dim));
                    color_controls::preset(app, ui, d.wb.mode);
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
            color_controls::values(app, ui, d, raw);
            let strength = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
                color_controls::adjustment(app, ui, d, "color.vibrance");
                color_controls::adjustment(app, ui, d, "color.saturation");
            };
            if !bw {
                strength(app, ui);
            }
            ui.add_space(gap.stack);
            let open = app.ui.flyout_open("mixer");
            if flyout_row(ui, "mixer", if bw { "B&W Mixer" } else { "Color Mixer" }, Icon::Radial, open).clicked() {
                app.ui.toggle_flyout("mixer");
            }
            if open {
                mixer(app, ui, d);
            }
            // (Point Color is a tab of the mixer: `mixer`)
            // Chroma still scales a non-neutral band's contribution to lightness. Keep
            // these controls available without placing them ahead of the B&W mixer.
            if bw {
                let open = app.ui.flyout_open("bwConversion");
                if flyout_row(ui, "bwConversion", "Advanced Mix", Icon::Sliders, open).clicked() {
                    app.ui.toggle_flyout("bwConversion");
                }
                if open {
                    egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
                        let note = crate::i18n::tr("Vibrance and Saturation can change the strength of the B&W mix.");
                        ui.label(egui::RichText::new(note).font(Tokens::role(ui, TypeRole::Body)).color(t.text_label));
                    });
                    strength(app, ui);
                }
            }
            let open = app.ui.flyout_open("grading");
            if flyout_row(ui, "grading", crate::i18n::tr("Color Grading"), Icon::Presets, open).clicked() {
                app.ui.toggle_flyout("grading");
            }
            if open {
                grading(app, ui, d, id);
            }
            ui.add_space(gap.section);
        })
    };
    // fork (issue #460): Recolor, after Color
    let color_swap_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, lightcraft_develop::color_swap::SECTION, "Recolor", |app, ui, d| {
            color_swap::color_swap(app, ui, d);
            ui.add_space(gap.section);
        })
    };
    // fork (issue #492): Keep Color, after Recolor
    let keep_color_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, lightcraft_develop::keep_color::SECTION, "Keep Color", |app, ui, d| {
            keep_color::keep_color(app, ui, d);
            ui.add_space(gap.section);
        })
    };
    let effects = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "effects", "Effects", |app, ui, d| {
            for c in ["effects.texture", "effects.clarity", "effects.dehaze"] {
                control(app, ui, d, c, true);
            }
            sub_title(ui, crate::i18n::tr("Vignette"));
            if let Some(style) = vignette_style(app, ui, id, d.vignette.style) {
                let _ = app
                    .run("develop.merge", serde_json::json!({"settings": {"vignette": {"style": serde_json::to_value(style).unwrap_or_default()}}}));
            }
            for c in ["vignette.amount", "vignette.midpoint", "vignette.feather", "vignette.roundness", "vignette.highlights"] {
                let enabled = c == "vignette.amount" || d.vignette.amount != 0.0;
                control(app, ui, d, c, enabled);
            }
            sub_title(ui, crate::i18n::tr("Grain"));
            for c in ["grain.amount", "grain.size", "grain.roughness"] {
                control(app, ui, d, c, c == "grain.amount" || d.grain.amount != 0.0);
            }
            ui.add_space(gap.section);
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
            let method_available = applicable && super::denoise::detail_model(app, ui, id);
            control(app, ui, d, "enhance.denoise", applicable && on);
            if method_available {
                super::denoise::detail_status(app, ui, id, if on { d.enhance.denoise } else { 0.0 });
            }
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
                egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
                    let mut on = d.detail.nr_outliers;
                    if crate::dialogs::settings::check(ui, "detail.nrOutliers", &mut on, "Remove Hot Pixels") {
                        let _ = app.run("develop.merge", json!({"settings": {"detail": {"nr_outliers": on}}, "label": "Remove Hot Pixels"}));
                    }
                });
            }
            ui.add_space(gap.section);
        })
    };
    let optics = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "optics", "Optics", |app, ui, d| {
            let has_lens = app.session.catalog.photo(id).is_some_and(|p| p.embedded_lens.is_some());
            egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
                let lp = optics_checkboxes(app, ui, id, d);
                if lp && let Some(p) = app.session.catalog.photo(id).cloned() {
                    let text = crate::lens_db::readout(app, &p);
                    if !text.is_empty() {
                        let r = ui.label(egui::RichText::new(text).font(Tokens::role(ui, TypeRole::Caption)).color(Tokens::get(ui.ctx()).text_dim));
                        crate::widgets::register(ui, "optics:lensProfile", r.rect);
                    }
                    lens_profile_choice(app, ui, id, &p);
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
            ui.add_space(gap.stack);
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
            ui.add_space(gap.section);
        })
    };
    // Lens Blur (official 2026-11-12), between Optics and Calibration as there
    let lens_blur_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "lensBlur", "Lens Blur", |app, ui, d| {
            lens_blur(app, ui, d);
            ui.add_space(gap.section);
        })
    };
    // fork (issue #288): Relight, after Lens Blur
    let relight_section = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, lightcraft_develop::relight::SECTION, "Relight", |app, ui, d| {
            relight::relight(app, ui, d, id);
            ui.add_space(gap.section);
        })
    };
    // A mixer Lightroom hasn't got, mainly for infrared: swap red and blue, or pull down a channel
    // white balance can't reach (issue #2158).
    let channel_mixer = |app: &mut LightcraftApp, ui: &mut egui::Ui| {
        section(app, ui, &d, "channelMixer", "Channel Mixer", |app, ui, d| {
            // the infrared workflow in two clicks: pick foliage to neutralize, then swap red and blue;
            // the row wraps, so a longer translation (Finnish) or a narrow panel drops the button to
            // its own line instead of past the panel's edge
            egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let active = app.ui.tool == "mixerPicker";
                    if crate::widgets::icon_button(
                        ui,
                        "mixerPicker",
                        Icon::Picker,
                        vec2(28.0, 28.0),
                        active,
                        true,
                        "Click a spot that should be neutral (for infrared: foliage)",
                    )
                    .clicked()
                    {
                        if active {
                            app.ui.tool.clear();
                        } else if let Err(e) = app.run("tool.mixerPicker", json!({})) {
                            app.toast(ui.ctx(), e);
                        }
                    }
                    if crate::widgets::text_button(ui, "mixerSwapRB", "Swap Red and Blue", false).clicked()
                        && let Err(e) = app.run("develop.mixerSwapRB", json!({}))
                    {
                        app.toast(ui.ctx(), e);
                    }
                });
            });
            for (title, k) in [("Red Output", "red"), ("Green Output", "green"), ("Blue Output", "blue")] {
                sub_title(ui, title);
                for (name, src) in [("Red", "red"), ("Green", "green"), ("Blue", "blue")] {
                    control_override(app, ui, d, &format!("channelMixer.{k}.{src}"), true, Some(name));
                }
            }
            ui.add_space(gap.section);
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
            ui.add_space(gap.section);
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
            EditSection::ChannelMixer => channel_mixer(app, ui),
            EditSection::Calibration => calibration(app, ui),
        }
    }
    crate::panels::edit_sections::drag::show(app, ui);
    // room to scroll the last section clear of the panel's end
    ui.add_space(craft::theme::Space::S32.px());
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

/// Optics ▸ Lens Profile: pick the photo's profile from the lens database by hand, for a lens its file doesn't name or
/// the database doesn't recognise (issue #1049). The list is the camera's mount's lenses, narrowed by what is typed.
fn lens_profile_choice(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, p: &lightcraft_catalog::Photo) {
    if !p.develops_raw() || lightcraft_engine::lens_profiles::database().is_none() {
        return;
    }
    let chosen = p.embedded_lens.as_ref().is_some_and(|l| l.source == lightcraft_develop::LensSource::Chosen).then(|| p.meta.lens.trim());
    // the list changes with the photo, its camera and the lens database in use, and is asked for only then
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (id.0, &p.meta.make, &p.meta.camera, lightcraft_engine::lens_profiles::generation()).hash(&mut h);
        h.finish()
    };
    let picked = ui
        .vertical(|ui| {
            lens_profile_picker::show(ui, key, chosen, || {
                app.run("lens.profiles", json!({"id": id.0}))
                    .ok()
                    .and_then(|v| v["profiles"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect()))
                    .unwrap_or_default()
            })
        })
        .inner;
    let Some(name) = picked else { return };
    // the photo the panel shows, as the other Optics controls: never the rest of the selection
    match app.run("photo.chooseLensProfile", json!({"ids": [id.0], "lens": name})) {
        // the photo couldn't be given it: say why (its file isn't there, a zoom needs a focal length…; the engine's
        // reason is in English)
        Ok(r) => {
            if let Some(why) = r["skipped"].as_array().and_then(|a| a.first()).and_then(|s| s["why"].as_str()) {
                app.toast_error(ui.ctx(), crate::i18n::tr_format!("{name} wasn't applied: {why}", name = name, why = why));
            }
        }
        Err(e) => app.toast_error(ui.ctx(), e),
    }
}

#[cfg(test)]
#[path = "optics_checkbox_port_tests.rs"]
mod optics_checkbox_port_tests;

#[cfg(test)]
mod vignette_style_flow_tests;

#[cfg(test)]
#[path = "edit/camera_local_tone_flow_tests.rs"]
mod camera_local_tone_flow_tests;
