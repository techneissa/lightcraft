//! The keys that belong to no single command (ratings with Shift, keys with parameters, grid navigation), listed under the
//! commands.

use egui::RichText;

use crate::shortcuts::{self, Keymap};
use crate::theme::Tokens;

use super::super::{chord, model};

/// What an alias does, as the list names it: the color-label aliases (Shift+6–9) name their label.
fn alias_label(id: &'static str, params: &str) -> &'static str {
    let label = serde_json::from_str::<serde_json::Value>(params).ok().and_then(|p| p["label"].as_str().map(str::to_string));
    match (id, label.as_deref()) {
        ("photo.label", Some("red")) => "Red label and advance",
        ("photo.label", Some("yellow")) => "Yellow label and advance",
        ("photo.label", Some("green")) => "Green label and advance",
        ("photo.label", Some("blue")) => "Blue label and advance",
        _ => shortcuts::find_bindable(id).map_or(id, |b| b.label),
    }
}

/// The fixed keys, as (shortcut, label): the ones that aren't a command's own shortcut, which are keys with parameters
/// and the rating keys with Shift. The plain rating and color-label keys are commands of their own, rows of the window.
/// Static, so built once: the window reads it every frame it is open.
pub(crate) fn fixed_rows() -> &'static [(String, &'static str)] {
    static ROWS: std::sync::LazyLock<Vec<(String, &'static str)>> = std::sync::LazyLock::new(build_fixed_rows);
    &ROWS
}

fn build_fixed_rows() -> Vec<(String, &'static str)> {
    let mut fixed: Vec<(String, &'static str)> = Vec::new();
    for (sc, id, params) in shortcuts::ALIASES {
        fixed.push((sc.to_string(), alias_label(id, params)));
    }
    for (n, label) in [
        "Clear rating and advance",
        "Rate ★ and advance",
        "Rate ★★ and advance",
        "Rate ★★★ and advance",
        "Rate ★★★★ and advance",
        "Rate ★★★★★ and advance",
    ]
    .into_iter()
    .enumerate()
    {
        fixed.push((format!("Shift+{n}"), label));
    }
    // grid navigation (Photo Grid and Square Grid): fixed keys that belong to no single command
    for (sc, label) in [
        ("Home", "Grid: first photo of the view"),
        ("End", "Grid: last photo of the view"),
        ("Page Up", "Grid: scroll up one page"),
        ("Page Down", "Grid: scroll down one page"),
        ("Shift+Left", "Grid: add the previous photo to the selection"),
        ("Shift+Right", "Grid: add the next photo to the selection"),
    ] {
        fixed.push((sc.to_string(), label));
    }
    fixed
}

/// Keys that aren't a command's own shortcut (ratings with Shift, keys with parameters): listed, not editable.
/// One the user gave to a command shows struck through.
pub(super) fn fixed_keys(ui: &mut egui::Ui, t: &Tokens, mac: bool, needle: &str, keymap: &Keymap) {
    let fixed: Vec<_> = fixed_rows()
        .iter()
        .filter(|(sc, label)| {
            needle.is_empty() || crate::i18n::tr(label).to_lowercase().contains(needle) || chord::text(sc, mac).to_lowercase().contains(needle)
        })
        .collect();
    if fixed.is_empty() {
        return;
    }
    ui.add_space(14.0);
    ui.label(RichText::new(crate::i18n::tr("Fixed Keys")).font(t.semibold(12.5)).color(t.accent));
    ui.add_space(2.0);
    // keys the keymap gives to commands (single keys, second shortcuts, chord leaders) override these
    let taken: Vec<_> = shortcuts::saved_keys(keymap).map(|(_, k)| k).chain(model::extra_taken(keymap)).collect();
    egui::Grid::new("shortcuts-fixed").striped(true).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        for (sc, label) in fixed {
            ui.label(RichText::new(crate::i18n::tr(label)).color(t.text_label));
            let mut text = RichText::new(chord::text(sc, mac)).color(t.text_dim);
            if shortcuts::parse(sc).is_some_and(|k| taken.contains(&k)) {
                text = text.strikethrough();
            }
            ui.label(text);
            ui.end_row();
        }
    });
}
