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
            // (one with a declared condition shares its key with the UI command: `.` steps the masks in Masking, the sliders in Edit)
            let shares = crate::keybinds::model::conditions::declared(c.id).is_some();
            let default = c.shortcut.filter(|sc| parse(sc).is_some_and(|k| shares || !ui_keys.contains(&k)));
            v.push(Bindable { id: c.id, label: c.label, default });
        }
        v
    })
}

pub fn find_bindable(id: &str) -> Option<&'static Bindable> {
    // (looked up for every command of the keymap each frame: a scan of the list each time is a scan of it squared)
    static BY_ID: std::sync::OnceLock<std::collections::HashMap<&'static str, &'static Bindable>> = std::sync::OnceLock::new();
    BY_ID
        .get_or_init(|| {
            let mut by_id = std::collections::HashMap::new();
            for b in bindable() {
                by_id.entry(b.id).or_insert(b);
            }
            by_id
        })
        .get(id)
        .copied()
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
        Key::Period => ".",
        Key::Backtick => "`",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        k => k.name(),
    };
    let mut s = String::new();
    if m.command || m.mac_cmd {
        s.push_str("Cmd+");
    }
    // off macOS Ctrl *is* Cmd; on macOS it is the separate Control key (⌃⌘F is both, `parse` makes it
    // `command` without `mac_cmd`)
    if m.ctrl && (m.mac_cmd || !m.command || cfg!(target_os = "macos")) {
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

/// What a rating or color-label key sets.
#[derive(Clone, Copy)]
enum Cull {
    Rating(u8),
    Label(&'static str),
}

/// The rating keys (0–5) and the color-label keys (6–9) are commands of their own, so Help ▸ Keyboard Shortcuts can give each
/// another key; the digits are the declared keys of these ids in `UI_COMMANDS`. The keys with Shift (rate or label and advance)
/// stay fixed keys: [`ALIASES`] and [`fixed_photo_keys`].
const CULLING_KEYS: [(&str, Cull); 10] = [
    ("photo.rate0", Cull::Rating(0)),
    ("photo.rate1", Cull::Rating(1)),
    ("photo.rate2", Cull::Rating(2)),
    ("photo.rate3", Cull::Rating(3)),
    ("photo.rate4", Cull::Rating(4)),
    ("photo.rate5", Cull::Rating(5)),
    ("photo.labelRed", Cull::Label("red")),
    ("photo.labelYellow", Cull::Label("yellow")),
    ("photo.labelGreen", Cull::Label("green")),
    ("photo.labelBlue", Cull::Label("blue")),
];

fn culling_key(id: &str) -> Option<Cull> {
    CULLING_KEYS.iter().find(|(key, _)| *key == id).map(|(_, cull)| *cull)
}

/// The command a rating or color-label key runs, with its parameters: what the Photo menu's rows run too.
pub(crate) fn culling_command(id: &str) -> Option<(&'static str, Value)> {
    Some(match culling_key(id)? {
        Cull::Rating(rating) => ("photo.rate", json!({"rating": rating})),
        Cull::Label(label) => ("photo.label", json!({"label": label})),
    })
}

/// Whether `id` is a rating or color-label key's command: no allocation, for the per-frame enabled check.
pub(crate) fn is_culling_command(id: &str) -> bool {
    culling_key(id).is_some()
}

/// What the press of a rating or color-label key fires: the ids [`fire_rating_key`] runs through the culling path.
fn culling_fire(id: &str) -> Option<String> {
    Some(match culling_key(id)? {
        Cull::Rating(rating) => format!("rate:{rating}:0"),
        Cull::Label(label) => format!("label:{label}"),
    })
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

/// The key text for keyword-set slot `n` (1–9), as the fixed `Alt+N` binding above: `⌥N` on macOS, `Alt+N` elsewhere.
pub fn keyword_set_key(n: usize, mac: bool) -> String {
    crate::menubar::shortcut_text(&format!("Alt+{n}"), mac)
}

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
                            "Page Up" => Some(Key::PageUp),
                            "Page Down" => Some(Key::PageDown),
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
                            "." => Some(Key::Period),
                            _ => None,
                        })
                        .filter(|k| !is_modifier(*k))?,
                )
            }
        }
    }
    key.map(|k| (m, k))
}

/// The framework's own window keys LightCraft's keymap gives to its commands: Classic's F6 hides the filmstrip, so
/// the framework's pane move (F6 / Shift+F6) and menu-bar key (F10) are unbound wherever a LightCraft binding or
/// alias uses the same key. Without this the key stage takes the press for the pane move and the app never sees it.
/// Its Quit key is always unbound: LightCraft's own Quit asks about unfinished work, and the framework's would close the
/// window when the app takes the frame's output (`LightcraftApp::open_requested_links`).
pub(crate) fn framework_commands(keymap: &Keymap) -> craft::ui::runtime::commands::CommandInput {
    use craft::ui::runtime::commands::{CommandInput, CommandSet as _, NavCommand, QuitCommand};
    // (the same keymap as last frame: the same answer, without going through every command's keys)
    static LAST_KEYMAP: std::sync::Mutex<Option<(Keymap, std::sync::Arc<craft::keymap::Overrides>)>> = std::sync::Mutex::new(None);
    if let Some((held, overrides)) = LAST_KEYMAP.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()
        && held == keymap
    {
        return CommandInput::new().overrides(std::sync::Arc::clone(overrides));
    }
    let uses = |sc: &str| {
        let chord = parse(sc);
        chord.is_some() && (assigned(keymap).any(|sc| parse(sc) == chord) || ALIASES.iter().any(|(alias, _, _)| parse(alias) == chord))
    };
    let unbound: Vec<&'static str> = [(NavCommand::NextPane, "F6"), (NavCommand::PreviousPane, "Shift+F6"), (NavCommand::FocusMenuBar, "F10")]
        .into_iter()
        .filter(|(_, sc)| uses(sc))
        .map(|(command, _)| command.id())
        .chain([QuitCommand::Quit.id()])
        .collect();
    // One `Arc` per unbound set: the runtime rebuilds its keymap only when the `Arc` changes.
    static LAST: std::sync::Mutex<Option<(Vec<&'static str>, std::sync::Arc<craft::keymap::Overrides>)>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let overrides = match last.as_ref() {
        Some((held, overrides)) if *held == unbound => std::sync::Arc::clone(overrides),
        _ => {
            let mut overrides = craft::keymap::Overrides::default();
            for id in &unbound {
                let _ = overrides.insert(*id, Vec::new());
            }
            let overrides = std::sync::Arc::new(overrides);
            *last = Some((unbound, std::sync::Arc::clone(&overrides)));
            overrides
        }
    };
    *LAST_KEYMAP.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((keymap.clone(), std::sync::Arc::clone(&overrides)));
    CommandInput::new().overrides(overrides)
}

/// Takes the Escape (`Intent::Cancel`) the runtime routed to the focused framework stop this pass and that stop left
/// untaken, when `owns` says the stop is the caller's (a menu opener, or a field that leaves an Escape it has no use
/// for), so the caller can act on it.
pub(crate) fn take_focused_cancel(ctx: &egui::Context, owns: impl FnOnce(&craft::ui::runtime::focus::StopRec) -> bool) -> bool {
    use craft::ui::runtime::keys::{Intent, intents_of, settle};
    if craft::ui::runtime::measure::active(ctx) {
        return false;
    }
    let Some(rec) = craft::ui::runtime::focus::focused_rec(ctx).filter(|rec| owns(rec)) else { return false };
    let mut intents = intents_of(ctx, Some(rec.stop.id), false);
    let took = intents.take(Intent::Cancel);
    if took {
        settle(ctx, Some(rec.stop.id), &intents);
    }
    took
}

/// Whether this pass's Escape closes a menu `opener` opened and holds open itself (`Trigger::Manual` with a bound open
/// state), drawn on `menu_layer` last pass: the runtime routed it to the opener (the keyboard stayed on the button) or
/// to a row of the menu, and nothing took it; or no framework stop holds the keyboard and the Escape is still in egui's
/// input. Call it after showing the menu, which takes the Escape it handles itself.
pub(crate) fn opener_menu_escape(ctx: &egui::Context, opener: egui::Id, menu_layer: Option<egui::LayerId>) -> bool {
    if craft::ui::runtime::measure::active(ctx) {
        return false;
    }
    let in_menu = |id: egui::Id| menu_layer.is_some_and(|layer| ctx.read_response(id).is_some_and(|response| response.layer_id == layer));
    take_focused_cancel(ctx, |rec| rec.stop.id == opener || rec.stop.root == opener || in_menu(rec.stop.id))
        || (craft::ui::runtime::focus::focused_rec(ctx).is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)))
}

fn panel_tab_id() -> egui::Id {
    egui::Id::unique("lightcraft-shortcuts-panel-tab")
}

