//! The library filter bar above the grid: rating (≥ / = / ≤), flags, colour labels, kind,
//! edited state and camera / lens / keyword pickers — every control drives `library.filter`.
//! "Save as Smart Album…" keeps the current view as a live album; "Clear" resets the filter.

#[cfg(test)]
#[path = "filterbar_actions_external155_tests.rs"]
mod actions_external155_tests;
#[cfg(test)]
mod sdk_tests;
#[cfg(test)]
mod tests;
pub(crate) mod timeline;

use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::controls::disclosure::DisclosureGlyph;
use craft::ui::display::{Shade, Text};
use craft::ui::primitives::IconSpec;
use craft::ui::style::TypeRole;
use egui::{Color32, Rect, Sense, Stroke, vec2};
use lightcraft_catalog::{ColorLabel, Flag, MediaKind, RatingOp};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::register;

pub const HEIGHT: f32 = 40.0;
/// Bar width (points) below which the controls take two rows: one row needs 1672 with the default labels.
const WIDE: f32 = 1680.0;

/// Colour-label swatches (UI colours, our own choice).
pub use crate::theme::label_color;

fn filter(app: &mut LightcraftApp, patch: Value) {
    let _ = app.run("library.filter", patch);
}

/// Whether this pass draws nothing the user can reach: a sizing or measuring run publishes no
/// automation names and runs no command.
pub(crate) fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// A small label before a group of controls.
fn caption(ui: &mut egui::Ui, text: &str) {
    Text::new(crate::i18n::tr(text).to_owned()).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
}

/// What a filter toggle shows: one of the app's icons (in its own ink when `tint` is not
/// transparent, else the framework button's), or a colour-label swatch.
#[derive(craft::ui::contract::MemoProps)]
enum FilterGlyph {
    Icon { icon: Icon, tint: Color32 },
    Swatch(Color32),
}

impl craft::ui::primitives::Glyph for FilterGlyph {
    fn paint(&self, painter: &egui::Painter, _: &craft::ui::style::UiTokens, rect: Rect, color: Color32, _: bool) {
        match self {
            FilterGlyph::Icon { icon, tint } => {
                let ink = if *tint == Color32::TRANSPARENT { color } else { *tint };
                paint(painter, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), *icon, ink);
            }
            FilterGlyph::Swatch(swatch) => {
                painter.circle_filled(rect.center(), 5.5, *swatch);
            }
        }
    }
}

/// A square toggle with an icon or a colour swatch: the framework's icon-only toggle button,
/// published as `filter:<id>`. True when this pass switched it.
fn toggle(ui: &mut egui::Ui, id: &str, on: bool, tip: &str, glyph: FilterGlyph) -> bool {
    let label = crate::i18n::tr(tip).to_owned();
    let out = ToggleButton::new(label.clone(), Bind::given(on))
        .id(egui::Id::unique(("filter-toggle", id)))
        .icon(IconSpec::glyph(&glyph))
        .icon_only()
        .tooltip(label)
        .show(ui);
    if measuring(ui) {
        return false;
    }
    crate::widgets::register_response(format!("filter:{id}"), out.response.rect, &out.response);
    ui.is_enabled() && out.events.committed().is_some()
}

/// A dropdown face: the framework push button showing `text` and the menu chevron, lit while its
/// filter `active`, published as `dropdown:<id>`. The caller hangs a framework menu from the
/// returned response.
pub(crate) fn dropdown_face(ui: &mut egui::Ui, id: &str, text: &str, active: bool) -> egui::Response {
    let shown = Button::new(text.to_owned())
        .id(egui::Id::unique(("filter-dropdown", id)))
        .size(craft::theme::ControlSize::Sm)
        .variant(craft::theme::Variant::GHOST)
        .selected(active)
        .trailing_icon(DisclosureGlyph::dropdown())
        .show(ui);
    if !measuring(ui) {
        crate::widgets::register_response(format!("dropdown:{id}"), shown.response.rect, &shown.response);
    }
    shown.response
}

