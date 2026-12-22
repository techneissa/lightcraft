//! The compact text field (fork): an egui one in a font, colour, margin and alignment of the caller's, for the places
//! the framework's field doesn't fit in: a slider's value, a name edited in its own row, a dense table. Any of
//! [`TextField::font`], [`TextField::text_color`], [`TextField::margin`] or [`TextField::horizontal_align`] asks for it.
//! It behaves as the framework's field does (Esc, Return, leaving, select on focus, the edit menu).

use egui::Ui;

use super::{Ending, TextField, TextFieldResponse, id};

/// How a compact field looks.
#[derive(Clone, Default)]
pub(super) struct Style {
    font: Option<egui::FontId>,
    color: Option<egui::Color32>,
    align: Option<egui::Align>,
    margin: Option<egui::Margin>,
}

impl Style {
    /// `edit` in this look; what is not set stays egui's.
    fn apply(self, mut edit: egui::TextEdit<'_>) -> egui::TextEdit<'_> {
        if let Some(font) = self.font {
            edit = edit.font(font);
        }
        if let Some(color) = self.color {
            edit = edit.text_color(color);
        }
        if let Some(align) = self.align {
            edit = edit.align(egui::Align2([align, egui::Align::Min]));
        }
        if let Some(margin) = self.margin {
            edit = edit.margin(margin);
        }
        edit
    }
}

impl TextField<'_> {
    /// The compact field in the interface's own font (for a field inside an egui popup, which the framework's field
    /// can't take the keyboard in).
    pub fn compact(mut self) -> Self {
        self.compact.get_or_insert_default();
        self
    }

    pub fn font(mut self, font: egui::FontId) -> Self {
        self.compact.get_or_insert_default().font = Some(font);
        self
    }

    pub fn text_color(mut self, color: egui::Color32) -> Self {
        self.compact.get_or_insert_default().color = Some(color);
        self
    }

    pub fn horizontal_align(mut self, align: egui::Align) -> Self {
        self.compact.get_or_insert_default().align = Some(align);
        self
    }

    pub fn margin(mut self, margin: egui::Margin) -> Self {
        self.compact.get_or_insert_default().margin = Some(margin);
        self
    }