/// An unfocused Shift+Tab is the app's panel shortcut (or a saved binding); the framework
/// would otherwise move focus before app shortcuts run. A focused widget or open layer keeps
/// ordinary traversal. Save the press for the same dispatcher as all other app shortcuts.
pub(crate) fn reserve_panel_tab(ctx: &egui::Context, raw: &mut egui::RawInput) {
    let available = ctx.memory(|m| m.focused().is_none())
        && craft::ui::runtime::focus::focused_rec(ctx).is_none()
        && !egui::Popup::is_any_open(ctx)
        && !craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys);
    let mut pressed = false;
    if available {
        raw.events.retain(|event| match event {
            egui::Event::Key { key: Key::Tab, modifiers, pressed: true, repeat, .. } if *modifiers == Modifiers::SHIFT => {
                pressed |= !repeat;
                false
            }
            _ => true,
        });
    }
    ctx.data_mut(|data| data.insert_temp(panel_tab_id(), pressed));
}

/// Where [`note_clipboard`] keeps the host's clipboard events until the shortcut pass reads them.
fn clipboard_id() -> egui::Id {
    egui::Id::unique("lightcraft-shortcuts-clipboard-events")
}

/// Keeps the host's clipboard events (`Copy`, `Cut`, `Paste`) of `raw` for this pass's shortcuts. The framework's
/// key stage takes them out of egui's input before any UI runs: a focused stop that lists the edit gets it as an
/// edit command, and with nothing (or a control that lists no edit) focused the event becomes the ⌘C / ⌘X / ⌘V
/// chord of the framework's own keymap, which LightCraft's keymap never sees. Called last in the app's raw input
/// hook, after the synthetic events are injected and a prompt's filter ran.
pub(crate) fn note_clipboard(ctx: &egui::Context, raw: &egui::RawInput) {
    let clips: Vec<egui::Event> =
        raw.events.iter().filter(|e| matches!(e, egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_))).cloned().collect();
    if clips.is_empty() {
        return;
    }
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<egui::Event>>(clipboard_id()).extend(clips));
}

/// The keys of `raw` the shortcut recorder or a waiting chord reads next: while the Assign Shortcut box or a recording
/// cell is open, or a chord waits for its second key, the press goes to it whatever it is (Escape, Tab, an Alt digit).
/// The framework's key stage would give it to the focused control or the window first, so it is kept aside here, as
/// [`note_clipboard`] keeps the clipboard's.
pub(crate) fn reserve_recording(app: &LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    let recording = app.keybinds.capture.is_some();
    let waiting = app.keybinds.pending.is_some() && !crate::text_field::typing(ctx);
    if !(recording || waiting) || crate::panels::notices::blocks_input(app) || crate::panels::library_problem::blocks_dialog_input(app) {
        return;
    }
    let mut kept = Vec::new();
    raw.events.retain(|e| match e {
        egui::Event::Key { key, pressed: true, .. } if !is_modifier(*key) => {
            kept.push(e.clone());
            false
        }
        egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) => {
            kept.push(e.clone());
            false
        }
        egui::Event::Text(_) => false,
        _ => true,
    });
    if !kept.is_empty() {
        ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<egui::Event>>(clipboard_id()).extend(kept));
    }
}

/// The clipboard events [`note_clipboard`] kept since the last shortcut pass (taken first in [`handle`]), minus those a focused framework stop
/// takes as its edit command (a field's paste is the field's, not Paste Settings).
fn take_clipboard(ctx: &egui::Context, recording: bool) -> Vec<egui::Event> {
    let clips = ctx.data_mut(|d| d.remove_temp::<Vec<egui::Event>>(clipboard_id())).unwrap_or_default();
    let Some(rec) = craft::ui::runtime::focus::focused_rec(ctx).filter(|_| !recording) else { return clips };
    let edits = rec.stop.keys.edits;
    clips
        .into_iter()
        .filter(|e| {
            let command = match e {
                egui::Event::Copy => craft::behavior::EditCommand::Copy,
                egui::Event::Cut => craft::behavior::EditCommand::Cut,
                egui::Event::Paste(_) => craft::behavior::EditCommand::Paste,
                // a key kept for a waiting chord or the recorder ([`reserve_recording`])
                _ => return true,
            };
            !edits.contains(command)
        })
        .collect()
}

pub(crate) fn matches(i: &egui::InputState, m: Modifiers, k: Key) -> bool {
    matches_ex(i, &[], m, k, false, Modifiers::NONE)
}

/// [`matches`] over the input's events and `extra`: the clipboard events the runtime routed to the window as edit
/// commands (it keeps them from the raw input when no framework component takes them).
fn matches_with(i: &egui::InputState, extra: &[egui::Event], m: Modifiers, k: Key) -> bool {
    matches_ex(i, extra, m, k, false, Modifiers::NONE)
}

/// [`matches_with`], optionally only for a fresh press (a held key's repeats don't count), and with the
/// modifiers in `held` taken off the press first: the ⌘ still down from a chord's first key.
pub(crate) fn matches_ex(i: &egui::InputState, extra: &[egui::Event], m: Modifiers, k: Key, fresh: bool, held: Modifiers) -> bool {
    // the windowing layer turns ⌘C / ⌘X / ⌘V (with any other modifiers held) and the keyboard's
    // Copy / Cut / Paste keys into these on Windows and Linux (macOS's menu bar takes them first);
    // without ⌘/Ctrl held they came from a key that is the plain command (Windows' ⇧Insert pastes)
    let clipboard = if i.modifiers.command { i.modifiers } else { Modifiers::COMMAND };
    i.events.iter().chain(extra).any(|e| {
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
        key_matches(*key, *physical_key, stripped, m, k)
    })
}

/// The keys egui names for the punctuation a layout types: the ones a digit-row key can type instead of its digit.
fn is_symbol(k: Key) -> bool {
    matches!(
        k,
        Key::Colon
            | Key::Comma
            | Key::Backslash
            | Key::Slash
            | Key::Pipe
            | Key::Questionmark
            | Key::Exclamationmark
            | Key::OpenBracket
            | Key::CloseBracket
            | Key::OpenCurlyBracket
            | Key::CloseCurlyBracket
            | Key::Backtick
            | Key::Minus
            | Key::Period
            | Key::Plus
            | Key::Equals
            | Key::Semicolon
            | Key::Quote
    )
}

/// Whether a command has the plain key `k` as its shortcut or as an alias.
fn claimed(keymap: &Keymap, k: Key) -> bool {
    let plain = (Modifiers::NONE, k);
    assigned(keymap).any(|sc| parse(sc) == Some(plain)) || ALIASES.iter().any(|(sc, ..)| parse(sc) == Some(plain))
}

/// A rating or color-label key at its digit, pressed on a layout that types punctuation there: French AZERTY types
/// `&é"'(-è_çà` on the digit row and needs Shift for the digits. egui-winit names the typed character as the key when egui
/// has a key for it (`'`, `-`, `!`, `+`) and keeps the key's place in `physical_key`, so the digit shortcut also matches
/// the key by its place. Not when another command has the typed key (`-` is Decrease Grid Thumbnail Size's), when ⌘, ⌥ or ⌃
/// is held, or for a key the user moved: only the digit defaults. A key whose character is no punctuation stays what it is:
/// the numpad's arrows and Home with Num Lock off, over the 4 and the 7. On Windows and Linux AltGr reaches egui without ⌃ or
/// ⌥ (winit drops them), so AltGr+4 (`{`) rates there too, as AltGr with the digit-row keys egui has no key for already did.
fn digit_by_place(i: &egui::InputState, keymap: &Keymap, b: &Bindable, sc: &str, digit: Key) -> bool {
    // the cheap checks first: this runs for every bound command, every frame
    if b.default != Some(sc) || culling_key(b.id).is_none() {
        return false;
    }
    let Some(typed) = i.events.iter().find_map(|e| match e {
        egui::Event::Key { key, physical_key: Some(place), pressed: true, modifiers, .. }
            if *place == digit && modifiers.is_none() && is_symbol(*key) =>
        {
            Some(*key)
        }
        _ => None,
    }) else {
        return false;
    };
    !claimed(keymap, typed)
}