/// One row of a value menu: radio-marked while `checked`, the lead when the menu opens. `caption` is
/// shown as it is (it may be a user's keyword or camera name). True when the row ran.
pub(crate) fn value_row(ui: &mut egui::Ui, salt: impl egui::AsIdSalt, caption: &str, checked: bool) -> bool {
    let row = craft::ui::menu::MenuItem::new(caption.replace('&', "&&")).id_salt(salt).entry_checked(checked);
    let row = if checked { row.default_stop() } else { row };
    let out = row.show(ui);
    !measuring(ui) && out.ran
}

/// A dropdown showing `current`; `items` are (label, filter patch, selected).
fn picker(app: &mut LightcraftApp, ui: &mut egui::Ui, id: &str, current: &str, active: bool, items: Vec<(String, Value, bool)>) {
    let user_names = matches!(id, "camera" | "lens" | "keyword" | "filmStock" | "filmCamera" | "filmLens");
    let shown = if active && user_names {
        current.to_owned()
    } else if active && id == "missing" {
        crate::i18n::tr_format!("Missing {field}", field = crate::i18n::tr(current))
    } else {
        crate::i18n::tr(current).to_owned()
    };
    let face = dropdown_face(ui, &format!("filter-{id}"), &shown, active);
    let mut chosen = None;
    // a sizing or measuring run shows no layer
    if measuring(ui) {
        return;
    }
    // a camera, lens or keyword the library names is data; the "Any …" row is a built-in label
    let caption = |(label, patch, _): &(String, Value, bool)| -> String {
        if user_names && patch.get(id).is_some_and(|value| !value.is_null()) { label.clone() } else { crate::i18n::tr(label).to_owned() }
    };
    let find = crate::widgets::dropdown_search::before_menu(ui, &face, || items.iter().map(caption).collect());
    crate::widgets::dropdown_search::menu(&face, &find, |ui| {
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            chosen = find.list(ui, &items, |(_, _, sel)| *sel, caption).and_then(|i| items.get(i)).map(|(_, patch, _)| patch.clone());
        });
    });
    if let Some(p) = chosen {
        filter(app, p);
    }
}

/// The media-kind dropdown, its rows registered as `filter:kind-<value>`.
fn kind_picker(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let choices = [
        ("all", "All types"),
        ("image", "Photos"),
        ("raw", "Raw"),
        ("video", "Videos"),
        ("hdr", "HDR"),
        ("panorama", "Panoramas"),
        ("hdrPanorama", "HDR Panoramas"),
    ];
    let f = &app.session.filter;
    let current = f.merged.clone().unwrap_or_else(|| {
        match f.kind {
            None => "all",
            Some(MediaKind::Image) => "image",
            Some(MediaKind::Raw) => "raw",
            Some(MediaKind::Video) => "video",
        }
        .to_string()
    });
    let shown = choices.iter().find(|(value, _)| *value == current).map_or("Merged", |(_, label)| *label);
    let active = f.kind.is_some() || f.merged.is_some();
    let opener = dropdown_face(ui, "filter-kind", crate::i18n::tr(shown), active);
    if measuring(ui) {
        return;
    }
    // (fork: the list is searched by typing, as every dropdown of the filter bar)
    let chosen = crate::widgets::dropdown_search::menu_pick_with(
        ui,
        &opener,
        &choices,
        |(value, _)| *value == current,
        |(_, label)| crate::i18n::tr(label).to_owned(),
        |_, (value, _), row| crate::widgets::register_response(format!("filter:kind-{value}"), row.rect, row),
    )
    .and_then(|i| choices.get(i))
    .map(|(value, _)| *value);
    if !measuring(ui)
        && ui.is_enabled()
        && let Some(value) = chosen
    {
        let patch = match value {
            "all" => json!({"kind": null, "merged": null}),
            "image" | "raw" | "video" => json!({"kind": value, "merged": null}),
            "hdr" | "panorama" | "hdrPanorama" => json!({"kind": null, "merged": value}),
            _ => return,
        };
        filter(app, patch);
    }
}

/// Framework buttons own both pointer and keyboard activation; sizing must not publish targets or run actions.
fn filter_action(ui: &mut egui::Ui, widget: &str, label: &str, enabled: bool) -> bool {
    let enabled = enabled && ui.is_enabled();
    let shown = Button::new(crate::i18n::tr(label).to_owned())
        .id(egui::Id::unique(widget))
        .size(craft::theme::ControlSize::Sm)
        .variant(craft::theme::Variant::GHOST)
        .enabled(enabled)
        .show(ui);
    if measuring(ui) {
        return false;
    }
    crate::widgets::register_response(widget, shown.response.rect, &shown.response);
    enabled && shown.clicked()
}

