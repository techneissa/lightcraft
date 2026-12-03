//! Favourite sliders: right-click a slider in the Edit or Masks tab to add it to (or remove it from) that tab's
//! Favorites section, which shows the real sliders together at the top of the tab. Each tab has its own list, kept in
//! the app's preferences (`UiState::edit_favorites`, `UiState::mask_favorites`), never in a photo's edit.
//!
//! The shared slider (`widgets::slider_named`) offers the menu wherever a tab has opened a scope with [`enter`]; the
//! menu only queues a request ([`request`]) because a slider has no app, and the tab applies it with [`apply_pending`]
//! through the `favorites.set` command, so scripts reach the same lists.

use egui::{Context, Response, Ui};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::widgets::register;

/// A tab with a list of favourite sliders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Edit,
    Masks,
}

impl Tab {
    pub const ALL: [Tab; 2] = [Tab::Edit, Tab::Masks];

    pub fn id(self) -> &'static str {
        match self {
            Tab::Edit => "edit",
            Tab::Masks => "masks",
        }
    }

    pub fn from_id(id: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.id() == id)
    }

    /// The key a slider with spec id `spec_id` is kept under in this tab's list, when the tab can show it as a favourite.
    /// The Edit tab's relative temperature and tint (rendered files) are the Kelvin controls' favourites.
    pub fn key_of(self, spec_id: &str) -> Option<String> {
        match self {
            Tab::Edit => {
                let key = match spec_id {
                    "wb.tempRel" => "wb.temp",
                    "wb.tintRel" => "wb.tint",
                    other => other,
                };
                lightcraft_develop::controls::find(key).map(|_| key.to_string())
            }
            Tab::Masks => crate::panels::masking::favorite_key(spec_id).map(str::to_string),
        }
    }
}

impl crate::UiState {
    /// The favourite sliders of `tab`, in the order they were added.
    pub fn favorites(&self, tab: Tab) -> &[String] {
        match tab {
            Tab::Edit => &self.edit_favorites,
            Tab::Masks => &self.mask_favorites,
        }
    }

    pub fn is_favorite(&self, tab: Tab, key: &str) -> bool {
        self.favorites(tab).iter().any(|k| k == key)
    }

    /// Add `key` to `tab`'s favourites, or remove it. Returns whether it is a favourite now.
    pub fn set_favorite(&mut self, tab: Tab, key: &str, on: bool) -> bool {
        let list = match tab {
            Tab::Edit => &mut self.edit_favorites,
            Tab::Masks => &mut self.mask_favorites,
        };
        list.retain(|k| k != key);
        if on {
            list.push(key.to_string());
        }
        on
    }
}

// ------------------------------------------------------------------ what the slider sees

/// The tab a slider is drawn in, and its favourites, while a panel has a scope open.
#[derive(Clone)]
struct Scope {
    tab: Tab,
    favorites: std::sync::Arc<[String]>,
}

fn scope_key() -> egui::Id {
    egui::Id::unique("lightcraft-favorite-scope")
}

/// Sliders drawn from here on offer "Add to Favorites" for `tab`, until [`leave`].
pub(crate) fn enter(ctx: &Context, app: &LightcraftApp, tab: Tab) {
    let scope = Scope { tab, favorites: app.ui.favorites(tab).into() };
    ctx.data_mut(|d| d.insert_temp(scope_key(), scope));
}

pub(crate) fn leave(ctx: &Context) {
    ctx.data_mut(|d| d.remove::<Scope>(scope_key()));
}

fn pending_key() -> egui::Id {
    egui::Id::unique("lightcraft-favorite-requests")
}

/// Ask for `key` to be (`on`) or not be a favourite of `tab`; [`apply_pending`] does it.
fn request(ctx: &Context, tab: Tab, key: String, on: bool) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<(Tab, String, bool)>>(pending_key()).push((tab, key, on)));
}

/// Run what the menus of this frame asked for. A tab calls it once it has drawn its sliders.
pub(crate) fn apply_pending(app: &mut LightcraftApp, ctx: &Context) {
    let asked: Vec<(Tab, String, bool)> = ctx.data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<Vec<(Tab, String, bool)>>(pending_key())));
    for (tab, key, on) in asked {
        let _ = app.run("favorites.set", json!({"tab": tab.id(), "control": key, "favorite": on}));
    }
}