/// Whether a key press of `key` (on the physical key `physical`) with `modifiers` is the chord `m` + `k`.
fn key_matches(key: Key, physical: Option<Key>, modifiers: Modifiers, m: Modifiers, k: Key) -> bool {
    // `Ctrl` is the physical Control key (on macOS distinct from Cmd; elsewhere Cmd = Ctrl);
    // "Delete" (⌫ = Backspace) also matches forward-delete
    // and a Ctrl+Cmd binding (⌃⌘F) wants both keys; on macOS ⌃⌘F is not ⌘F with Control held (there
    // `mac_cmd` is ⌘, and Control held is no ⌘)
    let ctrl_ok = if m.ctrl { modifiers.ctrl } else { !modifiers.ctrl || (modifiers.command && !modifiers.mac_cmd) };
    // with ⌘ held on macOS (`mac_cmd`) a Control binding needs the ⌘ in it too; elsewhere Ctrl is Command
    let cmd_ok = if m.ctrl && !modifiers.mac_cmd { !m.command || modifiers.command } else { modifiers.command == m.command };
    // winit can report shifted digits as punctuation (Shift+1 = `!`). Recognize the
    // physical number key for culling, without changing layout-aware letter shortcuts.
    let shifted_digit = m.shift
        && physical == Some(k)
        && matches!(k, Key::Num0 | Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Num8 | Key::Num9);
    (key == k || shifted_digit || (k == Key::Backspace && key == Key::Delete))
        && ctrl_ok
        && cmd_ok
        && modifiers.shift == m.shift
        && modifiers.alt == m.alt
}

/// Every shortcut the keymap gives to a command now, in either slot.
fn assigned(keymap: &Keymap) -> impl Iterator<Item = &str> {
    use crate::keybinds::model;
    bindable().iter().flat_map(move |b| (0..model::SLOTS).filter_map(move |slot| model::effective(keymap, b.id, slot)))
}

/// Whether the chord `mods` + `key` is a command binding the shortcut pass would act on: a bindable command's
/// shortcut or an alias, not one the native menu bar takes itself.
pub(crate) fn bound(app: &LightcraftApp, mods: Modifiers, key: Key) -> bool {
    let native = |sc: &str| app.native_shortcuts.contains(sc);
    let keymap = &app.ui.settings.keymap;
    let aliases = ALIASES.iter().map(|(sc, _, _)| *sc);
    assigned(keymap).chain(aliases).any(|sc| !native(sc) && parse(sc).is_some_and(|(m, k)| key_matches(key, Some(key), mods, m, k)))
}

/// Default brackets rate in grids, and the default backslash shows / hides the Filter Bar there
/// (Lightroom Classic's Library keys; Detail keeps brush size and Show Original). The full-screen
/// preview keeps the grid's view but shows the photo alone, so backslash stays Show Original there.
/// The Map view has no original to show, so its backslash shows / hides the map's filter bar, and
/// its Cmd+K locks the markers instead of adding keywords (Lightroom Classic's Map module keys). In
/// the Map view also: H hides / shows the pins (Remove elsewhere), O shows / hides the saved
/// locations list (the mask overlay elsewhere), `=` / `-` zoom the map (the grid's thumbnail size
/// elsewhere), Cmd+= / Cmd+- / Cmd+0 zoom it in, out and fit it to the photos, Cmd+1… pick the Map Style
/// list's styles (the edit sections elsewhere) and Cmd+Shift+K shows / hides the map legend.
/// Remapped brush and Show Original keys retain their action, and a saved assignment of the key to
/// another command takes precedence over this default.
fn grid_key_command(keymap: &Keymap, grid: bool, map: bool, fullscreen: bool, id: &'static str, shortcut: (Modifiers, Key)) -> Option<&'static str> {
    let command = match (grid, id, shortcut) {
        (_, "view.showOriginal", (m, Key::Backslash)) if map && m == Modifiers::NONE && !fullscreen => "view.toggleMapFilter",
        (_, "panel.addKeywords", (m, Key::K)) if map && m == Modifiers::COMMAND && !fullscreen => "map.lockMarkers",
        (_, "panel.remove", (m, Key::H)) if map && m == Modifiers::NONE && !fullscreen => "map.showPins",
        (_, "view.maskOverlay", (m, Key::O)) if map && m == Modifiers::NONE && !fullscreen => "map.showLocations",
        (_, "view.thumbSizeUp", (m, Key::Equals)) if map && m == Modifiers::NONE && !fullscreen => "map.zoomIn",
        (_, "view.thumbSizeDown", (m, Key::Minus)) if map && m == Modifiers::NONE && !fullscreen => "map.zoomOut",
        (_, "view.zoomIn", (m, Key::Equals)) if map && m == Modifiers::COMMAND && !fullscreen => "map.zoomIn",
        (_, "view.zoomOut", (m, Key::Minus)) if map && m == Modifiers::COMMAND && !fullscreen => "map.zoomOut",
        (_, "view.zoomFit", (m, Key::Num0)) if map && m == Modifiers::COMMAND && !fullscreen => "map.fit",
        (_, "panel.editKeywords", (m, Key::K)) if map && m == Modifiers::COMMAND | Modifiers::SHIFT && !fullscreen => "map.legend",
        (_, "section.light", (m, Key::Num1)) if map && m == Modifiers::COMMAND && !fullscreen => "map.style1",
        (_, "section.color", (m, Key::Num2)) if map && m == Modifiers::COMMAND && !fullscreen => "map.style2",
        (_, "section.effects", (m, Key::Num3)) if map && m == Modifiers::COMMAND && !fullscreen => "map.style3",
        (_, "section.detail", (m, Key::Num4)) if map && m == Modifiers::COMMAND && !fullscreen => "map.style4",
        (_, "section.optics", (m, Key::Num5)) if map && m == Modifiers::COMMAND && !fullscreen => "map.style5",
        (_, "section.lensBlur", (m, Key::Num6)) if map && m == Modifiers::COMMAND && !fullscreen => "map.style6",
        (true, "brush.smaller", (m, Key::OpenBracket)) if m == Modifiers::NONE => "photo.decreaseRating",
        (true, "brush.larger", (m, Key::CloseBracket)) if m == Modifiers::NONE => "photo.increaseRating",
        (true, "view.showOriginal", (m, Key::Backslash)) if m == Modifiers::NONE && !fullscreen => "view.filterBar",
        _ => return Some(id),
    };
    if keymap.iter().any(|(other, sc)| other != id && find_bindable(other).is_some() && parse(sc) == Some(shortcut)) { None } else { Some(command) }
}

/// The default thumbnail keys have no grid to size in Detail. Keep custom bindings independent
/// and leave the plus alias and the native menu in sync with the regular shortcut pass.
fn edit_key_command(app: &LightcraftApp, id: &'static str, key: (Modifiers, Key)) -> &'static str {
    if tool_panel(app) != crate::state::RightPanel::Edit {
        return id;
    }
    let target = match (id, key) {
        ("view.thumbSizeUp", (m, Key::Equals | Key::Plus)) if m == Modifiers::NONE => "develop.nudgeFocused",
        ("view.thumbSizeUp", (m, Key::Plus)) if m == Modifiers::SHIFT => "develop.increaseFocusedLarge",
        ("view.thumbSizeDown", (m, Key::Minus)) if m == Modifiers::NONE => "develop.decreaseFocused",
        _ => return id,
    };
    if app.ui.settings.keymap.contains_key(target) { id } else { target }
}

/// Whether the current view takes `sc`, the key of menu command `id`, for its own command (Cmd+1 picks a
/// map style there, not the Light section): the menus then don't show it on `id`, so the macOS menu
/// bar doesn't claim the key before the Map view sees it.
pub(crate) fn map_view_takes(app: &LightcraftApp, id: &str, sc: &str) -> bool {
    let (Some(b), Some(key)) = (find_bindable(id), parse(sc)) else { return false };
    edit_key_command(app, b.id, key) != b.id
        || (app.ui.view == crate::state::ViewMode::Map
            && grid_key_command(&app.ui.settings.keymap, false, true, app.ui.fullscreen, b.id, key).is_some_and(|c| c != b.id))
}

/// Content widgets keep keyboard ownership, including text fields and arrow-driven sliders.
/// Dock chrome owns activation, traversal, resizing and cancellation; its other keys reach commands.
fn keyboard_owned(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    // (fork) a focused row of the Remove panel's boxes takes Delete itself
    if crate::reflections_boxes::row_has_focus(app, ctx) && ctx.input(|i| i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace)) {
        return true;
    }
    // Keep the face box's keys in pressed_in, without suppressing a
    // separate shortcut delivered in the same frame.
    if crate::canvas_keys::box_focus(ctx).is_some() {
        return false;
    }
    // a row of the Map view's saved-locations list keeps the keys it acts on (F2 renames it, not the photos)
    if crate::panels::map::locations::row_has_focus(ctx) {
        return ctx.input(|input| {
            [Key::Tab, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown, Key::Enter, Key::Space, Key::F2, Key::Menu, Key::F10]
                .iter()
                .any(|key| input.key_pressed(*key))
        });
    }
    // A framework stop keeps the keys it uses (the runtime takes them); only one that types owns the rest.
    if craft::ui::runtime::focus::focused_rec(ctx).is_some() {
        // A focused control that doesn't type still owns activation and navigation (Enter, Space, Tab and the
        // arrows: a host target reads them from egui's input too); its letters and Escape stay the app's.
        return crate::text_field::typing(ctx)
            || ctx.input(|input| {
                [Key::Enter, Key::Space, Key::Tab, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown]
                    .iter()
                    .any(|key| input.key_pressed(*key))
            });
    }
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
    // a row of the mask list keeps the keys dock chrome did: `,` and `.` still step the masks from it
    // (dock tabs and dividers are framework stops now, handled above)
    if !crate::panels::mask_list::row_has_focus(app, ctx) {
        return true;
    }
    ctx.input(|input| {
        [Key::Enter, Key::Space, Key::Tab, Key::Escape, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown]
            .iter()
            .any(|key| input.key_pressed(*key))
    })
}

/// The digits an Alt chord of the app's can use (the keyword set keys ⌥0–⌥9, and what the keymap binds there).
const ALT_DIGITS: [(Key, &str); 10] = [
    (Key::Num0, "Alt+0"),
    (Key::Num1, "Alt+1"),
    (Key::Num2, "Alt+2"),
    (Key::Num3, "Alt+3"),
    (Key::Num4, "Alt+4"),
    (Key::Num5, "Alt+5"),
    (Key::Num6, "Alt+6"),
    (Key::Num7, "Alt+7"),
    (Key::Num8, "Alt+8"),
    (Key::Num9, "Alt+9"),
];

fn alt_digit_owner() -> egui::Id {
    egui::Id::unique("lc-alt-digit-shortcuts")
}

/// Holds the Alt+digit chords for the app, every pass the app's shortcuts are live. The runtime turns a digit typed with
/// Alt alone into Alt-code entry (⌥0 then types nothing, and the shortcut never sees the key) unless a component claims
/// the chord; a held chord reaches the app instead, and `handle` reads it back. While the shortcuts dialog records a binding,
/// the same claim lets its recorder see the chord before Alt-code entry consumes the digit.
pub(crate) fn hold_alt_digits(app: &LightcraftApp, ctx: &egui::Context) {
    if crate::panels::notices::blocks_input(app) || crate::panels::library_problem::blocks_dialog_input(app) {
        return;
    }
    let recording = matches!(app.ui.dialog, Some(crate::state::Dialog::Shortcuts)) && app.recording_shortcut.is_some();
    if !recording && (app.ui.dialog.is_some() || app.ui.name_edit.is_some() || keyboard_owned(app, ctx)) {
        return;
    }
    for (_, text) in ALT_DIGITS {
        if let Ok(chord) = craft::keymap::Chord::parse(text) {
            craft::ui::runtime::keys::capture(ctx, alt_digit_owner(), chord);
        }
    }
}

/// A plain letter or digit typed while a framework menu or list is open: the open menu's, not a shortcut.
fn letters_to_menu(ctx: &egui::Context) -> bool {
    use craft::ui::runtime::overlay;
    // (a popup only: a floating panel takes keys too, and the app's shortcuts work over it)
    overlay::top(ctx).and_then(|id| overlay::entry(ctx, id)).is_some_and(|entry| entry.rank == overlay::Rank::Popup)
        && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. } if !modifiers.command && !modifiers.ctrl && !modifiers.alt && *key != Key::Escape)))
}

