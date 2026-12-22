//! The fork's own shortcut code: chords, second shortcuts and conditions (`fork/merging.md`).

use egui::{Key, Modifiers};

use super::{FOLDER_BRANCH_COMMANDS, Keymap, bindable, clipboard_id, fire_command, is_modifier, parse, tool_panel};
use crate::LightcraftApp;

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

/// Every shortcut the keymap gives to a command now, in either slot.
pub(super) fn assigned(keymap: &Keymap) -> impl Iterator<Item = &str> {
    use crate::keybinds::model;
    bindable().iter().flat_map(move |b| (0..model::SLOTS).filter_map(move |slot| model::effective(keymap, b.id, slot)))
}

/// A plain letter or digit typed while a framework menu or list is open: the open menu's, not a shortcut.
pub(super) fn letters_to_menu(ctx: &egui::Context) -> bool {
    use craft::ui::runtime::overlay;
    // (a popup only: a floating panel takes keys too, and the app's shortcuts work over it)
    overlay::top(ctx).and_then(|id| overlay::entry(ctx, id)).is_some_and(|entry| entry.rank == overlay::Rank::Popup)
        && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. } if !modifiers.command && !modifiers.ctrl && !modifiers.alt && *key != Key::Escape)))
}

/// The one-key shortcuts of the branch commands now: both slots (a chord is [`crate::keybinds::runtime`]'s), while the
/// command's condition holds and the native menu bar doesn't take the key itself.
pub(super) fn folder_branch_bindings(app: &LightcraftApp, ctx: &egui::Context) -> Vec<(&'static str, Modifiers, Key)> {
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

/// The shortcuts that still work while a dialog, the palette or a text box has the keyboard: the
/// ones whose condition needs it (`textFocus`, `dialogOpen`, `paletteOpen`).
pub(super) fn fire_owned(app: &mut LightcraftApp, ctx: &egui::Context) {
    for id in crate::keybinds::blocked::firing(app, ctx) {
        fire_command(app, ctx, id);
    }
}

/// How long a second digit after a first one still makes a two-digit value.
const DIGIT_PAIR_SECONDS: f64 = 0.8;

/// With a brush in use the digit keys set its strength, as in Photoshop: 1-9 are 10-90 %, 0 is 100 %,
/// and two digits typed quickly an exact value (`3` `5` is 35 %). The Masking brush's Flow, the
/// Remove tool's Opacity (letting a selected spot go, which keeps its own). Whether `f` was one of
/// those digits (the rating and colour label keys then leave the photo alone).
pub(super) fn brush_digit_key(app: &mut LightcraftApp, ctx: &egui::Context, f: &str) -> bool {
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

/// `ui.right` as the shortcut conditions read it: a panel of a tool counts only where the tool can act
/// ([`tool_panel`]); the others (Info, Keywords…) are beside every view.
pub(crate) fn shown_panel(app: &LightcraftApp) -> crate::state::RightPanel {
    use crate::state::RightPanel as R;
    match app.ui.right {
        R::Crop | R::Remove | R::Masking | R::RedEye | R::Portrait | R::Negative => tool_panel(app),
        other => other,
    }
}
