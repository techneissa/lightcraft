//! Keyboard shortcuts: parse `Cmd+Shift+X` style strings, apply the user's keymap (Help ▸
//! Keyboard Shortcuts, `app.setShortcut`) and dispatch UI and engine commands.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use egui::{Key, Modifiers};
use serde_json::{Value, json};

use crate::LightcraftApp;

/// The user's changes to the keymap: command id → shortcut (`""` = no shortcut). Saved with the
/// app settings (`ui.json`); commands not listed keep their declared shortcut.
pub type Keymap = BTreeMap<String, String>;

/// Shortcuts the app menu owns (Settings…, Quit), which no command can take.
pub const RESERVED: &[&str] = &["Cmd+,", "Cmd+Q"];

/// A command that can have a shortcut.
#[derive(Clone, Copy, Debug)]
pub struct Bindable {
    pub id: &'static str,
    pub label: &'static str,
    /// The declared shortcut. An engine command whose key a UI command wraps (e.g. `W` opens the
    /// White Balance Selector rather than sampling without a point) has none: the UI one owns it.
    pub default: Option<&'static str>,
}

/// Every command that can have a shortcut: UI commands, then engine commands (one entry per id).
pub fn bindable() -> &'static [Bindable] {
    static ALL: OnceLock<Vec<Bindable>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut v: Vec<Bindable> = Vec::new();
        for (id, label, sc, _) in crate::menus::ui_commands() {
            if !v.iter().any(|b| b.id == *id) {
                v.push(Bindable { id, label, default: *sc });
            }
        }
        let ui_keys: Vec<(Modifiers, Key)> = v.iter().filter_map(|b| b.default.and_then(parse)).collect();
        for c in lightcraft_engine::command_specs() {
            if v.iter().any(|b| b.id == c.id) {
                continue;
            }
            let default = c.shortcut.filter(|sc| parse(sc).is_some_and(|k| !ui_keys.contains(&k)));
            v.push(Bindable { id: c.id, label: c.label, default });
        }
        v
    })
}

pub fn find_bindable(id: &str) -> Option<&'static Bindable> {
    bindable().iter().find(|b| b.id == id)
}

/// The shortcut `id` has now: the user's choice (`""` = none), else the declared one. An entry
/// that doesn't parse (a hand-edited `ui.json`, a modifier-only key saved by an older build) is
/// ignored. The declared shortcut yields to a saved entry that gives its key to another known
/// command other than its contextual partner.
pub fn binding<'a>(keymap: &'a Keymap, id: &str, default: Option<&'a str>) -> Option<&'a str> {
    match keymap.get(id) {
        Some(sc) if sc.is_empty() => None,
        Some(sc) if crate::keybinds::chord::is_valid(sc) => Some(sc.as_str()),
        _ => default.filter(|sc| !assigned_elsewhere(keymap, id, sc)),
    }
}

/// Whether the keymap gives the key `sc` to a known command other than `id` and its contextual
/// partner.
fn assigned_elsewhere(keymap: &Keymap, id: &str, sc: &str) -> bool {
    let Some(key) = parse(sc) else { return false };
    saved_keys(keymap).any(|(other, k)| other != id && k == key && crate::keybinds::model::conditions::overlap(keymap, id, other).is_some())
}

/// The keys the keymap gives to known commands, with each command's id. Entries for commands this
/// build doesn't know and entries that don't parse are ignored.
pub(crate) fn saved_keys(keymap: &Keymap) -> impl Iterator<Item = (&str, (Modifiers, Key))> {
    keymap.iter().filter(|(id, _)| find_bindable(id).is_some()).filter_map(|(id, sc)| Some((id.as_str(), parse(sc)?)))
}

/// The effective shortcut of command `id` (`None` for unknown commands).
pub fn shortcut_of<'a>(keymap: &'a Keymap, id: &str) -> Option<&'a str> {
    find_bindable(id).and_then(|b| binding(keymap, id, b.default))
}

/// Commands that intentionally share a key. Each has a declared condition
/// ([`crate::keybinds::model::conditions::DECLARED`]) that excludes its partner's: Reject Photo and
/// Visualize Spots work outside the Crop tool, Swap Aspect and Lock Aspect Ratio inside it; in the
/// Map view H, `\`, O, ⌘K, `=` and `-` are the map's ([`MAP_ONLY`]) and the grids' commands on the
/// same keys (Remove, Show Original, the mask overlay, Add Keywords, thumbnail size) work elsewhere.
pub const CONTEXTUAL: &[(&str, &str)] = &[
    ("photo.reject", "crop.rotateAspect"),
    ("view.visualizeSpots", "crop.lockAspect"),
    ("panel.remove", "map.showPins"),
    ("view.showOriginal", "map.filterBar"),
    ("view.maskOverlay", "map.showLocations"),
    ("view.thumbSizeUp", "map.zoomIn"),
    ("view.thumbSizeDown", "map.zoomOut"),
    ("panel.addKeywords", "map.lockMarkers"),
];

/// Commands whose keys work in the Map view only (Lightroom Classic's Map module keys, plus H to
/// hide pins). There a map key wins over another command on the same key (H is Remove, `\` Show
/// Original, O the mask overlay and ⌘K Add Keywords elsewhere); outside it a map key does nothing.
pub const MAP_ONLY: &[&str] = &[
    "map.showPins",
    "map.lockMarkers",
    "map.filterBar",
    "map.showLocations",
    "map.zoomIn",
    "map.zoomOut",
    "map.fit",
    "map.location.new",
    "map.settings",
];

/// Commands other than `id` whose first shortcut is `sc` or overlaps it (a chord and the key that
/// leads it); contextual partners excepted. See [`crate::keybinds::model::conflicts`] for both slots.
pub fn conflicts(keymap: &Keymap, id: &str, sc: &str) -> Vec<&'static str> {
    use crate::keybinds::{chord, model};
    let Some(steps) = chord::parse_chord(sc) else { return vec![] };
    let mut ids: Vec<&'static str> = model::conflicts(keymap, id, &steps).into_iter().map(|(other, _)| other).collect();
    ids.dedup();
    ids
}

/// Give `id` the shortcut `sc` (`None` = no shortcut) in its first slot, taking it away from commands
/// that had the same key. Returns the commands that lost it. A chord is `Cmd+K C`.
pub fn assign(keymap: &mut Keymap, id: &str, sc: Option<&str>) -> Result<Vec<&'static str>, String> {
    let mut ids: Vec<&'static str> = crate::keybinds::model::assign(keymap, id, 0, sc)?.into_iter().map(|(other, _)| other).collect();
    ids.dedup();
    Ok(ids)
}