/// Commands that expand or collapse an entire folder branch in the Library sidebar (#3629).
const FOLDER_BRANCH_COMMANDS: [&str; 2] = ["folder.expandAll", "folder.collapseAll"];

fn folder_branch_owner() -> egui::Id {
    egui::Id::unique("lc-folder-branch-shortcuts")
}

fn to_craft_chord(ctx: &egui::Context, m: Modifiers, k: Key) -> Option<craft::keymap::Chord> {
    let key = craft::keymap::Key::from_egui(k)?;
    let mods = craft::keymap::Mods::from_egui(&m, craft::keymap::Platform::of_egui(ctx.os()));
    Some(craft::keymap::Chord { mods, key })
}

/// The one-key shortcuts of the branch commands now: both slots (a chord is [`crate::keybinds::runtime`]'s), while the
/// command's condition holds and the native menu bar doesn't take the key itself.
fn folder_branch_bindings(app: &LightcraftApp, ctx: &egui::Context) -> Vec<(&'static str, Modifiers, Key)> {
    use crate::keybinds::model;
    let keymap = &app.ui.settings.keymap;
    let cx = crate::keybinds::when::Context::of_app(app, ctx);
    FOLDER_BRANCH_COMMANDS
        .into_iter()
        .filter(|id| model::conditions::holds(keymap, id, &cx))
        .flat_map(|id| (0..model::SLOTS).filter_map(move |slot| model::effective(keymap, id, slot)).map(move |sc| (id, sc)))
        .filter(|(_, sc)| !app.native_shortcuts.contains(*sc))
        .filter_map(|(id, sc)| parse(sc).map(|(m, k)| (id, m, k)))
        .collect()
}

fn folder_branch_shortcuts_live(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    crate::panels::left::library_visible(app) && folder_branch_keyboard_available(app, ctx)
}

fn folder_branch_keyboard_available(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    app.ui.dialog.is_none()
        && app.ui.name_edit.is_none()
        && app.recording_shortcut.is_none()
        // (fork) the Command Palette, the Assign Shortcut box and a chord waiting for its next key read the keys themselves
        && app.ui.palette.is_none()
        && app.keybinds.capture.is_none()
        && app.keybinds.pending.is_none()
        && !crate::panels::notices::blocks_input(app)
        && !crate::panels::library_problem::blocks_dialog_input(app)
        // the update prompt keeps `handle` from running, so nobody would read a held chord
        && !crate::updates_ui::blocks_input(app)
        && !popup_open(app, ctx)
        && !crate::text_field::typing(ctx)
        && !crate::panels::map::locations::row_has_focus(ctx)
        && !crate::widgets::slider_has_focus(ctx)
        && !crate::canvas_keys::has_focus(ctx)
}

/// End a pass before a branch shortcut if earlier input could affect its target, or after it
/// before another action can do so. The sidebar applies navigation while drawing, so the next
/// action needs a new pass to see the result of the preceding one. Return an index into the
/// combined stream: native input first, followed by the synthetic events eligible this frame.
pub(crate) fn folder_branch_batch_end<'a>(app: &LightcraftApp, ctx: &egui::Context, events: impl Iterator<Item = &'a egui::Event>) -> Option<usize> {
    // An earlier shortcut can show the Library. Split its input even if a branch chord
    // could not currently fire, so the reveal and draw happen first.
    if !folder_branch_keyboard_available(app, ctx) || crate::library_open::blocks_input(app) {
        return None;
    }
    let bindings = folder_branch_bindings(app, ctx);
    let mut previous = None;
    let mut modifiers_at = None;
    for (index, event) in events.enumerate() {
        let branch = match event {
            egui::Event::ModifiersChanged(_) => {
                modifiers_at.get_or_insert(index);
                continue;
            }
            egui::Event::Key { pressed: false, .. } | egui::Event::Text(_) => {
                // Keep releases and the text paired with a press together with that press.
                modifiers_at = None;
                continue;
            }
            egui::Event::Key { key, physical_key, modifiers, .. } => {
                bindings.iter().any(|&(_, m, k)| key_matches(*key, *physical_key, *modifiers, m, k))
            }
            _ => false,
        };
        if previous.is_some_and(|prior_branch| prior_branch || branch) {
            return Some(modifiers_at.unwrap_or(index));
        }
        previous = Some(branch);
        modifiers_at = None;
    }
    None
}

/// Holds the active shortcuts for `folder.expandAll` and `folder.collapseAll` so the
/// framework's sidebar tree does not turn `Ctrl`/`Cmd` + Left/Right into horizontal move intents
/// before app shortcuts run (#3629). Yields to text fields, dialogs, popups, and plain arrow keys.
pub(crate) fn hold_folder_branch_shortcuts(app: &LightcraftApp, ctx: &egui::Context) {
    if !folder_branch_shortcuts_live(app, ctx) {
        return;
    }
    for (_, m, k) in folder_branch_bindings(app, ctx) {
        if (m.command
                || m.mac_cmd
                || m.ctrl
                || m.alt
                || (m.shift && matches!(k, Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown))
                // Rebound letters and function keys must share the captured commands' order.
                || !matches!(k, Key::Tab | Key::Space | Key::Enter | Key::Escape | Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown))
            && let Some(chord) = to_craft_chord(ctx, m, k)
        {
            craft::ui::runtime::keys::capture(ctx, folder_branch_owner(), chord);
        }
    }
}