/// A button that picks one of several choices: the chosen one stays enabled and exposes its
/// selected state, so it is not read as unavailable. True when another choice was activated.
fn filter_choice(ui: &mut egui::Ui, widget: &str, label: &str, chosen: bool) -> bool {
    let enabled = ui.is_enabled();
    let shown = Button::new(crate::i18n::tr(label).to_owned())
        .id(egui::Id::unique(widget))
        .size(craft::theme::ControlSize::Sm)
        .variant(craft::theme::Variant::GHOST)
        .selected(chosen)
        .enabled(enabled)
        .show(ui);
    if measuring(ui) {
        return false;
    }
    crate::widgets::register_response(widget, shown.response.rect, &shown.response);
    enabled && !chosen && shown.clicked()
}

/// The saved filters: find and apply one (right-click deletes it) or save the current filter.
fn presets_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, filtering: bool) {
    let t = Tokens::get(ui.ctx());
    let face = dropdown_face(ui, "filterPresets", crate::i18n::tr_ctx(crate::i18n::FILTER_BAR_CONTEXT, "Presets"), false);
    if measuring(ui) {
        return;
    }
    register(ui, "button:filterPresets", face.rect);
    let names: Vec<String> = app.session.filter_presets.iter().map(|f| f.name.clone()).collect();
    let find = crate::widgets::dropdown_search::before_menu(ui, &face, || names.clone());
    crate::widgets::dropdown_search::menu(&face, &find, |ui| {
        if let Some(n) = find.picked(ui).and_then(|i| names.get(i)) {
            let _ = app.run("filter.applyPreset", json!({"name": n}));
            ui.close();
        }
        let all: Vec<usize> = (0..names.len()).collect();
        for n in find.options(&all).iter().filter_map(|&i| names.get(i)) {
            let r = ui.button(n);
            find.row(ui, &r);
            if r.clicked() {
                let _ = app.run("filter.applyPreset", json!({"name": n}));
                ui.close();
            }
            crate::widgets::context_menu(&r, |ui| {
                if ui.button(crate::i18n::tr("Delete Preset")).clicked() {
                    let _ = app.run("filter.deletePreset", json!({"name": n}));
                }
            });
        }
        if names.is_empty() {
            ui.label(egui::RichText::new(crate::i18n::tr("No filter presets yet")).color(t.text_dim));
        }
        find.no_match(ui);
        // saving is not a preset: it waits until the search is cleared
        if find.filtering() {
            return;
        }
        ui.separator();
        if ui.add_enabled(filtering, egui::Button::new(crate::i18n::tr("Save Current Filter as Preset…"))).clicked() {
            crate::panels::dialogs::prompt(app, "Save Filter Preset", "Preset name", "", "filter.savePreset", json!({}), "name");
        }
    });
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    // one row when there is room, else the metadata pickers and actions go to a second row
    let two_rows = ui.available_width() < WIDE;
    let f = app.session.filter.clone();
    let values = app.caches.filter_values(&app.session.catalog);
    // the film pickers appear once the library holds a film note to pick (or a film filter is set), and take a row of their own
    let film_shown = !values.film_stocks.is_empty()
        || !values.film_cameras.is_empty()
        || !values.film_lenses.is_empty()
        || f.film_stock.is_some()
        || f.film_camera.is_some()
        || f.film_lens.is_some();
    let rows = if two_rows { 2.0 } else { 1.0 } + if film_shown { 1.0 } else { 0.0 };
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows * (HEIGHT - 8.0) + 8.0), Sense::hover());
    ui.painter().rect_filled(bar, 0.0, t.chrome);
    ui.painter().line_segment([bar.left_bottom(), bar.right_bottom()], Stroke::new(1.0, t.divider));
    register(ui, "filterbar", bar);
    let row = |ui: &mut egui::Ui, i: f32| {
        let r = Rect::from_min_size(bar.min + vec2(16.0, 4.0 + i * (HEIGHT - 8.0)), vec2(bar.width() - 32.0, HEIGHT - 8.0));
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
        c.spacing_mut().item_spacing.x = gap.inline;
        c
    };
    let mut row1 = row(ui, 0.0);
    let mut row2 = row(ui, 1.0);
    // the last row, holding the film pickers
    let mut film_row = row(ui, rows - 1.0);
    let ui = &mut row1;

    if toggle(
        ui,
        "timeline",
        app.ui.timeline.is_some(),
        "Capture Date Timeline",
        FilterGlyph::Icon { icon: Icon::Calendar, tint: Color32::TRANSPARENT },
    ) {
        let _ = app.run("view.timeline", json!({}));
    }
    // rating: operator + stars
    caption(ui, "Rating");
    let op_label = match f.rating_op {
        RatingOp::AtLeast => "≥",
        RatingOp::Exactly => "=",
        RatingOp::AtMost => "≤",
    };
    picker(
        app,
        ui,
        "ratingOp",
        op_label,
        false,
        [("≥  at least", "atLeast", RatingOp::AtLeast), ("=  exactly", "exactly", RatingOp::Exactly), ("≤  at most", "atMost", RatingOp::AtMost)]
            .into_iter()
            .map(|(l, k, op)| (l.to_string(), json!({"ratingOp": k}), f.rating_op == op))
            .collect(),
    );
    if let Some(r) = crate::rating::Rating::new("filter", f.rating).automation_ids("filter:star").filters().show(ui) {
        filter(app, json!({"rating": r}));
    }
    // the ratings ticked in the bottom bar's Stars dropdown (a set the stars can't show)
    if !f.ratings.is_empty() {
        ui.label(egui::RichText::new(super::quick_filters::stars_summary(&f)).font(Tokens::role(ui, TypeRole::Body)).color(t.text));
    }
    ui.add_space(gap.section);

    // flags (several can be on at once, like the bottom bar's flag buttons; always a `flags` set)
    caption(ui, "Flag");
    for (id, icon, flag, tip) in [
        ("pick", Icon::FlagPick, Flag::Pick, "Picked"),
        ("reject", Icon::FlagReject, Flag::Reject, "Rejected"),
        ("none", Icon::Circle, Flag::None, "Unflagged"),
    ] {
        let on = super::quick_filters::flag_lit(&f, flag);
        let color = match flag {
            Flag::Pick if on => t.pick,
            Flag::Reject if on => t.reject,
            _ => Color32::TRANSPARENT,
        };
        let icon = if on && flag == Flag::Pick { Icon::FlagPickFilled } else { icon };
        if toggle(ui, id, on, tip, FilterGlyph::Icon { icon, tint: color }) {
            filter(app, f.toggle_flag_patch(flag));
        }
    }
    ui.add_space(gap.section);

    // colour labels
    caption(ui, "Label");
    // several labels can be on at once (any of them matches); lit are those `label` and `labels` both let through
    let chosen: Vec<ColorLabel> = f.labels_shown().unwrap_or_default();
    for l in ColorLabel::ALL {
        let on = chosen.contains(&l);
        let name = format!("{l:?}").to_lowercase();
        let tip = crate::i18n::tr_format!("{} label (click more labels to show any of them)", crate::i18n::color_label(&app.session.catalog, l));
        if toggle(ui, &format!("label-{name}"), on, &tip, FilterGlyph::Swatch(label_color(l))) {
            let mut next = chosen.clone();
            if on {
                next.retain(|x| *x != l);
            } else {
                next.push(l);
            }
            next.sort();
            let names: Vec<String> = next.iter().map(|x| format!("{x:?}").to_lowercase()).collect();
            filter(app, json!({"label": Value::Null, "labels": names, "unlabeled": f.unlabeled_shown()}));
        }
    }
    // the photos without a label, one more choice of the same multi-select (#5028)
    let none_on = f.unlabeled_shown();
    if toggle(
        ui,
        "label-none",
        none_on,
        "No label (click labels too to show any of them)",
        FilterGlyph::Icon { icon: Icon::Circle, tint: Color32::TRANSPARENT },
    ) {
        let names: Vec<String> = chosen.iter().map(|x| format!("{x:?}").to_lowercase()).collect();
        filter(app, json!({"label": Value::Null, "labels": names, "unlabeled": !none_on}));
    }
    ui.add_space(gap.section);

    // The media-kind flow uses the SDK; all other filter controls keep their existing paths.
    kind_picker(app, ui);
    let edited_label = match f.edited {
        None => "Edited or not",
        Some(true) => "Edited",
        Some(false) => "Unedited",
    };
    picker(
        app,
        ui,
        "edited",
        edited_label,
        f.edited.is_some(),
        [("Edited or not", Value::Null, None), ("Edited", json!(true), Some(true)), ("Unedited", json!(false), Some(false))]
            .into_iter()
            .map(|(l, v, e)| (l.to_string(), json!({"edited": v}), f.edited == e))
            .collect(),
    );
    // originals and their virtual copies, apart from the file type so the two combine (#5029)
    let copy_label = match f.virtual_copy {
        None => "Originals and copies",
        Some(false) => "Originals",
        Some(true) => "Virtual copies",
    };
    picker(
        app,
        ui,
        "virtualCopy",
        copy_label,
        f.virtual_copy.is_some(),
        [("Originals and copies", Value::Null, None), ("Originals", json!(false), Some(false)), ("Virtual copies", json!(true), Some(true))]
            .into_iter()
            .map(|(l, v, c)| (l.to_string(), json!({"virtualCopy": v}), f.virtual_copy == c))
            .collect(),
    );

    // metadata pickers
    let ui: &mut egui::Ui = if two_rows { &mut row2 } else { &mut row1 };
    for (id, key, all_label, current, values) in [
        ("camera", "camera", "Camera", f.camera.clone(), values.cameras.clone()),
        ("lens", "lens", "Lens", f.lens.clone(), values.lenses.clone()),
        ("keyword", "keyword", "Keyword", f.keyword.clone(), values.keywords.clone()),
        ("filmStock", "filmStock", "Film stock", f.film_stock.clone(), values.film_stocks.clone()),
        ("filmCamera", "filmCamera", "Film camera", f.film_camera.clone(), values.film_cameras.clone()),
        ("filmLens", "filmLens", "Film lens", f.film_lens.clone(), values.film_lenses.clone()),
    ] {
        let film = id.starts_with("film");
        // a film picker is shown once the library holds a film note to pick
        if film && values.is_empty() && current.is_none() {
            continue;
        }
        let mut items = vec![(format!("Any {}", all_label.to_lowercase()), json!({key: Value::Null}), current.is_none())];
        items.extend(values.into_iter().map(|v| (v.clone(), json!({key: v.clone()}), current.as_deref() == Some(v.as_str()))));
        let shown = current.clone().unwrap_or_else(|| all_label.to_string());
        let shown = if shown.chars().count() > 22 { format!("{}…", shown.chars().take(21).collect::<String>()) } else { shown };
        picker(app, if film { &mut film_row } else { &mut *ui }, id, &shown, current.is_some(), items);
    }

    // Missing values are independent of exact camera, lens and keyword filters.
    let mut items = vec![("Any photo".into(), json!({"missing": Value::Null}), f.missing.is_none())];
    items.extend(
        lightcraft_catalog::rules::MISSING_FIELDS
            .iter()
            .map(|&(key, label)| (label.to_owned(), json!({"missing": key}), f.missing.as_deref() == Some(key))),
    );
    let selected = f.missing.as_deref().and_then(|field| lightcraft_catalog::rules::choice_label("missing", field));
    picker(app, ui, "missing", selected.unwrap_or("Missing"), selected.is_some(), items);

    // save / clear
    ui.add_space(gap.section);
    let filtering = app.session.filter != Default::default();
    if filter_action(ui, "button:filterSave", "Save as Smart Album…", filtering) {
        let _ = app.run("dialog.newSmartAlbum", json!({}));
    }
    if filter_action(ui, "button:filterClear", "Clear", filtering) {
        app.ui.search.clear();
        let _ = app.run("library.clearFilter", json!({}));
    }
    // filter presets: apply one, save the current filter, delete
    presets_menu(app, ui, filtering);
}