/// Store `sc` for `id`, dropping the entry when it equals the declared shortcut.
pub(crate) fn set(keymap: &mut Keymap, id: &str, sc: Option<&str>) {
    let default = find_bindable(id).and_then(|b| b.default);
    let same = match (sc, default) {
        (None, None) => true,
        (Some(a), Some(b)) => parse(a) == parse(b),
        _ => false,
    };
    if same {
        keymap.remove(id);
    } else {
        keymap.insert(id.to_string(), sc.unwrap_or_default().to_string());
    }
}

/// Restore the declared shortcut of `id` (and drop its second one), taking the declared key away
/// from a command the user gave it to.
pub fn reset(keymap: &mut Keymap, id: &str) -> Result<Vec<&'static str>, String> {
    let mut ids: Vec<&'static str> = crate::keybinds::model::reset(keymap, id)?.into_iter().map(|(other, _)| other).collect();
    ids.dedup();
    Ok(ids)
}

/// `app.setShortcut {id, shortcut?, slot?, when?, reset?}`: `shortcut` null or `""` removes it; `slot` is 1
/// (the primary shortcut, the default) or 2; a shortcut is one key (`Cmd+Shift+K`) or a chord of two
/// (`Cmd+K C`). `when` is the condition of the command (`view == detail && !textFocus`; null or `""`
/// = always), alone or with a shortcut; it limits both shortcuts. `reset` restores both slots and
/// the condition of the command.
pub fn set_shortcut(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use crate::keybinds::model::{self, conditions};
    let id = p.get("id").and_then(Value::as_str).ok_or("missing id")?;
    let keymap = &mut app.ui.settings.keymap;
    let reset = p.get("reset").and_then(Value::as_bool).unwrap_or(false);
    // the condition goes first, so the shortcut that follows is checked against it
    let when = match p.get("when") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.as_str())),
        Some(_) => return Err("when must be a string or null".into()),
    };
    if let Some(when) = when.filter(|_| !reset) {
        conditions::set(keymap, id, when)?;
    }
    let lost = if reset {
        let lost = model::reset(keymap, id)?;
        if let Some(when) = when {
            conditions::set(keymap, id, when)?;
        }
        lost
    } else {
        let slot = match p.get("slot") {
            None | Some(Value::Null) => 0,
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| n.checked_sub(1))
                .filter(|n| *n < model::SLOTS)
                .ok_or("slot must be 1 or 2")?,
        };
        match p.get("shortcut") {
            None if when.is_some() => Vec::new(),
            None => return Err("missing shortcut (null removes it)".into()),
            Some(Value::Null) => model::assign(keymap, id, slot, None)?,
            Some(Value::String(s)) => model::assign(keymap, id, slot, Some(s))?,
            Some(_) => return Err("shortcut must be a string or null".into()),
        }
    };
    let mut removed: Vec<&str> = lost.iter().map(|(other, _)| *other).collect();
    removed.dedup();
    let keymap = &app.ui.settings.keymap;
    // commands that share a key with this one while their conditions overlap (a condition set after
    // the keys were given can make that so)
    let mut clashing: Vec<&str> = (0..model::SLOTS)
        .filter_map(|slot| model::effective(keymap, id, slot).and_then(crate::keybinds::chord::parse_chord))
        .flat_map(|steps| model::conflicts(keymap, id, &steps))
        .map(|(other, _)| other)
        .collect();
    clashing.sort_unstable();
    clashing.dedup();
    Ok(json!({
        "id": id,
        "shortcut": shortcut_of(keymap, id),
        "shortcut2": model::effective(keymap, id, 1),
        "when": conditions::text(keymap, id),
        "removedFrom": removed,
        "conflictsWith": clashing,
    }))
}

/// ⌘ / ⇧ / ⌥ / ⌃ themselves: they modify a shortcut's key, they can't be it.
pub fn is_modifier(k: Key) -> bool {
    matches!(
        k,
        Key::ShiftLeft | Key::ShiftRight | Key::ControlLeft | Key::ControlRight | Key::AltLeft | Key::AltRight | Key::SuperLeft | Key::SuperRight
    )
}

/// The shortcut text for a key press (`Cmd+Shift+K`), or `None` for keys a shortcut can't name.
/// `Cmd` is ⌘ on macOS and Ctrl elsewhere; `Ctrl` is the macOS Control key.
pub fn format(m: Modifiers, k: Key) -> Option<String> {
    if is_modifier(k) {
        return None;
    }
    let key = match k {
        Key::Backspace | Key::Delete => "Delete",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::Equals => "=",
        Key::Minus => "-",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Quote => "'",
        Key::Comma => ",",
        Key::Backtick => "`",
        k => k.name(),
    };
    let mut s = String::new();
    if m.command || m.mac_cmd {
        s.push_str("Cmd+");
    }
    // off macOS Ctrl *is* Cmd; on macOS it is the separate Control key
    if m.ctrl && (m.mac_cmd || !m.command) {
        s.push_str("Ctrl+");
    }
    if m.alt {
        s.push_str("Alt+");
    }
    if m.shift {
        s.push_str("Shift+");
    }
    s.push_str(key);
    let back = parse(&s)?;
    let want = if k == Key::Delete { Key::Backspace } else { k };
    (back.1 == want).then_some(s)
}