/// Dispatch the global shortcut pass. It yields while a dialog, prompt, blocking library window,
/// library waiting to open, text field, name edit or shortcut recording owns input, then fires saved command bindings,
/// aliases and fixed photo keys, respecting native menu ownership and open popups.
pub fn handle(app: &mut LightcraftApp, ctx: &egui::Context) {
    // Left/Right the value-hover pass took from the input: taken now, so they are consumed even when this pass
    // returns early. A stash of an earlier pass that never ran has lost its moment.
    let (held, nudged) = crate::panels::edit::take_horizontal(ctx);
    ctx.data_mut(|data| data.remove::<Deferred>(deferred_key()));
    // Alt+digit presses the runtime held back for the app (see `hold_alt_digits`) come back as ordinary key events,
    // so the bindings below read them like any other key.
    for (key, text) in ALT_DIGITS {
        if let Ok(chord) = craft::keymap::Chord::parse(text)
            && craft::ui::runtime::keys::take_claimed(ctx, alt_digit_owner(), chord)
        {
            let modifiers = Modifiers { alt: true, ..Modifiers::NONE };
            ctx.input_mut(|i| i.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }));
        }
    }
    let branch_bindings: Vec<_> =
        folder_branch_bindings(app, ctx).into_iter().filter_map(|(id, m, k)| Some((to_craft_chord(ctx, m, k)?, (id, m, k)))).collect();
    let branch_chords: Vec<_> = branch_bindings.iter().map(|(chord, _)| *chord).collect();
    let mut claimed_branch = Vec::new();
    while let Some((chord, place)) = craft::ui::runtime::keys::take_first_claimed_placed(ctx, folder_branch_owner(), &branch_chords) {
        if let Some((_, binding)) = branch_bindings.iter().find(|(bound, _)| *bound == chord) {
            claimed_branch.push((place, *binding));
        }
    }
    if folder_branch_shortcuts_live(app, ctx) {
        // The framework may still have last frame's captures after rebinding. Insert
        // a remaining branch shortcut at its original position beside captured chords.
        let original = craft::ui::runtime::keys::pass_events(ctx);
        ctx.input_mut(|input| {
            let mut original = original.iter();
            input.events.retain(|event| {
                let egui::Event::Key { key, physical_key, pressed: true, modifiers, .. } = event else { return true };
                let Some((_, binding @ (_, m, k))) = branch_bindings.iter().find(|(_, (_, m, k))| {
                    !matches!(k, Key::Tab | Key::Space | Key::Enter | Key::Escape | Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown)
                        && key_matches(*key, *physical_key, *modifiers, *m, *k)
                }) else {
                    return true;
                };
                if app.native_shortcuts.contains(&format(*m, *k).unwrap_or_default()) {
                    return true;
                }
                let Some((place, _)) = original.find(|(_, before)| before == event) else { return true };
                claimed_branch.push((Some(*place), *binding));
                false
            });
        });
    }
    claimed_branch.sort_by_key(|(place, _)| *place);
    // Space held over a tool ends when the key is up, whoever has the keyboard by then
    crate::space_hand::tick(app, ctx);
    // the host's clipboard events of this pass, read now whoever has the keyboard: one a dialog or field had must
    // not fire later
    let mut clips = take_clipboard(ctx, app.keybinds.capture.is_some());
    if ctx.data_mut(|data| data.remove_temp::<bool>(panel_tab_id())).unwrap_or_default() {
        clips.push(egui::Event::Key { key: Key::Tab, physical_key: Some(Key::Tab), pressed: true, repeat: false, modifiers: Modifiers::SHIFT });
    }
    // the Assign Shortcut box reads its keys first: a dialog under it must not see its Esc (a quit
    // prompt or the library window in front of it owns the keys instead)
    if !crate::panels::notices::blocks_input(app) && !crate::panels::library_problem::blocks_dialog_input(app) {
        if app.keybinds.capture.is_some() {
            // (the keys kept from the framework for it, see `reserve_recording`)
            ctx.input_mut(|i| i.events.append(&mut clips));
        }
        if crate::keybinds::capture::keys(app, ctx) {
            return;
        }
    }
    if !matches!(app.ui.dialog, Some(crate::state::Dialog::Shortcuts)) {
        app.recording_shortcut = None;
    }
    // A chord was held on what the last pass knew. If a dialog, popup or field has the keyboard by now, it goes back
    // into the input as the key press it was (a prompt or the blocking library window drops keys, this one too).
    if !claimed_branch.is_empty() && !folder_branch_shortcuts_live(app, ctx) {
        if !crate::panels::notices::blocks_input(app) && !crate::panels::library_problem::blocks_dialog_input(app) {
            let mac = ctx.os().is_mac();
            ctx.input_mut(|i| {
                for (_, (_, m, key)) in &claimed_branch {
                    let mut modifiers = *m;
                    modifiers.mac_cmd |= m.command && mac;
                    modifiers.ctrl |= m.command && !mac;
                    i.events.push(egui::Event::Key { key: *key, physical_key: Some(*key), pressed: true, repeat: false, modifiers });
                }
            });
        }
        claimed_branch.clear();
    }
    // Dialogs own their keys (including Esc and text editing); background photo actions wait. A
    // quit prompt or settings notice owns every key too: its Foreground dim only blocks the
    // pointer, so without this a rating or navigation shortcut would still act behind it. The
    // blocking library window (error or launch list) owns all app shortcuts for every settled
    // frame, not only its shield pass; its own list keys are consumed earlier by
    // `library_problem::logic`, and its buttons remain reachable through the control channel. A
    // library waiting to open (its message covers the window) owns them too (#2718).
    let covered = crate::panels::notices::blocks_input(app)
        || crate::panels::library_problem::blocks_dialog_input(app)
        || crate::library_open::blocks_input(app);
    if app.ui.dialog.is_some() || app.ui.palette.is_some() || covered {
        app.keybinds.pending = None;
        // a dialog or the palette owns the keys, except for shortcuts whose condition asks for it
        if !covered {
            fire_owned(app, ctx);
        }
        return;
    }
    if app.recording_shortcut.is_none() && app.ui.name_edit.is_none() && crate::panels::book::handle_key(app, ctx) {
        app.keybinds.pending = None;
        return;
    }
    // Raw input separates branch shortcuts from other actions. Resolve after drawing so the
    // target reflects the sidebar laid out for this pass, including any pending panel changes.
    if !claimed_branch.is_empty() {
        ctx.data_mut(|data| {
            data.get_temp_mut_or_default::<Vec<&'static str>>(deferred_branch_key()).extend(claimed_branch.into_iter().map(|(_, (id, _, _))| id));
        });
    }
    if app.recording_shortcut.is_none() && app.ui.name_edit.is_none() && crate::panels::person::handle_bulk_key(app, ctx) {
        app.keybinds.pending = None;
        return;
    }
    // an open dropdown list owns the keyboard: typed letters are its search, not shortcuts
    // (a framework menu too: a letter typed over it is the menu's)
    if crate::widgets::dropdown_search::list_open(ctx) || letters_to_menu(ctx) {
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
    // The arrows the pointer over a value readout took from the sliders go back to the shortcuts. With a nudge
    // waiting they run after the panels drew, so the nudge lands on the photo that is on screen first.
    if nudged {
        ctx.data_mut(|data| data.insert_temp(deferred_key(), Deferred(held)));
    } else {
        ctx.input_mut(|i| i.events.extend(held));
    }
    // the first key of a chord waits for the next; the next one finishes it (or cancels it). The clipboard presses
    // and the keys kept for a waiting chord are in `clips`: the chord pass reads them as input.
    let is_clip = |e: &egui::Event| matches!(e, egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_));
    let waiting = app.keybinds.pending.is_some();
    ctx.input_mut(|i| i.events.extend(clips.iter().filter(|e| waiting || is_clip(e)).cloned()));
    match crate::keybinds::runtime::poll(app, ctx) {
        crate::keybinds::runtime::Poll::Pass => ctx.input_mut(|i| i.events.retain(|e| !is_clip(e))),
        crate::keybinds::runtime::Poll::Swallow => return,
        crate::keybinds::runtime::Poll::Fire(id) => {
            fire_command(app, ctx, id);
            return;
        }
    }
    let (mut fire, aliased, h_press) = pressed_commands(app, ctx, clips);
    let in_map = app.ui.view == crate::state::ViewMode::Map && !app.ui.fullscreen;
    for (id, params) in aliased {
        // `+` sizes the grid's thumbnails; in the Map view it zooms the map, as `=` does there
        let id = if in_map && id == "view.thumbSizeUp" { "map.zoomIn" } else { id };
        fire_alias(app, ctx, id, params);
    }
    // while the Masking panel is open, an unmodified H that no assignment has claimed toggles the
    // mask pins (the View ▸ Show Mask Pins switch) instead of opening Remove; the full-screen
    // preview shows no panels and a minimized window hides the panel, so there H keeps its own
    // binding
    if h_press && tool_panel(app) == crate::state::RightPanel::Masking && crate::docking::exposed(app, crate::docking::Panel::Tools) {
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

/// Left/Right presses the pointer over a Develop value readout took from the sliders, kept for after the panels drew
/// (see [`finish_deferred`]).
#[derive(Clone, Default)]
struct Deferred(Vec<egui::Event>);

fn deferred_branch_key() -> egui::Id {
    egui::Id::unique("lc-deferred-folder-branch-keys")
}

fn deferred_key() -> egui::Id {
    egui::Id::unique("lc-deferred-hover-keys")
}

/// Runs the arrows [`handle`] held back for a value nudge, now that the panels drew and the nudge landed on the photo
/// on screen. A discarded pass gets another chance to draw the row. After the final pass,
/// a nudge that no row took is dropped before the deferred arrows run.
pub(crate) fn finish_deferred(app: &mut LightcraftApp, ctx: &egui::Context) {
    if ctx.will_discard() {
        return;
    }
    crate::panels::edit::guard_value_nudge(app, ctx);
    crate::widgets::drop_value_nudge(ctx);
    let branches = ctx.data_mut(|data| data.remove_temp::<Vec<&'static str>>(deferred_branch_key())).unwrap_or_default();
    if !branches.is_empty() && folder_branch_shortcuts_live(app, ctx) && !crate::library_open::blocks_input(app) {
        for id in branches {
            fire_command(app, ctx, id);
        }
    }
    let Some(Deferred(held)) = ctx.data_mut(|data| data.remove_temp::<Deferred>(deferred_key())) else { return };
    // The dialogs and prompts of `handle` own the keys still.
    if app.ui.dialog.is_some()
        || crate::panels::notices::blocks_input(app)
        || crate::panels::library_problem::blocks_dialog_input(app)
        || app.recording_shortcut.is_some()
        || app.ui.name_edit.is_some()
    {
        return;
    }
    // Only the held arrows are read: the pass's Escape, clipboard and window intents were handled by `handle`.
    let mut input = ctx.input(|i| i.clone());
    input.events = held;
    let popup_open = popup_open(app, ctx);
    let cx = crate::keybinds::when::Context::of_app(app, ctx);
    let scope = KeyScope { cx: &cx, box_focus: None, side_buttons_ignored: side_buttons_ignored(app, ctx) };
    let (fire, aliased, _) = pressed_in(app, &input, &[], false, popup_open, false, scope);
    let in_map = app.ui.view == crate::state::ViewMode::Map && !app.ui.fullscreen;
    for (id, params) in aliased {
        let id = if in_map && id == "view.thumbSizeUp" { "map.zoomIn" } else { id };
        fire_alias(app, ctx, id, params);
    }
    for f in fire {
        fire_command(app, ctx, &f);
    }
    ctx.request_repaint();
}

/// The keys pressed this frame: the commands to fire, the aliases (command and params) to run, and
/// whether an unmodified H that no keymap assignment has claimed was pressed (the Masking panel's
/// pin toggle, see `handle`).
fn pressed_commands(
    app: &LightcraftApp,
    ctx: &egui::Context,
    clips: Vec<egui::Event>,
) -> (Vec<String>, Vec<(&'static str, serde_json::Value)>, bool) {
    // An Escape no framework component took reaches the app as the window's Cancel (the runtime keeps the raw key):
    // the app's own Escape bindings (View ▸ Back and the like) read it there, last in the pass.
    // While a framework popup (a menu, a dropdown) is open the Escape is the popup's: the runtime lends the focused
    // row's unused Escape to the window, so taking it here, before the popup is drawn, would leave the menu open.
    let popup_owns_escape = craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys);
    let window_escape =
        !popup_owns_escape && craft::ui::runtime::keys::with_window_intents(ctx, false, |w| w.take(craft::ui::runtime::keys::Intent::Cancel));
    let popup_open = popup_open(app, ctx);
    // An Escape nothing took also lets go of a focused control that doesn't type, so the arrows go back to
    // the photos (#5656). When the keyboard put the control in charge (Tab), that is all the Escape does and the next
    // one runs Back; after a click on the control it still runs its command too.
    let mut escape_spent = false;
    if window_escape
        && !popup_open
        && !crate::text_field::typing(ctx)
        && let Some(rec) = craft::ui::runtime::focus::focused_rec(ctx)
    {
        ctx.memory_mut(|m| m.surrender_focus(rec.stop.root));
        ctx.request_repaint();
        escape_spent = crate::panels::scroll_focus::focus_by_keys(ctx);
    } else if !popup_open && crate::panels::scroll_focus::escape_let_go(ctx) {
        // (one of the app's own egui controls: egui has let go of it already)
        escape_spent = crate::panels::scroll_focus::focus_by_keys(ctx);
    }
    // The same for the clipboard events the runtime routed to the window as edit commands.
    let mut window_edits: Vec<egui::Event> = clips;
    craft::ui::runtime::keys::with_window_intents(ctx, false, |w| {
        while let Some(edit) = w.take_edit() {
            match edit {
                craft::behavior::EditCommand::Copy => window_edits.push(egui::Event::Copy),
                craft::behavior::EditCommand::Cut => window_edits.push(egui::Event::Cut),
                craft::behavior::EditCommand::Paste => window_edits.push(egui::Event::Paste(String::new())),
                _ => {}
            }
        }
        !window_edits.is_empty()
    });
    let cx = crate::keybinds::when::Context::of_app(app, ctx);
    let scope = KeyScope { cx: &cx, box_focus: crate::canvas_keys::box_focus(ctx), side_buttons_ignored: side_buttons_ignored(app, ctx) };
    ctx.input(|i| pressed_in(app, i, &window_edits, window_escape, popup_open, escape_spent, scope))
}

/// Whether something that closes on Escape is open, or a drag or field focus that Escape ends first: Escape's
/// command (Back, which also closes dialogs) waits until nothing is.
fn popup_open(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    // Esc that just took a text field's focus away (it gives back the field's text) does nothing else
    let popup_open = menu_open(ctx) || app.text_focus;
    // a drag in progress: Esc gives it up (`LightcraftApp::end_drags`) and does nothing else, even when no
    // button is down any more (a hidden pass can take the release before `end_drags` sees it)
    popup_open || app.ui.drag_active()
}

/// Whether a popup (a menu, a date picker's calendar) is open: it closes on Esc itself
/// (the in-window menu bar's menus are the framework's, not egui popups).
fn menu_open(ctx: &egui::Context) -> bool {
    egui::Popup::is_any_open(ctx)
        || craft::ui::menu::bar::is_open(ctx)
        || craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys)
}

/// Whether the mouse's Back / Forward buttons are ignored: while a menu is open (its actions are for the photo
/// it was opened on) and while photos, an album or a keyword are carried.
fn side_buttons_ignored(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    menu_open(ctx) || app.ui.drag_active()
}

/// What the window shows that changes which keys [`pressed_in`] reads: the face box that has the keyboard (its own keys
/// are not commands) and whether the mouse's Back / Forward buttons are ignored.
#[derive(Clone, Copy)]
struct KeyScope<'a> {
    /// What the shortcut conditions are read against.
    cx: &'a crate::keybinds::when::Context,
    box_focus: Option<crate::canvas_keys::BoxFocus>,
    side_buttons_ignored: bool,
}