/// The right-click menu of a slider row (spec id `spec_id`, widget `id`): on its `parts` (track, name, value) while it
/// is enabled, on the whole `row` when it is greyed (those parts take no clicks then, and a favourite that is greyed
/// must still be removable). Does nothing where no scope is open or the tab can't list the slider.
pub(crate) fn row_menu(ui: &Ui, spec_id: &str, id: egui::Id, parts: [&Response; 3], row: egui::Rect, enabled: bool) {
    let offered = ui.ctx().data(|d| d.get_temp::<Scope>(scope_key())).is_some_and(|scope| scope.tab.key_of(spec_id).is_some());
    if !offered {
        return;
    }
    if enabled {
        slider_menu(ui, spec_id, &parts);
    } else {
        let whole = ui.interact(row, id.with("favorite-menu"), egui::Sense::click());
        slider_menu(ui, spec_id, &[&whole]);
    }
}

/// The right-click menu of a slider (spec id `spec_id`) on each of `targets`: its row's parts. It adds the slider to
/// the open scope's favourites or removes it, and does nothing outside a scope or for a slider the tab can't list.
/// The menu key or Shift+F10 opens it from the keyboard while a part has focus.
pub(crate) fn slider_menu(ui: &Ui, spec_id: &str, targets: &[&Response]) {
    let Some(scope) = ui.ctx().data(|d| d.get_temp::<Scope>(scope_key())) else { return };
    let Some(key) = scope.tab.key_of(spec_id) else { return };
    let on = scope.favorites.contains(&key);
    for response in targets {
        let menu_key = response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Menu) || (i.modifiers.shift && i.key_pressed(egui::Key::F10)));
        if menu_key {
            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(response));
        }
        crate::widgets::context_menu(response, |ui| {
            let label = crate::i18n::tr(if on { "Remove from Favorites" } else { "Add to Favorites" });
            let item = ui.button(label);
            register(ui, "sliderMenu:favorite", item.rect);
            if item.clicked() {
                request(ui.ctx(), scope.tab, key.clone(), !on);
                ui.close();
            }
        });
    }
}

// ------------------------------------------------------------------ the command

/// `favorites.set` and `favorites.get`.
pub fn command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let tab = |p: &Value| -> Result<Tab, String> {
        let name = p.get("tab").and_then(Value::as_str).ok_or_else(|| format!("{id}: `tab` is needed (edit or masks)"))?;
        Tab::from_id(name).ok_or_else(|| format!("{id}: unknown tab `{name}` (edit or masks)"))
    };
    let lists = |app: &LightcraftApp| json!({"edit": app.ui.favorites(Tab::Edit), "masks": app.ui.favorites(Tab::Masks)});
    match id {
        "favorites.get" => Some(Ok(lists(app))),
        "favorites.set" => Some(tab(p).and_then(|tab| {
            let control = p.get("control").and_then(Value::as_str).ok_or_else(|| format!("{id}: `control` is needed"))?;
            let key = tab.key_of(control).ok_or_else(|| format!("{id}: `{control}` is not a slider the {} tab can list", tab.id()))?;
            // (`favorite` leaves out: toggle)
            let on = match p.get("favorite") {
                None | Some(Value::Null) => !app.ui.is_favorite(tab, &key),
                Some(Value::Bool(b)) => *b,
                Some(other) => return Err(format!("{id}: `favorite` must be true or false, not {other}")),
            };
            app.ui.set_favorite(tab, &key, on);
            Ok(json!({"tab": tab.id(), "control": key, "favorite": on, "favorites": app.ui.favorites(tab)}))
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::Tab;
    use crate::state::UiState;

    /// Favourites are an app preference: they must come back after a restart, and a tab's list must not leak into the
    /// other's (a slider favoured in Edit would otherwise show in Masks, and the reverse).
    #[test]
    fn favorites_survive_saving_and_each_tab_keeps_its_own() {
        let mut state = UiState::default();
        state.set_favorite(Tab::Edit, "light.exposure", true);
        state.set_favorite(Tab::Edit, "color.vibrance", true);
        state.set_favorite(Tab::Masks, "exposure", true);
        state.set_favorite(Tab::Edit, "light.exposure", false);

        let back: UiState = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        assert_eq!(back.favorites(Tab::Edit), ["color.vibrance"]);
        assert_eq!(back.favorites(Tab::Masks), ["exposure"]);
        // a key means a slider of its own tab only
        assert!(Tab::Edit.key_of("exposure").is_none() && Tab::Masks.key_of("light.exposure").is_none());
    }
}