/// Secondary key bindings for commands that already exist: `(shortcut, command id, params JSON)`.
/// They complement the primary shortcut declared on the command (Lightroom-desktop keys that our
/// primary keymap assigns elsewhere, see docs/ui-parity.md → Shortcuts). Shown in Help → Keyboard Shortcuts.
/// Commands with a plain second key are not here: their declared second shortcut is editable
/// ([`crate::keybinds::model::SECOND_DEFAULTS`]). What stays are keys that carry parameters or
/// repeat another key.
pub const ALIASES: &[(&str, &str, &str)] = &[
    // Shift+Tab hides all the panels, and brings back exactly those
    ("Shift+Tab", "view.allPanels", "{}"),
    ("Shift+Plus", "view.thumbSizeUp", "{}"),
    ("Shift+X", "photo.flag", r#"{"flag": "reject", "advance": true}"#),
    ("Shift+Z", "photo.flag", r#"{"flag": "pick", "advance": true}"#),
    ("Shift+U", "photo.flag", r#"{"flag": "none", "advance": true}"#),
    ("Shift+6", "photo.label", r#"{"label": "red", "advance": true}"#),
    ("Shift+7", "photo.label", r#"{"label": "yellow", "advance": true}"#),
    ("Shift+8", "photo.label", r#"{"label": "green", "advance": true}"#),
    ("Shift+9", "photo.label", r#"{"label": "blue", "advance": true}"#),
    // keyword set: ⌥1–⌥9 toggle the current set's keywords on the selection
    ("Alt+1", "keyword.toggleFromSet", r#"{"index": 1}"#),
    ("Alt+2", "keyword.toggleFromSet", r#"{"index": 2}"#),
    ("Alt+3", "keyword.toggleFromSet", r#"{"index": 3}"#),
    ("Alt+4", "keyword.toggleFromSet", r#"{"index": 4}"#),
    ("Alt+5", "keyword.toggleFromSet", r#"{"index": 5}"#),
    ("Alt+6", "keyword.toggleFromSet", r#"{"index": 6}"#),
    ("Alt+7", "keyword.toggleFromSet", r#"{"index": 7}"#),
    ("Alt+8", "keyword.toggleFromSet", r#"{"index": 8}"#),
    ("Alt+9", "keyword.toggleFromSet", r#"{"index": 9}"#),
];

pub fn parse(s: &str) -> Option<(Modifiers, Key)> {
    let mut m = Modifiers::NONE;
    let mut key = None;
    for part in s.split('+') {
        match part {
            "Cmd" => m.command = true,
            "Shift" => m.shift = true,
            "Alt" => m.alt = true,
            "Ctrl" => m.ctrl = true,
            // "Delete" means the key labelled ⌫ (egui's Backspace); forward-delete also matches, see `matches`.
            "Delete" => key = Some(Key::Backspace),
            k => {
                // an unknown part (`Hyper`, a typo) makes the whole shortcut invalid
                key = Some(
                    Key::from_name(k)
                        .or(match k {
                            "Right" => Some(Key::ArrowRight),
                            "Left" => Some(Key::ArrowLeft),
                            "Up" => Some(Key::ArrowUp),
                            "Down" => Some(Key::ArrowDown),
                            "\\" => Some(Key::Backslash),
                            "/" => Some(Key::Slash),
                            "=" => Some(Key::Equals),
                            "-" => Some(Key::Minus),
                            "[" => Some(Key::OpenBracket),
                            "]" => Some(Key::CloseBracket),
                            "'" => Some(Key::Quote),
                            "," => Some(Key::Comma),
                            _ => None,
                        })
                        .filter(|k| !is_modifier(*k))?,
                )
            }
        }
    }
    key.map(|k| (m, k))
}

pub(crate) fn matches(i: &egui::InputState, m: Modifiers, k: Key) -> bool {
    matches_ex(i, m, k, false, Modifiers::NONE)
}

/// [`matches`], optionally only for a fresh press (a held key's repeats don't count), and with the
/// modifiers in `held` taken off the press first: the ⌘ still down from a chord's first key.
pub(crate) fn matches_ex(i: &egui::InputState, m: Modifiers, k: Key, fresh: bool, held: Modifiers) -> bool {
    // the windowing layer turns ⌘C / ⌘X / ⌘V (with any other modifiers held) and the keyboard's
    // Copy / Cut / Paste keys into these on Windows and Linux (macOS's menu bar takes them first);
    // without ⌘/Ctrl held they came from a key that is the plain command (Windows' ⇧Insert pastes)
    let clipboard = if i.modifiers.command { i.modifiers } else { Modifiers::COMMAND };
    i.events.iter().any(|e| {
        let (key, physical_key, modifiers) = match e {
            egui::Event::Key { repeat: true, .. } if fresh => return false,
            egui::Event::Key { key, physical_key, pressed: true, modifiers, .. } => (key, physical_key, modifiers),
            egui::Event::Copy => (&Key::C, &None, &clipboard),
            egui::Event::Cut => (&Key::X, &None, &clipboard),
            egui::Event::Paste(_) => (&Key::V, &None, &clipboard),
            _ => return false,
        };
        let stripped = Modifiers {
            alt: modifiers.alt && !held.alt,
            ctrl: modifiers.ctrl && !held.ctrl,
            shift: modifiers.shift && !held.shift,
            mac_cmd: modifiers.mac_cmd && !held.mac_cmd && !held.command,
            command: modifiers.command && !held.command,
        };
        let modifiers = &stripped;
        // `Ctrl` is the physical Control key (on macOS distinct from Cmd; elsewhere Cmd = Ctrl);
        // "Delete" (⌫ = Backspace) also matches forward-delete
        let ctrl_ok = if m.ctrl { modifiers.ctrl } else { !modifiers.ctrl || modifiers.command };
        let cmd_ok = m.ctrl || modifiers.command == m.command;
        // winit can report shifted digits as punctuation (Shift+1 = `!`). Recognize the
        // physical number key for culling, without changing layout-aware letter shortcuts.
        let shifted_digit = m.shift
            && *physical_key == Some(k)
            && matches!(k, Key::Num0 | Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Num8 | Key::Num9);
        (*key == k || shifted_digit || (k == Key::Backspace && *key == Key::Delete))
            && ctrl_ok
            && cmd_ok
            && modifiers.shift == m.shift
            && modifiers.alt == m.alt
    })
}

/// Default brackets rate in grids, and the default backslash shows / hides the Filter Bar there
/// (Lightroom Classic's Library keys; Detail keeps brush size and Show Original). The full-screen
/// preview keeps the grid's view but shows the photo alone, so backslash stays Show Original there.
/// Remapped brush and Show Original keys retain their action, and a saved assignment of the key to
/// another command takes precedence over this default.
fn grid_key_command(keymap: &Keymap, grid: bool, fullscreen: bool, id: &'static str, shortcut: (Modifiers, Key)) -> Option<&'static str> {
    let command = match (grid, id, shortcut) {
        (true, "brush.smaller", (m, Key::OpenBracket)) if m == Modifiers::NONE => "photo.decreaseRating",
        (true, "brush.larger", (m, Key::CloseBracket)) if m == Modifiers::NONE => "photo.increaseRating",
        (true, "view.showOriginal", (m, Key::Backslash)) if m == Modifiers::NONE && !fullscreen => "view.filterBar",
        _ => return Some(id),
    };
    if keymap.iter().any(|(other, sc)| other != id && find_bindable(other).is_some() && parse(sc) == Some(shortcut)) { None } else { Some(command) }
}

/// Content widgets keep keyboard ownership, including text fields and arrow-driven sliders.
/// Dock chrome owns activation, traversal, resizing and cancellation; its other keys reach commands.
fn keyboard_owned(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    if !ctx.egui_wants_keyboard_input() {
        // Escape drops egui focus before shortcuts run; keep the numeric edit's whole input batch.
        return ctx.input(|input| input.key_pressed(Key::Escape))
            && app.widgets.iter().any(|(widget, _)| widget.starts_with("sliderField:") && crate::text_field::was_editing(ctx, widget));
    }
    // a selected slider keeps its arrow keys; everything else is a shortcut
    if crate::widgets::slider_has_focus(ctx) {
        return ctx.input(|input| [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown].iter().any(|key| input.key_pressed(*key)));
    }
    // a handle on the photo keeps the arrows (it moves) and Return / Space (it acts)
    if crate::canvas_keys::has_focus(ctx) {
        return ctx.input(|input| {
            [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown, Key::Enter, Key::Space].iter().any(|key| input.key_pressed(*key))
        });
    }
    // a row of the mask list keeps the same keys as dock chrome: `,` and `.` still step the masks from it
    let chrome = crate::panels::mask_list::row_has_focus(app, ctx);
    let chrome = chrome
        || app.ui.docking.as_ref().is_some_and(|workspace| {
            craft_ui::docking::DockArea::new(egui::Id::unique("lightcraft-docking")).chrome_has_focus(ctx, &workspace.layout)
        });
    if !chrome {
        return true;
    }
    ctx.input(|input| {
        [Key::Enter, Key::Space, Key::Tab, Key::Escape, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown]
            .iter()
            .any(|key| input.key_pressed(*key))
    })
}

/// Dispatch the global shortcut pass. It yields while a dialog, prompt, blocking library window,
/// text field, name edit or shortcut recording owns input, then fires saved command bindings,
/// aliases and fixed photo keys, respecting native menu ownership and open popups.
pub fn handle(app: &mut LightcraftApp, ctx: &egui::Context) {
    // Space held over a tool ends when the key is up, whoever has the keyboard by then
    crate::space_hand::tick(app, ctx);
    // the Assign Shortcut box reads its keys first: a dialog under it must not see its Esc (a quit
    // prompt or the library window in front of it owns the keys instead)
    if !crate::panels::notices::blocks_input(app)
        && !crate::panels::library_problem::blocks_dialog_input(app)
        && crate::keybinds::capture::keys(app, ctx)
    {
        return;
    }
    if !matches!(app.ui.dialog, Some(crate::state::Dialog::Shortcuts)) {
        app.recording_shortcut = None;
    }
    // Dialogs own their keys (including Esc and text editing); background photo actions wait. A
    // quit prompt or settings notice owns every key too: its Foreground dim only blocks the
    // pointer, so without this a rating or navigation shortcut would still act behind it. The
    // blocking library window (error or launch list) owns all app shortcuts for every settled
    // frame, not only its shield pass; its own list keys are consumed earlier by
    // `library_problem::logic`, and its buttons remain reachable through the control channel.
    if app.ui.dialog.is_some()
        || app.ui.palette.is_some()
        || crate::panels::notices::blocks_input(app)
        || crate::panels::library_problem::blocks_dialog_input(app)
    {
        app.keybinds.pending = None;
        // a dialog or the palette owns the keys, except for shortcuts whose condition asks for it
        if !crate::panels::notices::blocks_input(app) && !crate::panels::library_problem::blocks_dialog_input(app) {
            fire_owned(app, ctx);
        }
        return;
    }
    if app.recording_shortcut.is_none() && app.ui.name_edit.is_none() && crate::panels::book::handle_key(app, ctx) {
        app.keybinds.pending = None;
        return;
    }
    if app.recording_shortcut.is_none() && app.ui.name_edit.is_none() && crate::panels::person::handle_bulk_key(app, ctx) {
        app.keybinds.pending = None;
        return;
    }
    // an open dropdown list owns the keyboard: typed letters are its search, not shortcuts
    if crate::widgets::dropdown_search::list_open(ctx) {
        return;
    }
    // don't steal keys from text fields or from the keymap editor recording a shortcut; a chord
    // waiting for its next key is forgotten when something else takes the keyboard
    if keyboard_owned(app, ctx) || app.recording_shortcut.is_some() || app.ui.name_edit.is_some() {
        app.keybinds.pending = None;
        if app.recording_shortcut.is_none() && app.ui.name_edit.is_none() {
            fire_owned(app, ctx);
        }
        return;
    }
    // the first key of a chord waits for the next; the next one finishes it (or cancels it)
    match crate::keybinds::runtime::poll(app, ctx) {
        crate::keybinds::runtime::Poll::Pass => {}
        crate::keybinds::runtime::Poll::Swallow => return,
        crate::keybinds::runtime::Poll::Fire(id) => {
            fire_command(app, ctx, id);
            return;
        }
    }
    let (mut fire, aliased, h_press) = pressed_commands(app, ctx);
    // Shift+Tab is also egui's "focus the previous widget", decided when the pass began and without
    // consuming the key: with nothing focused it would put the keyboard in the last text field
    // that took part in focus traversal. Hiding the panels must not do that.
    // (from the fixed key, or from a saved binding of the command)
    if aliased.iter().any(|(id, _)| *id == "view.allPanels") || fire.iter().any(|f| f == "view.allPanels") {
        ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab));
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
    for (id, params) in aliased {
        fire_alias(app, ctx, id, params);
    }
    // while the Masking panel is open, an unmodified H that no assignment has claimed toggles the
    // mask pins (the View ▸ Show Mask Pins switch) instead of opening Remove; the full-screen
    // preview shows no panels and a minimized window hides the panel, so there H keeps its own
    // binding
    if h_press
        && app.ui.right == crate::state::RightPanel::Masking
        && !app.ui.fullscreen
        && crate::docking::exposed(app, crate::docking::Panel::Tools)
    {
        let _ = app.run("view.maskPins", json!({}));
        fire.retain(|f| f != "panel.remove");
    }
    for f in fire {
        fire_command(app, ctx, &f);
    }
}

/// The shortcuts that still work while a dialog, the palette or a text box has the keyboard: the
/// ones whose condition needs it (`textFocus`, `dialogOpen`, `paletteOpen`).
fn fire_owned(app: &mut LightcraftApp, ctx: &egui::Context) {
    for id in crate::keybinds::blocked::firing(app, ctx) {
        fire_command(app, ctx, id);
    }
}

/// The keys pressed this frame: the commands to fire, the aliases (command and params) to run, and
/// whether an unmodified H that no keymap assignment has claimed was pressed (the Masking panel's
/// pin toggle, see `handle`).
fn pressed_commands(app: &LightcraftApp, ctx: &egui::Context) -> (Vec<String>, Vec<(&'static str, serde_json::Value)>, bool) {
    let mut fire: Vec<String> = Vec::new();
    let in_map = app.ui.view == crate::state::ViewMode::Map;
    // the key each command in `fire` came from (the Map view's keys win over others on theirs)
    let mut fired_keys: Vec<(&'static str, (Modifiers, Key))> = Vec::new();
    // shortcuts the native menu bar handles (it consumes those key presses itself)
    let native = |sc: &str| app.native_shortcuts.contains(sc);
    let mut aliased: Vec<(&'static str, serde_json::Value)> = Vec::new();
    let mut h_press = false;
    let keymap = &app.ui.settings.keymap;
    let grid = library_grid(app);
    // The grid navigation keys act on the photos in view, so they wait while the full-screen preview
    // covers the grid: a key must not move the selection onto photos nobody can see.
    let grid_navigation = grid && !app.ui.fullscreen;
    // keys the user gave to a known command: the fixed bindings below (aliases, ratings) yield to them
    let cx = crate::keybinds::when::Context::of_app(app, ctx);
    let holds = |id: &str| crate::keybinds::model::conditions::holds(keymap, id, &cx);
    let taken: Vec<(Modifiers, Key)> =
        saved_keys(keymap).filter(|(id, _)| holds(id)).map(|(_, k)| k).chain(crate::keybinds::model::extra_taken_in(keymap, &cx)).collect();
    let second = crate::keybinds::model::second_singles(keymap);
    // an open popup (a menu, a date picker's calendar) closes on Esc itself: Esc's command (Back,
    // which also closes dialogs) waits until nothing is open
    let popup_open = egui::Popup::is_any_open(ctx);
    // Esc that just took a text field's focus away (it gives back the field's text) does nothing else
    let popup_open = popup_open || app.text_focus;
    // a drag in progress: Esc gives it up (`LightcraftApp::end_drags`) and does nothing else, even when no
    // button is down any more (a hidden pass can take the release before `end_drags` sees it)
    let popup_open = popup_open || app.ui.drag_active();
    ctx.input(|i| {
        // Enter opens the active grid photo; widgets, popups and custom bindings keep the key.
        if grid
            && app.session.active().is_some()
            && !popup_open
            && !native("Enter")
            && !taken.contains(&(Modifiers::NONE, Key::Enter))
            && matches(i, Modifiers::NONE, Key::Enter)
        {
            fire.push("view.detail".to_string());
        }
        // a held Space repeats: it toggles the zoom (or takes the hand) once per press
        let space_repeat = !i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Space, pressed: true, repeat: false, .. }));
        for b in bindable() {
            if let Some(sc) = binding(keymap, b.id, b.default)
                && let Some((m, k)) = parse(sc)
                && !native(sc)
                && !(k == Key::Escape && popup_open)
                && matches(i, m, k)
                && holds(b.id)
                && let Some(id) = grid_key_command(keymap, grid, app.ui.fullscreen, b.id, (m, k))
            {
                if id == "view.zoomToggle" && k == Key::Space {
                    // Toggle Zoom given Space in the keymap is the Space alias: the same hand and
                    // the same once-per-press
                    if !space_repeat {
                        aliased.push(("view.zoomToggle", json!({})));
                    }
                } else {
                    fire.push(id.to_string());
                    fired_keys.push((b.id, (m, k)));
                }
            }
        }
        // a command's second shortcut, when it is one key (a chord is [`crate::keybinds::runtime`]'s):
        // a declared one runs as the fixed aliases always did, one the user chose like a first shortcut
        for (id, (m, k), sc, declared) in &second {
            // (in the Map view `+` zooms the map: Size Up's declared condition keeps it out of
            // that view, and the remap below turns it into Zoom In)
            let size_up_in_map = in_map && *id == "view.thumbSizeUp";
            // a held Space repeats: only its first press counts, as for the fixed aliases
            if *k == Key::Escape && popup_open || *k == Key::Space && space_repeat || !matches(i, *m, *k) || !(holds(id) || size_up_in_map) {
                continue;
            }
            if *declared {
                if !native(sc) {
                    aliased.push((*id, serde_json::Value::Object(Default::default())));
                }
            } else if let Some(id) = grid_key_command(keymap, grid, app.ui.fullscreen, id, (*m, *k)) {
                fire.push(id.to_string());
            }
        }
        for (sc, id, params) in ALIASES {
            if let Some((m, k)) = parse(sc).filter(|_| !native(sc))
                && !(k == Key::Escape && popup_open)
                && !(k == Key::Space && space_repeat)
                && !taken.contains(&(m, k))
                && matches(i, m, k)
            {
                aliased.push((id, serde_json::from_str(params).unwrap_or_default()));
            }
        }
        fixed_photo_keys(i, &native, &taken, grid_navigation, &mut fire);
        h_press = matches(i, Modifiers::NONE, Key::H) && !native("H") && !taken.contains(&(Modifiers::NONE, Key::H));
    });
    // the Map view's keys: there they take their key from any other command; elsewhere they don't fire
    let map_keys: Vec<(Modifiers, Key)> = fired_keys.iter().filter(|(id, _)| MAP_ONLY.contains(id)).map(|(_, k)| *k).collect();
    fire.retain(|f| {
        if MAP_ONLY.contains(&f.as_str()) { in_map } else { !(in_map && fired_keys.iter().any(|(id, k)| *id == f.as_str() && map_keys.contains(k))) }
    });
    // `+` (keypad, Shift+=) sizes the grid thumbnails like `=`; in the Map view it zooms like `=`
    if in_map {
        for (id, _) in aliased.iter_mut() {
            if *id == "view.thumbSizeUp" {
                *id = "map.zoomIn";
            }
        }
    }
    (fire, aliased, h_press)
}

/// The fixed photo keys pressed: ratings 0-5, colour labels 6-9 (with Shift: and advance), and in a grid the
/// navigation keys. Keys the user gave to a command (`taken`) and the native menu's (`native`) are left alone.
fn fixed_photo_keys(i: &egui::InputState, native: &dyn Fn(&str) -> bool, taken: &[(Modifiers, Key)], grid_navigation: bool, fire: &mut Vec<String>) {
    // rating 0-5, colour labels 6-9 (with Shift: and advance)
    for (n, key) in [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5].iter().enumerate() {
        if matches(i, Modifiers::NONE, *key) && !native(&n.to_string()) && !taken.contains(&(Modifiers::NONE, *key)) {
            fire.push(format!("rate:{n}:0"));
        }
        if matches(i, Modifiers::SHIFT, *key) && !taken.contains(&(Modifiers::SHIFT, *key)) {
            fire.push(format!("rate:{n}:1"));
        }
    }
    for (label, key, sc) in [("red", Key::Num6, "6"), ("yellow", Key::Num7, "7"), ("green", Key::Num8, "8"), ("blue", Key::Num9, "9")] {
        if matches(i, Modifiers::NONE, key) && !native(sc) && !taken.contains(&(Modifiers::NONE, key)) {
            fire.push(format!("label:{label}"));
        }
    }
    if !grid_navigation {
        return;
    }
    // Home / End: the first / last photo of the view
    for (key, id) in [(Key::Home, "grid:first"), (Key::End, "grid:last")] {
        if matches(i, Modifiers::NONE, key) && !taken.contains(&(Modifiers::NONE, key)) {
            fire.push(id.to_string());
        }
    }
    // Shift+← / Shift+→: the previous / next photo of the view joins the selection
    for (key, step) in [(Key::ArrowLeft, -1i64), (Key::ArrowRight, 1)] {
        if matches(i, Modifiers::SHIFT, key) && !taken.contains(&(Modifiers::SHIFT, key)) {
            fire.push(format!("grid:extend:{step}"));
        }
    }
}

/// Rating/flag/label keys: in Compare/Survey they act on the active photo only; `advance` (Shift+key) or
/// Auto Advance then moves on (next candidate in Compare, next photo elsewhere).
fn cull(app: &mut LightcraftApp, id: &str, mut params: serde_json::Value, advance: bool) {
    use crate::panels::compare;
    compare::target_active(app, &mut params);
    let was = app.session.active();
    let ok = app.run(id, params).is_ok();
    if ok && (advance || app.ui.auto_advance) {
        compare::advance(app, was);
    }
}

/// Run a fixed alias (a second key for a command).
fn fire_alias(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, params: serde_json::Value) {
    // a slideshow: Space pauses / resumes
    if id == "view.zoomToggle" && app.ui.slideshow.is_some() {
        if let Ok(v) = app.run("slideshow.togglePause", json!({})) {
            app.toast(ctx, crate::i18n::tr(if v["paused"] == true { "Slideshow paused" } else { "Slideshow resumed" }));
        }
        return;
    }
    // in the library grid, Space opens the active photo in Detail, as in Lightroom Classic (issue
    // #4417); there it toggles the zoom again. Z, Toggle Zoom's own key, keeps toggling.
    if id == "view.zoomToggle" && library_grid(app) && !app.ui.fullscreen && app.session.active().is_some() {
        // fitted to the window, whatever the zoom was left at (it is shared with Detail)
        app.ui.zoom = crate::state::Zoom::Fit;
        fire_command(app, ctx, "view.detail");
        return;
    }
    // with no photo to open, Space does nothing in the grid: the zoom (shared with Detail) stays as it is
    if id == "view.zoomToggle" && library_grid(app) && !app.ui.fullscreen {
        return;
    }
    // over a tool on the photo, held Space is the view's hand; a tap toggles on its release
    if id == "view.zoomToggle" && crate::space_hand::begin(app, ctx) {
        return;
    }
    // flag/rate aliases (Shift+X…) go through the culling path: active photo in Compare/Survey,
    // `advance` moves to the next candidate there
    if matches!(id, "photo.flag" | "photo.rate" | "photo.label") {
        let mut params = params;
        let advance = params.get("advance").and_then(serde_json::Value::as_bool).unwrap_or(false);
        if let Some(o) = params.as_object_mut() {
            o.remove("advance");
        }
        cull(app, id, params, advance);
    } else if let Err(e) = app.run(id, params)
        && matches!(id, "app.export" | "app.exportPrevious")
    {
        // an export that can't start (e.g. no folder) says why instead of doing nothing
        app.toast(ctx, e);
    }
}

/// The toast naming a flag.
fn flag_toast(app: &mut LightcraftApp, ctx: &egui::Context, flag: lightcraft_catalog::Flag) {
    use lightcraft_catalog::Flag;
    app.toast(
        ctx,
        crate::i18n::tr(match flag {
            Flag::Pick => "Flagged as Pick",
            Flag::Reject => "Flagged as Reject",
            Flag::None => "Unflagged",
        }),
    );
}

/// Run one fired command.
fn fire_command(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) {
    // a slideshow: ←/→ step (a cut)
    if app.ui.slideshow.is_some() && matches!(f, "library.next" | "library.previous") {
        let _ = app.run(if f == "library.next" { "slideshow.next" } else { "slideshow.previous" }, json!({}));
        return;
    }
    if brush_digit_key(app, ctx, f) || fire_rating_key(app, ctx, f) || fire_grid_key(app, ctx, f) || fire_flag_key(app, ctx, f) {
        return;
    }
    // in the full-screen preview (no panels) I cycles the info overlay instead
    if f == "panel.info" && app.ui.fullscreen {
        let _ = app.run("view.infoOverlay", json!({}));
        return;
    }
    if (f == "photo.delete" && delete_key(app, ctx)) || (f == "tool.brush" && brush_key(app, ctx)) || context_key_skipped(app, f) {
        return;
    }
    if matches!(f, "library.up" | "library.down") {
        up_down_key(app, ctx, f);
        return;
    }
    // an export that can't start (e.g. no folder) says why instead of doing nothing
    if let Err(e) = app.run(f, json!({}))
        && matches!(f, "app.export" | "app.exportPrevious")
    {
        app.toast(ctx, e);
    }
    match f {
        "photo.pick" => flag_toast(app, ctx, lightcraft_catalog::Flag::Pick),
        "photo.reject" => flag_toast(app, ctx, lightcraft_catalog::Flag::Reject),
        "photo.unflag" => flag_toast(app, ctx, lightcraft_catalog::Flag::None),
        "edit.undo" => app.toast(ctx, crate::i18n::tr("Undo")),
        "edit.redo" => app.toast(ctx, crate::i18n::tr("Redo")),
        _ => {}
    }
}

/// How long a second digit after a first one still makes a two-digit value.
const DIGIT_PAIR_SECONDS: f64 = 0.8;

/// With a brush in use the digit keys set its strength, as in Photoshop: 1-9 are 10-90 %, 0 is 100 %,
/// and two digits typed quickly an exact value (`3` `5` is 35 %). The Masking brush's Flow, the
/// Remove tool's Opacity (letting a selected spot go, which keeps its own). Whether `f` was one of
/// those digits (the rating and colour label keys then leave the photo alone).
fn brush_digit_key(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) -> bool {
    let Some(remove) = crate::panels::detail::brush_in_use(app) else { return false };
    let digit: u32 = match f {
        "label:red" => 6,
        "label:yellow" => 7,
        "label:green" => 8,
        "label:blue" => 9,
        _ => match f.strip_prefix("rate:").and_then(|r| r.split_once(':')) {
            Some((n, "0")) => n.parse().unwrap_or(0),
            _ => return false,
        },
    };
    let id = egui::Id::unique("brush-digit");
    let now = ctx.input(|i| i.time);
    let earlier: Option<(f64, u32)> = ctx.data(|d| d.get_temp(id));
    let value = match earlier {
        Some((t, first)) if now - t <= DIGIT_PAIR_SECONDS => {
            let v = first * 10 + digit;
            if v == 0 { 100 } else { v }
        }
        _ => {
            if digit == 0 {
                100
            } else {
                digit * 10
            }
        }
    };
    let value = value.min(100);
    // a pair is complete after its second digit; a lone digit may still get one
    let first_of_pair = !matches!(earlier, Some((t, _)) if now - t <= DIGIT_PAIR_SECONDS);
    ctx.data_mut(|d| {
        if first_of_pair {
            d.insert_temp(id, (now, digit));
        } else {
            d.remove::<(f64, u32)>(id);
        }
    });
    let name = if remove {
        // the side panel copies a selected spot's settings over the brush's every frame
        crate::panels::detail::deselect_spot(app, crate::state::RightPanel::Remove);
        app.ui.remove_opacity = value as f32;
        "Opacity"
    } else {
        app.ui.brush_flow = value.max(1) as f32;
        "Flow"
    };
    app.toast(ctx, format!("{} {value}", crate::i18n::tr(name)));
    true
}

/// Rating and colour label keys; whether `f` was one.
fn fire_rating_key(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) -> bool {
    if let Some(rest) = f.strip_prefix("rate:") {
        let (n, adv) = rest.split_once(':').unwrap_or(("0", "0"));
        cull(app, "photo.rate", json!({"rating": n.parse::<u8>().unwrap_or(0)}), adv == "1");
        let label = if n == "0" {
            crate::i18n::tr("Rating cleared").to_string()
        } else {
            crate::i18n::tr_format!("Rated {}", "★".repeat(n.parse().unwrap_or(0)))
        };
        app.toast(ctx, label);
    } else if matches!(f, "photo.decreaseRating" | "photo.increaseRating" | "photo.clearLabel") {
        cull(app, f, json!({}), false);
    } else if let Some(l) = f.strip_prefix("label:") {
        cull(app, "photo.label", json!({"label": l}), false);
    } else {
        return false;
    }
    true
}

/// The keys of a grid or of Compare / Survey that move the active photo or the selection; whether `f` was one.
fn fire_grid_key(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) -> bool {
    use crate::panels::compare;
    if f == "panel.presets" && library_grid(app) {
        // Classic's Shift+P picks and advances in Library; keep the Presets binding elsewhere.
        cull(app, "photo.flag", json!({"flag": "pick"}), true);
    } else if f == "view.softProof" && library_grid(app) {
        // S in a grid: expand / collapse the stack (Lightroom's Library binding)
        let _ = app.run("stack.toggle", json!({}));
    } else if f == "grid:first" || f == "grid:last" {
        // Home / End in a grid: make the first / last photo of the view the active, selected one
        let vis = app.session.visible_cloned();
        let edge = if f == "grid:first" { vis.first() } else { vis.last() };
        if let Some(id) = edge {
            let _ = app.run("library.select", json!({"ids": [id.0], "active": id.0}));
        }
    } else if let Some(step) = f.strip_prefix("grid:extend:") {
        extend_selection(app, step.parse::<i64>().unwrap_or(0));
    } else if compare::culling(app)
        && (matches!(f, "library.next" | "library.previous") || (matches!(f, "library.down" | "library.up") && !over_slider(app, ctx)))
    {
        // ↑ / ↓ step like → / ←: run as the grid's Photo Below / Above, they would leave one photo
        // of the survey (or the pair) selected (issue #3640)
        let d = if matches!(f, "library.next" | "library.down") { 1 } else { -1 };
        let _ = if app.ui.view == crate::state::ViewMode::Compare { compare::compare_step(app, d) } else { compare::survey_step(app, d) };
    } else {
        return false;
    }
    true
}

/// Shift+← / Shift+→ in a grid: the neighbour of the active photo joins the selection and
/// becomes the active one. At either end of the view the key does nothing.
fn extend_selection(app: &mut LightcraftApp, step: i64) {
    let vis = app.session.visible_cloned();
    let neighbour = app
        .session
        .active()
        .and_then(|active| vis.iter().position(|p| *p == active))
        .and_then(|pos| i64::try_from(pos).ok())
        .and_then(|pos| pos.checked_add(step))
        .and_then(|pos| usize::try_from(pos).ok())
        .and_then(|pos| vis.get(pos));
    if let Some(id) = neighbour {
        let _ = app.run("library.select", json!({"ids": [id.0], "mode": "add"}));
    }
}

/// The flag keys; whether `f` was one.
fn fire_flag_key(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) -> bool {
    if matches!(f, "photo.cycleFlag" | "photo.increaseFlag" | "photo.decreaseFlag") {
        // `, ⌘↑, ⌘↓: step the flag; the toast names the active photo's new state (read before Auto Advance moves on)
        let active = app.session.active();
        cull(app, f, json!({}), false);
        if let Some(flag) = active.and_then(|id| app.session.catalog.photo(id)).map(|p| p.flag) {
            flag_toast(app, ctx, flag);
        }
        true
    } else if matches!(f, "photo.pick" | "photo.reject" | "photo.unflag") && app.ui.right != crate::state::RightPanel::Crop {
        cull(app, f, json!({}), false);
        let flag = match f {
            "photo.pick" => lightcraft_catalog::Flag::Pick,
            "photo.reject" => lightcraft_catalog::Flag::Reject,
            _ => lightcraft_catalog::Flag::None,
        };
        flag_toast(app, ctx, flag);
        true
    } else {
        false
    }
}

/// Delete acts on what's being edited: the active mask in the Masking panel; never the photo while retouching (spots
/// are removed from their own panel). Whether the key was used up.
fn delete_key(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    use crate::state::RightPanel as R;
    match app.ui.right {
        R::Masking => {
            // the selected part, else the mask
            crate::panels::mask_parts::delete_selected(app);
            return true;
        }
        R::Remove => {
            // fork (fork/glare-highlights.md): the selected glare box
            if let Some(i) = app.reflection_glare.selected.filter(|_| app.ui.view == crate::state::ViewMode::Detail) {
                if let Err(e) = app.run("reflection.box", json!({"remove": i})) {
                    app.toast(ctx, e);
                }
            } else if app.session.active_spot.is_some() {
                let _ = app.run("spot.delete", json!({}));
            }
            return true;
        }
        R::Crop if app.ui.tool == "guidedUpright" => {
            delete_selected_guide(app);
            return true;
        }
        R::RedEye => {
            // the selected eye (its pin and handles are on the photo)
            if let Some(id) = app.session.active() {
                let n = app.session.develop_of(id).map_or(0, |d| d.red_eye.len());
                let eye = app.ui.eye_for(id);
                if eye < n {
                    let _ = app.run("redeye.delete", json!({"index": eye}));
                }
            }
            return true;
        }
        _ => {}
    }
    // in an album, Delete takes the photos out of the album only, as in Lightroom: they
    // stay in the library and their folder (issue #1805)
    crate::panels::dialogs::quick_delete::delete_key(app) || crate::menus::delete_in_album(app, ctx) || crate::menus::confirm_delete(app)
}

/// Delete removes the selected guide alone; with none selected it removes nothing (the photo itself is never deleted
/// while the tool is open).
fn delete_selected_guide(app: &mut LightcraftApp) {
    let (Some((photo, i)), Some(active)) = (app.ui.selected_guide, app.session.active()) else { return };
    if photo == active.0
        && let Some(d) = app.session.develop_of(active)
        && i < d.geometry.guides.len()
    {
        let guides: Vec<[f64; 4]> = d.geometry.guides.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, (a, b))| [a.x, a.y, b.x, b.y]).collect();
        let _ = app.run("geometry.guides", json!({"guides": guides}));
    }
    app.ui.selected_guide = None;
}

/// B: the brush while editing; in the grids, add to the target album (Quick Collection). Whether the key was used up.
fn brush_key(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    if !library_grid(app) {
        return false;
    }
    // `added` is null when nothing was left to toggle (the selected photos are gone): nothing to say
    if let Some(r) = app.run("album.toggleTarget", json!({})).ok().filter(|r| r["added"].is_boolean()) {
        let n = r["toggled"].as_u64().unwrap_or(0);
        let what = crate::i18n::tr_format!("{n} photo{}", if n == 1 { "" } else { "s" }, n = n);
        let name = r["name"].as_str().unwrap_or("Quick Collection").to_string();
        app.toast(
            ctx,
            if r["added"] == true {
                crate::i18n::tr_format!("Added {what} to {name}", name = name, what = what)
            } else {
                crate::i18n::tr_format!("Removed {what} from {name}", name = name, what = what)
            },
        );
    }
    true
}

/// Keys that mean something else in one panel: whether `f` was used up here, so nothing else runs for it.
fn context_key_skipped(app: &mut LightcraftApp, f: &str) -> bool {
    use crate::state::RightPanel as R;
    let right = app.ui.right;
    match f {
        // X (reject / swap crop aspect) and A (Visualize Spots / aspect lock) are shared by
        // conditions now: `keybinds::model::conditions::DECLARED`
        // / refreshes the selected spot's source in the Remove tool (the filmstrip elsewhere)
        "view.filmstrip" if right == R::Remove && app.session.active_spot.is_some() => {
            let _ = app.run("spot.refreshSource", json!({}));
            true
        }
        // Shift+O cycles the mask overlay colour while masking (the crop overlay elsewhere)
        "view.cropOverlay" if right == R::Masking => {
            let _ = app.run("view.maskOverlayColor", json!({}));
            true
        }
        // while cropping: O cycles the guides, Shift+O their orientation
        "view.maskOverlay" if right == R::Crop => {
            let _ = app.run("view.cropOverlay", json!({}));
            true
        }
        "view.cropOverlay" if right == R::Crop => {
            let _ = app.run("view.cropOverlayOrientation", json!({}));
            true
        }
        _ => false,
    }
}

/// Whether the pointer is over a slider: there the arrows nudge it (`widgets::slider` takes the key), in
/// the grids and in Survey and Compare alike.
fn over_slider(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    ctx.pointer_hover_pos().is_some_and(|p| app.widgets.iter().any(|(id, r)| id.starts_with("slider:") && r.contains(p)))
}

/// Up / Down in the grids go to the cell above / below (the filmstrip steps one photo).
fn up_down_key(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) {
    if over_slider(app, ctx) {
        return;
    }
    match crate::panels::grid::row_distance(app, f == "library.down") {
        Some(0) => {}
        Some(rows) => {
            let _ = app.run(f, json!({"rows": rows}));
        }
        None => {
            let _ = app.run(f, json!({}));
        }
    }
}

pub(crate) fn library_grid(app: &LightcraftApp) -> bool {
    matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "shortcuts/tests_relative_ratings.rs"]
mod relative_rating_tests;

#[cfg(test)]
#[path = "shortcuts/tests_clear_label.rs"]
mod clear_label_tests;

#[cfg(test)]
#[path = "shortcuts/tests_flag_cycle.rs"]
mod flag_cycle_tests;

#[cfg(test)]
#[path = "shortcuts/tests_enable_filters.rs"]
mod enable_filters_tests;

#[cfg(test)]
#[path = "shortcuts/tests_filter_bar_key.rs"]
mod filter_bar_key_tests;