/// The keys of `i` as commands: the commands to fire, the aliases to run and whether an unmodified H was pressed
/// (see [`pressed_commands`]). `window_edits` are the clipboard events the window took as edit commands and
/// `window_escape` an Escape it took as Cancel, and `escape_spent` an Escape that only let go of a control the keyboard
/// had focused: no Escape binding runs for it.
fn pressed_in(
    app: &LightcraftApp,
    i: &egui::InputState,
    window_edits: &[egui::Event],
    window_escape: bool,
    popup_open: bool,
    escape_spent: bool,
    scope: KeyScope<'_>,
) -> (Vec<String>, Vec<(&'static str, serde_json::Value)>, bool) {
    let KeyScope { cx, box_focus, side_buttons_ignored } = scope;
    let mut fire: Vec<String> = Vec::new();
    let in_map = app.ui.view == crate::state::ViewMode::Map;
    // the key each command in `fire` came from (the Map view's keys win over others on theirs)
    let mut fired_keys: Vec<(&'static str, (Modifiers, Key))> = Vec::new();
    // After removal the overlay keeps only Delete and Backspace.
    let pressed = |m: Modifiers, k: Key| {
        if box_focus.is_some() && m.is_none() && matches!(k, Key::Delete | Key::Backspace) {
            return false;
        }
        if box_focus == Some(crate::canvas_keys::BoxFocus::Handle)
            && (m.is_none() || m == Modifiers::SHIFT)
            && matches!(k, Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown | Key::Enter | Key::Space)
        {
            return false;
        }
        matches_with(i, window_edits, m, k) || (window_escape && k == Key::Escape && m == Modifiers::NONE)
    };
    // shortcuts the native menu bar handles (it consumes those key presses itself)
    let native = |sc: &str| app.native_shortcuts.contains(sc);
    let mut aliased: Vec<(&'static str, serde_json::Value)> = Vec::new();
    let h_press;
    let keymap = &app.ui.settings.keymap;
    let grid = library_grid(app);
    // The grid navigation keys act on the photos in view, so they wait while the full-screen preview
    // covers the grid: a key must not move the selection onto photos nobody can see.
    let grid_navigation = grid && !app.ui.fullscreen;
    // keys the user gave to a known command: the fixed bindings below (aliases, ratings) yield to them
    let holds = |id: &str| crate::keybinds::model::conditions::holds(keymap, id, cx);
    let taken: Vec<(Modifiers, Key)> =
        saved_keys(keymap).filter(|(id, _)| holds(id)).map(|(_, k)| k).chain(crate::keybinds::model::extra_taken_in(keymap, cx)).collect();
    let second = crate::keybinds::model::second_singles(keymap);
    {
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
                && !(k == Key::Escape && (popup_open || escape_spent))
                && (pressed(m, k) || digit_by_place(i, keymap, b, sc, k))
                && holds(b.id)
                && let Some(id) = grid_key_command(keymap, grid, in_map, app.ui.fullscreen, b.id, (m, k))
            {
                if id == "view.zoomToggle" && k == Key::Space {
                    // Toggle Zoom given Space in the keymap is the Space alias: the same hand and
                    // the same once-per-press
                    if !space_repeat {
                        aliased.push(("view.zoomToggle", json!({})));
                    }
                } else {
                    fire.push(culling_fire(id).unwrap_or_else(|| edit_key_command(app, id, (m, k)).to_string()));
                    fired_keys.push((b.id, (m, k)));
                }
            }
        }
        // a command's second shortcut, when it is one key (a chord is [`crate::keybinds::runtime`]'s):
        // a declared one runs as the fixed aliases always did, one the user chose like a first shortcut
        for (id, (m, k), sc, declared) in &second {
            // (in the Map view `+` zooms the map: Size Up's declared condition keeps it out of
            // that view, and `handle` turns it into Zoom In)
            let size_up_in_map = in_map && *id == "view.thumbSizeUp";
            // a held Space repeats: only its first press counts, as for the fixed aliases
            let escape_taken = *k == Key::Escape && (popup_open || escape_spent);
            if escape_taken || *k == Key::Space && space_repeat || !pressed(*m, *k) || !(holds(id) || size_up_in_map) {
                continue;
            }
            if *declared {
                if !native(sc) {
                    aliased.push((edit_key_command(app, id, (*m, *k)), serde_json::Value::Object(Default::default())));
                }
            } else if let Some(id) = grid_key_command(keymap, grid, in_map, app.ui.fullscreen, id, (*m, *k)) {
                fire.push(culling_fire(id).unwrap_or_else(|| edit_key_command(app, id, (*m, *k)).to_string()));
            }
        }
        for (sc, id, params) in ALIASES {
            if let Some((m, k)) = parse(sc).filter(|_| !native(sc))
                && !(k == Key::Escape && (popup_open || escape_spent))
                && !(k == Key::Space && space_repeat)
                && !taken.contains(&(m, k))
                && pressed(m, k)
            {
                aliased.push((edit_key_command(app, id, (m, k)), serde_json::from_str(params).unwrap_or_default()));
            }
        }
        fixed_photo_keys(i, &taken, grid_navigation, &mut fire);
        // the mouse's Back / Forward buttons always run Previous / Next Photo, one step per press in the
        // order pressed (issue #3303); not while a button is down (a slider, handle or pan drag would go
        // on with the next photo) or `side_buttons_ignored`
        if !side_buttons_ignored && !i.pointer.any_down() {
            for button in &app.side_button_presses {
                fire.push(if *button == egui::PointerButton::Extra1 { "library.previous" } else { "library.next" }.to_string());
            }
        }
        h_press = matches(i, Modifiers::NONE, Key::H) && !native("H") && !taken.contains(&(Modifiers::NONE, Key::H));
    }
    // the Map view's keys: there they take their key from any other command; elsewhere they don't fire
    let map_keys: Vec<(Modifiers, Key)> = fired_keys.iter().filter(|(id, _)| MAP_ONLY.contains(id)).map(|(_, k)| *k).collect();
    fire.retain(|f| {
        if MAP_ONLY.contains(&f.as_str()) { in_map } else { !(in_map && fired_keys.iter().any(|(id, k)| *id == f.as_str() && map_keys.contains(k))) }
    });
    (fire, aliased, h_press)
}

/// The fixed photo keys pressed: the rating keys with Shift (rate and advance) and, in a grid, the navigation keys. The plain
/// rating and color-label keys are commands of their own ([`CULLING_KEYS`]). Keys the user gave to a command (`taken`) are left alone.
fn fixed_photo_keys(i: &egui::InputState, taken: &[(Modifiers, Key)], grid_navigation: bool, fire: &mut Vec<String>) {
    for (n, key) in [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5].iter().enumerate() {
        // a press a command was given by the character it types (`Shift+!` on the 1 key) is that command's alone
        let typed_taken = i.events.iter().any(|e| {
            matches!(e, egui::Event::Key { key: typed, physical_key: Some(place), pressed: true, modifiers, .. }
                if place == key && modifiers.shift && taken.contains(&(*modifiers, *typed)))
        });
        if matches(i, Modifiers::SHIFT, *key) && !taken.contains(&(Modifiers::SHIFT, *key)) && !typed_taken {
            fire.push(format!("rate:{n}:1"));
        }
    }
    if !grid_navigation {
        return;
    }
    for (key, id) in [(Key::Home, "grid:first"), (Key::End, "grid:last")] {
        if matches(i, Modifiers::NONE, key) && !taken.contains(&(Modifiers::NONE, key)) {
            fire.push(id.to_string());
        }
    }
    for event in &i.events {
        let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { continue };
        if *modifiers != Modifiers::NONE || taken.contains(&(*modifiers, *key)) {
            continue;
        }
        match key {
            Key::PageUp => fire.push("grid:pageUp".into()),
            Key::PageDown => fire.push("grid:pageDown".into()),
            _ => {}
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
/// Auto Advance then moves on (next candidate in Compare, next photo elsewhere). The toast is the command's own
/// (`app::cull_toast`, shown by `run`), made before the advance, so it names the photo that changed; a refused key
/// shows no toast and changes nothing.
fn cull(app: &mut LightcraftApp, id: &str, mut params: serde_json::Value, advance: bool) {
    use crate::panels::compare;
    compare::target_active(app, &mut params);
    let was = app.session.active();
    let ok = app.run(id, params).is_ok();
    if ok && (advance || app.ui.auto_advance) {
        compare::advance(app, was);
    }
}

/// Whether a key's command that fails says why in a toast: an export that can't start, the panel
/// commands a locked workspace refuses, and a folder branch with nothing to expand or collapse.
fn says_refusal(id: &str) -> bool {
    matches!(id, "app.export" | "app.exportPrevious" | "tool.done" | "view.leftPanel" | "view.rightPanel" | "view.allPanels")
        || FOLDER_BRANCH_COMMANDS.contains(&id)
        || id.starts_with("panel.")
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
        && says_refusal(id)
    {
        // an export that can't start (e.g. no folder), or a panel a locked workspace keeps, says why instead of doing nothing
        app.toast_error(ctx, e);
    }
}

/// Run one fired command.
fn fire_command(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) {
    // a slideshow: ←/→ step (a cut)
    if app.ui.slideshow.is_some() && matches!(f, "library.next" | "library.previous") {
        let _ = app.run(if f == "library.next" { "slideshow.next" } else { "slideshow.previous" }, json!({}));
        return;
    }
    if brush_digit_key(app, ctx, f) || fire_rating_key(app, f) || fire_grid_key(app, ctx, f) || fire_flag_key(app, f) {
        return;
    }
    // in the full-screen preview (no panels) I cycles the info overlay instead
    if f == "panel.info" && app.ui.fullscreen {
        let _ = app.run("view.infoOverlay", json!({}));
        return;
    }
    if (f == "photo.delete" && delete_key(app, ctx)) || (f == "tool.brush" && brush_key(app, ctx)) || context_key_skipped(app, ctx, f) {
        return;
    }
    if matches!(f, "library.up" | "library.down") {
        up_down_key(app, ctx, f);
        return;
    }
    // Keep the panel's explanation if a photo has too few lines for the requested correction.
    if f == "geometry.upright" || f.starts_with("geometry.upright.") {
        match app.run(f, json!({})) {
            Ok(result) => crate::panels::right::upright_note(app, ctx, Some(&result)),
            Err(e) => app.toast(ctx, e),
        }
        return;
    }
    if f == "geometry.constrainCrop" {
        match app.run(f, json!({})) {
            Ok(result) => {
                if let Some(enabled) = result["enabled"].as_bool() {
                    app.toast(ctx, crate::i18n::tr(if enabled { "Constrain Crop On" } else { "Constrain Crop Off" }));
                }
            }
            Err(_) if app.session.active().is_none() => {}
            Err(e) => app.toast_error(ctx, e),
        }
        return;
    }
    let result = match app.run(f, json!({})) {
        Ok(result) => result,
        Err(e) => {
            if says_refusal(f) || matches!(f, "edit.undo" | "edit.redo") {
                app.toast_error(ctx, e);
            }
            return;
        }
    };
    let (action, label, reversed) = match f {
        "edit.undo" => (crate::i18n::tr("Undo"), &result["undone"], app.session.redo.last()),
        "edit.redo" => (crate::i18n::tr("Redo"), &result["redone"], app.session.undo.last()),
        _ => return,
    };
    // The engine appends recovery details to the result, leaving the history label unchanged.
    if let (Some(message), Some(entry)) = (label.as_str(), reversed)
        && message != entry.label
    {
        app.toast_error(ctx, message);
    } else {
        app.toast(ctx, action);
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

/// Rating and colour label keys; whether `f` was one. Their toast is the command's own (`app::cull_toast`).
fn fire_rating_key(app: &mut LightcraftApp, f: &str) -> bool {
    if let Some(rest) = f.strip_prefix("rate:") {
        let (n, adv) = rest.split_once(':').unwrap_or(("0", "0"));
        cull(app, "photo.rate", json!({"rating": n.parse::<u8>().unwrap_or(0)}), adv == "1");
    } else if matches!(f, "photo.decreaseRating" | "photo.increaseRating" | "photo.clearLabel") {
        cull(app, f, json!({}), false);
    } else if let Some(l) = f.strip_prefix("label:") {
        let l = toggled_label(app, l);
        cull(app, "photo.label", json!({"label": l}), false);
    } else {
        return false;
    }
    true
}

/// The label a colour label key (6-9) or Photo ▸ Set Color Label item gives: `none` when the active
/// photo has that label already, so a second press takes it off, as in Lightroom and as the Info
/// panel's colour circles do (issue #3081); else `label`.
pub(crate) fn toggled_label(app: &LightcraftApp, label: &str) -> String {
    let s = &app.session;
    let current = s.active().and_then(|id| s.catalog.photo(id)).and_then(|p| p.label);
    if current.is_some() && current == lightcraft_catalog::ColorLabel::parse(label) { "none".to_string() } else { label.to_string() }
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
    } else if matches!(f, "grid:pageUp" | "grid:pageDown") {
        let step = if f == "grid:pageUp" { -1.0_f32 } else { 1.0 };
        ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<f32>>(egui::Id::unique("grid-page-scroll")).push(step));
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

/// The flag keys; whether `f` was one. Their toast is the command's own (`app::cull_toast`).
fn fire_flag_key(app: &mut LightcraftApp, f: &str) -> bool {
    if matches!(f, "photo.cycleFlag" | "photo.increaseFlag" | "photo.decreaseFlag")
        || matches!(f, "photo.pick" | "photo.unflag")
        // X swaps the aspect ratio while Crop is visible.
        || (f == "photo.reject" && tool_panel(app) != crate::state::RightPanel::Crop)
    {
        cull(app, f, json!({}), false);
        true
    } else {
        false
    }
}

/// The right panel whose tool is on screen and so owns the keys it shares with the library: `ui.right` itself
/// outlives its view (it is saved, and stays while the grid, a comparison or the full-screen preview is
/// shown, where no tool can act), so everywhere but the single-photo view there is none.
fn tool_panel(app: &LightcraftApp) -> crate::state::RightPanel {
    if app.ui.view == crate::state::ViewMode::Detail && !app.ui.fullscreen { app.ui.right } else { crate::state::RightPanel::None }
}

/// `ui.right` as the shortcut conditions read it: a panel of a tool counts only where the tool can act
/// ([`tool_panel`]); the others (Info, Keywords…) are beside every view.
pub(crate) fn shown_panel(app: &LightcraftApp) -> crate::state::RightPanel {
    use crate::state::RightPanel as R;
    match app.ui.right {
        R::Crop | R::Remove | R::Masking | R::RedEye | R::Portrait | R::Negative => tool_panel(app),
        other => other,
    }
}

/// Whether the tool on screen takes the Delete key, so it never reaches the photo.
fn tool_takes_delete(app: &LightcraftApp) -> bool {
    use crate::state::RightPanel as R;
    match tool_panel(app) {
        R::Masking | R::Remove | R::RedEye => true,
        R::Crop => app.ui.tool == "guidedUpright",
        _ => false,
    }
}

/// Whether pressing Delete now would delete the selected photos permanently: the menus show the key
/// on Delete Permanently only then.
pub(crate) fn delete_key_deletes_permanently(app: &LightcraftApp) -> bool {
    !tool_takes_delete(app) && trashed_selection(app).is_some()
}

/// Delete acts on what's being edited: the active mask in the Masking panel; never the photo while retouching (spots
/// are removed from their own panel). Whether the key was used up. Only a tool that is on screen ([`tool_panel`])
/// takes it: otherwise Delete is the photo's, in the grids and the full-screen preview too.
fn delete_key(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    use crate::state::RightPanel as R;
    if tool_takes_delete(app) {
        match tool_panel(app) {
            // the selected part, else the mask
            R::Masking => {
                crate::panels::mask_parts::delete_selected(app);
            }
            R::Remove => {
                // fork (fork/glare-highlights.md): the selected glare box
                if let Some(i) = app.reflection_glare.selected {
                    if let Err(e) = app.run("reflection.box", json!({"remove": i})) {
                        app.toast(ctx, e);
                    }
                } else if app.session.active_spot.is_some() {
                    let _ = app.run("spot.delete", json!({}));
                }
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
            }
            R::Crop => delete_selected_guide(app),
            _ => {}
        }
        return true;
    }
    // photos in Recently Deleted are there already: Delete removes them for good, as the menus'
    // Delete Permanently does in their place, and a toast says how many (issue #4425)
    if let Some(ids) = trashed_selection(app) {
        match crate::menubar::run_item(app, "photo.deletePermanently", json!({"ids": ids})) {
            // it asks first, or said itself what went to the Trash and what could not (`dialogs/delete_permanently.rs`)
            Ok(r) if r.is_null() || ["trashed", "failed"].iter().any(|k| r[*k].as_array().is_some_and(|v| !v.is_empty())) => {}
            Ok(r) => {
                let n = r["deleted"].as_u64().unwrap_or(0);
                let what = crate::i18n::tr_format!("{n} photo{}", if n == 1 { "" } else { "s" }, n = n);
                app.toast(ctx, crate::i18n::tr_format!("Deleted {what} permanently", what = what));
            }
            Err(e) => app.toast(ctx, e),
        }
        return true;
    }
    // photos of Recently Deleted selected elsewhere: there is nothing to move, and the menus hide Delete
    // Photo for them, so say where they can be restored or deleted instead of asking to move them
    if deleted_selection(app).is_some() {
        app.toast(ctx, crate::i18n::tr("These photos are already in Recently Deleted: use Photo → Restore or Delete Permanently"));
        return true;
    }
    // in an album, Delete takes the photos out of the album only, as in Lightroom: they
    // stay in the library and their folder (issue #1805)
    crate::panels::dialogs::quick_delete::delete_key(app) || crate::menus::delete_in_album(app, ctx) || crate::menus::confirm_delete(app)
}

/// The selected photos, when there are some and every one of them is in Recently Deleted.
fn deleted_selection(app: &LightcraftApp) -> Option<Vec<u64>> {
    let s = &app.session;
    let ids = s.selected();
    let deleted = !ids.is_empty() && ids.iter().all(|id| s.catalog.photo(*id).is_some_and(|p| p.deleted));
    deleted.then(|| ids.iter().map(|id| id.0).collect())
}

/// The selected photos, when Recently Deleted is on screen and every one of them is in it. A
/// selection kept from another view, or one that adds a photo of the library to the deleted ones,
/// gives `None`: Delete then moves photos to Recently Deleted as anywhere else, and never deletes
/// a photo that is not there permanently.
fn trashed_selection(app: &LightcraftApp) -> Option<Vec<u64>> {
    deleted_selection(app).filter(|_| app.session.source == lightcraft_engine::LibrarySource::RecentlyDeleted)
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

/// Keys that mean something else in one panel: whether `f` was used up (or ignored) here, so nothing else runs for it.
fn context_key_skipped(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) -> bool {
    use crate::state::RightPanel as R;
    let right = tool_panel(app);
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
        "folder.expandAll" | "folder.collapseAll" => !folder_branch_shortcuts_live(app, ctx),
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

#[cfg(test)]
#[path = "shortcuts/tests_culling_keys.rs"]
mod culling_key_tests;

#[cfg(test)]
#[path = "shortcuts/tests_cull_feedback.rs"]
mod cull_feedback_tests;
