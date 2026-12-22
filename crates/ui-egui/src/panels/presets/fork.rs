//! The Presets panel as cards, and its picker (`fork/merging.md`).

use std::sync::Arc;

use craft::ui::contract::{Props as _, Show as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::{Color32, Rect, vec2};
use lightcraft_develop::Preset;
use lightcraft_engine::presets::PresetList;
use serde_json::json;

use super::{AppliedByPhoto, AppliedPreset, Group, THUMB_EDGE, sdk};
use crate::theme::Tokens;
use crate::widgets::preset_grid::{Grid, Item};
use crate::widgets::register;
use crate::{HoverPreview, LightcraftApp};

/// What the panel's rows and cards share about the group being drawn.
pub(super) struct Shared<'a> {
    /// The Favorites section (a starred preset is listed in it and in its group).
    pub(super) favorites: bool,
    pub(super) active: Option<lightcraft_catalog::PhotoId>,
    pub(super) amt_id: egui::Id,
    pub(super) groups: &'a [Group],
}

/// The group's presets as cards: each one's picture (the active photo with the preset), its name and, for a portrait
/// preset, whom it follows. `marked` is the preset the photo was given.
pub(super) fn cards(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    shared: &Shared,
    grp: &Group,
    photo: lightcraft_catalog::PhotoId,
    marked: Option<&str>,
    group: (&str, bool),
) {
    let t = Tokens::get(ui.ctx());
    let listed: Vec<usize> = grp.items.iter().copied().filter(|i| app.session.presets.get(*i).is_some()).collect();
    let items: Vec<Item> = listed
        .iter()
        .filter_map(|&i| app.session.presets.get(i))
        .map(|pr| Item {
            // a starred preset is listed twice: in Favorites and in its group
            key: if shared.favorites { format!("presetFavorite:{}", pr.id) } else { format!("preset:{}", pr.id) },
            name: crate::i18n::builtin_label(&pr.name, pr.builtin).to_string(),
            // a portrait preset says whom it follows, or All Faces (fork, `fork/portrait-presets.md`)
            label: super::super::portrait::preset_tag(pr).unwrap_or_default(),
            applied: marked == Some(pr.id.as_str()),
            dim: false,
            // renamed in place (in its group's card; a starred preset's second card shows the old name)
            editing: !shared.favorites && app.ui.rename_row.as_ref().is_some_and(|rr| rr.kind == crate::inline_rename::Kind::Preset(pr.id.clone())),
            hosted: false,
        })
        .collect();
    Grid::new(("presets", group.1, group.0)).inset(16.0, 16.0).show(ui, &items, |ui, n, card| {
        let (Some(&i), Some(item)) = (listed.get(n), items.get(n)) else { return };
        let Some(pr) = app.session.presets.get(i).cloned() else { return };
        let resp = &card.resp;
        if item.applied {
            register(ui, "presetApplied", card.rect);
        }
        // the preview is what a click commits: the same composition as `preset.apply` (`Session::preset_applied`)
        // (a measuring pass only needs the layout)
        let look = if crate::widgets::measuring(ui) { None } else { app.session.preset_applied(photo, &pr, 1.0) };
        if let Some(s) = look.as_ref()
            && let Some(job) = app.session.variant_job(photo, s, THUMB_EDGE)
            && let Some(tex) = app.renderer.variant(job)
        {
            card.paint_picture(ui, tex.id(), tex.size);
        }
        if item.editing {
            let kind = crate::inline_rename::Kind::Preset(pr.id.clone());
            let field = Rect::from_min_size(card.text.min, vec2(card.text.width(), 24.0));
            crate::inline_rename::field(app, ui, &kind, field);
        }
        if pr.favorite {
            let star = card.corner(vec2(18.0, 18.0), 4.0);
            ui.painter().circle_filled(star.center(), 10.0, Color32::from_black_alpha(110));
            crate::rating::paint_star(ui.painter(), star.shrink(2.0), true, t.star);
        }
        let look = look.filter(|_| !item.editing && resp.hovered());
        preset_actions(app, ui, resp, &pr, &item.name, look, !item.editing && resp.clicked(), shared);
    });
}