    /// The field's remembered state at the start of a pass: a field not drawn on the previous pass starts afresh,
    /// a begun edit or a choice made from the menu last frame is carried out, and a field focused by the previous
    /// pass selects its text when it asks to.
    fn prepare(&self, ui: &mut Ui, id: egui::Id) -> Memo {
        let mut memo: Memo = ui.data_mut(|d| d.get_temp(id.with("compact-memo"))).unwrap_or_default();
        // a field not drawn last frame (its dialog or panel closed) starts afresh: an edit, a menu
        // or a choice from it that was under way is gone with it
        let pass = ui.ctx().cumulative_pass_nr();
        if memo.pass.checked_add(1) != Some(pass) {
            memo = Memo::default();
        }
        memo.pass = pass;
        if self.begin_edit {
            memo.before = Some(self.text.clone());
            memo.select_on_release = false;
            ui.memory_mut(|m| m.request_focus(id));
            select_all(ui.ctx(), id, self.text);
        }
        // a choice from the menu last frame: the field takes the focus back and does it, with
        // egui's own handling of the clipboard events (a password is never copied)
        if let Some(action) = memo.action.take() {
            ui.memory_mut(|m| m.request_focus(id));
            match action {
                Action::Cut => ui.input_mut(|i| i.events.push(egui::Event::Cut)),
                Action::Copy => ui.input_mut(|i| i.events.push(egui::Event::Copy)),
                // only the host can read the clipboard: it answers with a paste event
                Action::Paste => ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste),
                Action::SelectAll => select_all(ui.ctx(), id, self.text),
                Action::Refocus => {}
            }
        }
        // A field focused by the previous pass (a dialog asks after drawing it) must already
        // select its text on the pass that carries the first keystroke: egui processes text
        // inside `ui.add`, before the after-add branch below could select, leaving the new text
        // inserted into the old. A press may go on to drag a selection, so it keeps the
        // after-add path; an edit already under way keeps its pre-edit text for Esc.
        let focused_at_start = ui.memory(|m| m.has_focus(id));
        if focused_at_start && memo.before.is_none() && self.select_on_focus && !ui.input(|i| i.pointer.any_down()) {
            memo.before = Some(self.text.clone());
            select_all(ui.ctx(), id, self.text);
        }
        memo
    }

    /// Draw the field and return its response, any ending this frame, and whether an edit is
    /// under way. Per-frame state keeps the pre-edit text for Esc, the selection across the
    /// context menu, and select-on-focus; single-line Enter ends the edit, and focus loss ends it
    /// except when the focus went to the field's own menu (a choice from the menu resumes the
    /// edit). The menu offers cut/copy/paste/select-all (paste is omitted on the web; egui also
    /// handles their keyboard shortcuts), and a field not drawn on the previous pass starts clean.
    pub(super) fn show_compact(self, ui: &mut Ui) -> TextFieldResponse {
        let id = id(self.widget);
        let pass = ui.ctx().cumulative_pass_nr();
        let mut memo = self.prepare(ui, id);
        let style = self.compact.clone().unwrap_or_default();
        let name = self.label.clone().or_else(|| self.hint.clone());
        let mut edit = if self.multiline { egui::TextEdit::multiline(self.text) } else { egui::TextEdit::singleline(self.text) };
        edit = edit.id(id);
        if let Some(hint) = self.hint {
            edit = edit.hint_text(hint);
        }
        if let Some(w) = self.width {
            edit = edit.desired_width(w);
        }
        edit = style.apply(edit);
        if let Some(rows) = self.rows {
            edit = edit.desired_rows(rows);
        }
        let escape = crate::widgets::escape_pressed(ui.ctx());
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let tab = ui.input(|i| i.key_pressed(egui::Key::Tab));
        // (the framework kept the Escape that ends an egui field's focus)
        if escape && !memo.menu_open && ui.memory(|m| m.has_focus(id)) {
            ui.memory_mut(|m| m.surrender_focus(id));
        }
        // a right-click places the cursor as a left one does: the selection the menu acts on
        // would be gone
        let right = ui.input(|i| i.pointer.button_down(egui::PointerButton::Secondary) || i.pointer.button_released(egui::PointerButton::Secondary));
        let selection = egui::text_edit::TextEditState::load(ui.ctx(), id).and_then(|s| s.cursor.char_range());
        let mut response = ui.add(edit);
        // screen readers: the field by its caption, even once it holds text (egui names it by
        // nothing but its contents)
        if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
            ui.ctx().accesskit_node_builder(response.id, |node| node.set_label(name));
        }
        // The menu may take focus on a primary-button release. egui collapses a
        // TextEdit selection when focus leaves; retain the range our own menu acts on.
        if right && response.contains_pointer() || memo.menu_open && !ui.memory(|m| m.has_focus(id)) {
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state.cursor.set_char_range(selection);
            state.store(ui.ctx(), id);
        }
        crate::widgets::register_response(self.widget, response.rect, &response);
        // egui's own focus: `Response::has_focus` is also false while the window is in the
        // background (another app in front), which neither ends nor restarts an edit
        let focused = ui.memory(|m| m.has_focus(id));
        // The opening press may place a cursor; keep the original selected, never replacement text.
        if self.begin_edit && focused && !response.changed() {
            select_all(ui.ctx(), id, self.text);
        }

        // an edit not under way (none, or one cut short when the field went away) is forgotten
        let in_menu = memo.away || memo.menu_open || memo.action.is_some();
        if !focused && !response.lost_focus() && !in_menu {
            memo.before = None;
        }
        // the start of an edit (not the focus coming back from the menu)
        let pressing = ui.input(|i| i.pointer.any_down());
        if focused && memo.before.is_none() {
            memo.before = Some(self.text.clone());
            if self.select_on_focus {
                // a press that took the focus may go on to drag a selection: wait for its release
                if pressing {
                    memo.select_on_release = true;
                } else {
                    select_all(ui.ctx(), id, self.text);
                }
            }
        }
        if memo.select_on_release && !pressing {
            memo.select_on_release = false;
            // a plain click selects everything; a drag keeps what it selected
            if focused && !has_selection(ui.ctx(), id) {
                select_all(ui.ctx(), id, self.text);
            }
        }
        let menu_was_open = memo.menu_open;
        // a click on a greyed-out item does nothing, as in a native menu: only a choice or a click
        // outside closes it (not the right-click that moves the menu within the field, #1877)
        // (while photos are carried a right-click opens no menu: that is not what the person is doing)
        memo.menu_open = !(response.secondary_clicked() && crate::widgets::carrying(ui.ctx()))
            && egui::Popup::context_menu(&response)
                .close_behavior(crate::widgets::context_menu_close(&response, egui::PopupCloseBehavior::CloseOnClickOutside))
                .show(|ui| menu(ui, self.widget, id, self.text, &mut memo.action))
                .is_some();

        let mut ending = None;
        let close_menu = |ui: &Ui| egui::Popup::close_id(ui.ctx(), egui::Popup::default_response_id(&response));
        // egui reports a lost focus on two frames: only an edit under way ends
        if response.lost_focus() && memo.before.is_some() {
            if escape && menu_was_open {
                // Esc closes only the menu, as in native menus: the field takes the focus back
                memo.action = Some(Action::Refocus);
            } else if escape {
                if let Some(before) = memo.before.take()
                    && *self.text != before
                {
                    *self.text = before;
                    response.mark_changed();
                }
                ending = Some(Ending::Escape);
            } else if enter && !self.multiline {
                ending = Some(Ending::Return);
                close_menu(ui);
            } else if menu_was_open || memo.menu_open || memo.action.is_some() {
                // the click went to the menu: the edit goes on once the menu is done with
                memo.away = true;
            } else {
                ending = Some(Ending::Away);
            }
        } else if memo.away && escape && memo.action.is_none() {
            // Esc with the focus in the menu (Tab took it there) closes only the menu
            memo.action = Some(Action::Refocus);
            memo.away = false;
        } else if memo.away && !memo.menu_open && memo.action.is_none() && !focused {
            // the menu closed without a choice: the click outside it left the field
            ending = Some(Ending::Away);
        }
        if focused {
            memo.away = false;
        }
        if ending.is_some() {
            memo = Memo { pass, ..Memo::default() };
        }
        let editing = ending.is_none() && (focused || memo.away || memo.menu_open || memo.action.is_some());
        ui.data_mut(|d| {
            d.insert_temp(id.with("compact-memo"), memo);
            // what `was_editing` reads, for either kind of field
            d.insert_temp(id.with("memo"), super::Memo { editing, pass });
        });
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let left_by_tab = real && ending == Some(Ending::Away) && tab;
        // a declared save, as the framework's field hands it over (or keeps it for a field that went away)
        let save = if real
            && ui.is_enabled()
            && let Some(declare) = self.saves
        {
            let kept = matches!(ending, Some(Ending::Return | Ending::Away));
            let declared = (editing || kept).then(|| declare(self.text)).flatten();
            super::record_save(ui.ctx(), id, editing, kept, declared)
        } else {
            None
        };
        TextFieldResponse { response, ending, editing, left_by_tab, save }
    }
}

