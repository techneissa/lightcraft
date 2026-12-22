//! The fork's modules of `panels/edit` (`fork/merging.md`).

use lightcraft_develop::{Section, controls};

use super::{REL_TEMP, REL_TINT};
use crate::theme::Tokens;

#[path = "area_rows.rs"]
pub(super) mod area_rows;
#[path = "color_swap.rs"]
pub(super) mod color_swap;
#[path = "favorites.rs"]
pub(super) mod favorites;
#[path = "keep_color.rs"]
pub(super) mod keep_color;
#[path = "menu_level.rs"]
pub(super) mod menu_level;
#[path = "profile_search.rs"]
pub(super) mod profile_search;
/// Fork (issue #288): the Relight section.
#[path = "relight.rs"]
pub(super) mod relight;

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

/// The note under the Profile picker for a local profile the photo cannot use, in the app's language.
pub(super) fn local_profile_note(note: &lightcraft_pipeline::ColourNote) -> String {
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
pub(super) fn slider_group_divider(ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 7.0), egui::Sense::hover());
    let y = r.center().y.round() + 0.5;
    ui.painter().line_segment([egui::pos2(r.left() + 24.0, y), egui::pos2(r.right() - 22.0, y)], egui::Stroke::new(1.0, t.divider));
}