/// What a row or card of a preset does: previews it in the loupe while the pointer rests on it, applies it on a click and
/// opens its menu. `look` is the preview's settings (`None`: nothing to preview), `clicked` whether it was clicked.
#[allow(clippy::too_many_arguments)]
pub(super) fn preset_actions(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    pr: &Preset,
    name: &str,
    look: Option<lightcraft_develop::DevelopSettings>,
    clicked: bool,
    shared: &Shared,
) {
    if crate::widgets::measuring(ui) {
        return;
    }
    let (pid, fav, active, amt_id) = (pr.id.clone(), pr.favorite, shared.active, shared.amt_id);
    // resting on a preset previews it in the loupe (no history entry)
    if resp.hovered()
        && let Some(s) = look
    {
        let label = crate::i18n::tr_format!("Preset: {name}", name = name);
        app.hover_preview = Some(HoverPreview { label: label.clone(), settings: s });
        if let Some(id) = active {
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("last-preset-hover"), (id, pr.clone(), label)));
        }
    }
    // the release that ends carrying a keyword or photos is their drop, not a pick of the preset under it
    let carrying = app.ui.dragging_keyword.is_some() || app.ui.dragging_photos.is_some() || crate::widgets::carrying(ui.ctx());
    if clicked
        && !carrying
        && let Ok(applied) = app.run("preset.apply", json!({"id": pid, "amount": 100}))
    {
        AppliedByPhoto::remember(ui.ctx(), &app.session, &pid);
        ui.data_mut(|d| d.insert_temp(amt_id, AppliedPreset::new(&app.session, pid.clone(), 100.0)));
        ui.data_mut(|d| d.remove::<(lightcraft_catalog::PhotoId, Preset, String)>(egui::Id::unique("last-preset-hover")));
        let text = crate::i18n::tr_format!("Preset: {name}", name = name);
        crate::macos_colour::picker::preset_applied(app, ui.ctx(), text, &applied);
    }
    let (builtin, group) = (pr.builtin, pr.group.clone());
    sdk::context_menu(ui, resp, name, |ui| {
        if MenuItem::new(crate::i18n::tr(if fav { "Remove from Favorites" } else { "Add to Favorites" })).show(ui).ran {
            let _ = app.run("preset.favorite", json!({"id": pid}));
        }
        if builtin {
            return;
        }
        Divider::horizontal().show(ui);
        if MenuItem::new(crate::i18n::tr("Update with Current Settings")).enabled(app.session.active().is_some()).show(ui).ran {
            match app.run("preset.update", json!({"id": pid})) {
                Ok(_) => app.toast(ui.ctx(), crate::i18n::tr_format!("Updated “{name}”", name = name)),
                Err(e) => app.toast(ui.ctx(), e),
            }
        }
        if MenuItem::new(crate::i18n::tr("Rename…")).show(ui).ran {
            crate::inline_rename::begin(app, crate::inline_rename::Kind::Preset(pid.clone()));
        }
        Menu::submenu_row(ui, crate::i18n::tr("Move to Group"), |ui, _| {
            for g in shared.groups.iter().filter(|x| x.user && x.name != group).map(|x| &x.name) {
                if MenuItem::new(g.clone()).show(ui).ran {
                    let _ = app.run("preset.move", json!({"id": pid, "group": g}));
                }
            }
            if MenuItem::new(crate::i18n::tr("New Group…")).show(ui).ran {
                crate::panels::dialogs::prompt(app, "Move Preset to New Group", "Group name", "", "preset.move", json!({"id": pid}), "group");
            }
        });
        Divider::horizontal().show(ui);
        if MenuItem::new(crate::i18n::tr("Delete Preset")).show(ui).ran {
            let _ = app.run("preset.delete", json!({"id": pid}));
        }
    });
}

/// The presets as the rows of a picker (a combo box's list), in list order with a header row
/// wherever the group changes. Only the rows in view are built (10 000+ presets made an open
/// picker take seconds a frame). Returns the id of the preset clicked.
pub fn picker_rows(ui: &mut egui::Ui, salt: &str, presets: &PresetList, selected: Option<&str>) -> Option<String> {
    let id = egui::Id::unique("preset-picker-rows");
    let rows = match ui.ctx().data(|d| d.get_temp::<(u64, Arc<Vec<PickRow>>)>(id)) {
        Some((generation, rows)) if generation == presets.generation() => rows,
        _ => {
            let mut rows = Vec::with_capacity(presets.len() + 16);
            let mut group: Option<&str> = None;
            for (i, p) in presets.iter().enumerate() {
                if group != Some(p.group.as_str()) {
                    group = Some(&p.group);
                    rows.push(PickRow::Header(crate::i18n::builtin_label(&p.group, p.builtin).to_string()));
                }
                rows.push(PickRow::Preset(i));
            }
            let rows = Arc::new(rows);
            ui.ctx().data_mut(|d| d.insert_temp(id, (presets.generation(), rows.clone())));
            rows
        }
    };
    let row_h = ui.spacing().interact_size.y;
    let mut out = None;
    egui::ScrollArea::vertical().id_salt(("preset-picker", salt)).max_height(300.0).auto_shrink([false, true]).show_rows(
        ui,
        row_h,
        rows.len(),
        |ui, range| {
            for row in rows.get(range).unwrap_or_default() {
                let size = vec2(ui.available_width(), row_h);
                match row {
                    PickRow::Header(g) => {
                        ui.add_sized(size, egui::Label::new(egui::RichText::new(g).size(10.5).weak()));
                    }
                    PickRow::Preset(i) => {
                        let Some(p) = presets.get(*i) else { continue };
                        let label = crate::i18n::builtin_label(&p.name, p.builtin);
                        if ui.add_sized(size, egui::Button::selectable(selected == Some(p.id.as_str()), label)).clicked() {
                            out = Some(p.id.clone());
                        }
                    }
                }
            }
        },
    );
    out
}

#[derive(Clone)]
enum PickRow {
    /// A group's name (in the UI language for stock groups).
    Header(String),
    /// An index into the session's presets.
    Preset(usize),
}