/// What a field remembers between frames.
#[derive(Clone, Default)]
struct Memo {
    /// The text when the edit started, for Esc.
    before: Option<String>,
    /// The context menu was open at the end of the frame.
    menu_open: bool,
    /// The menu's choice, done next frame.
    action: Option<Action>,
    /// The focus left for the menu: the edit ends if the menu closes without a choice.
    away: bool,
    /// The field took the focus with select-on-focus under a press: select all on its release,
    /// unless it dragged a selection.
    select_on_release: bool,
    /// The frame (egui pass) the field was last drawn in.
    pass: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Cut,
    Copy,
    Paste,
    SelectAll,
    /// Only take the focus back (Esc closed the menu).
    Refocus,
}

fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), end)));
    state.store(ctx, id);
}

/// Some text is selected in the field.
fn has_selection(ctx: &egui::Context, id: egui::Id) -> bool {
    egui::text_edit::TextEditState::load(ctx, id).and_then(|s| s.cursor.char_range()).is_some_and(|r| !r.is_empty())
}

/// The field's context menu: Cut, Copy, Paste, Select All, with the keyboard's shortcuts beside them.
fn menu(ui: &mut Ui, widget: &str, id: egui::Id, text: &str, action: &mut Option<Action>) {
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let selected = has_selection(ui.ctx(), id);
    let items = [
        (Action::Cut, "cut", "Cut", "Cmd+X", selected),
        (Action::Copy, "copy", "Copy", "Cmd+C", selected),
        // a browser only pastes from its own paste event, never on request
        (Action::Paste, "paste", "Paste", "Cmd+V", !cfg!(target_arch = "wasm32")),
        (Action::SelectAll, "selectAll", "Select All", "Cmd+A", !text.is_empty()),
    ];
    for (a, key, label, shortcut, enabled) in items {
        if a == Action::Paste && cfg!(target_arch = "wasm32") {
            continue;
        }
        if a == Action::SelectAll {
            ui.separator();
        }
        let button = egui::Button::new(crate::i18n::tr(label)).shortcut_text(crate::menubar::shortcut_text(shortcut, mac));
        let r = ui.add_enabled(enabled, button);
        crate::widgets::register(ui, format!("{widget}:{key}"), r.rect);
        if r.clicked() {
            *action = Some(a);
            ui.close();
        }
    }
}
