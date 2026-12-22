//! The fork's test modules (`fork/merging.md`).

#[path = "../../tests/fork/own_copies.rs"]
mod own_copies;

pub(crate) use own_copies::is_replaced;

mod crop_auto;
mod crop_move;
mod crop_steady;

#[path = "book.rs"]
mod book;
#[path = "book_preview.rs"]
mod book_preview;
#[path = "brush_area.rs"]
mod brush_area;
#[path = "brush_live.rs"]
mod brush_live;
#[path = "camera_colour.rs"]
mod camera_colour;
#[path = "clip_preview.rs"]
mod clip_preview;
#[path = "color_swap_rename.rs"]
mod color_swap_rename;
#[path = "delete_local_rejected.rs"]
mod delete_local_rejected;
#[path = "delete_permanently.rs"]
mod delete_permanently;
#[path = "denoise_auto.rs"]
mod denoise_auto;
#[path = "dialog_settings_width.rs"]
mod dialog_settings_width;
#[path = "dropdown_search_menus.rs"]
mod dropdown_search_menus;
#[path = "edit_all.rs"]
mod edit_all;
#[path = "exif_edit.rs"]
mod exif_edit;
#[path = "export_reveal.rs"]
mod export_reveal;
#[path = "find_removals.rs"]
mod find_removals;
#[path = "fixed_slider_labels.rs"]
mod fixed_slider_labels;
#[path = "fork_update.rs"]
mod fork_update;
#[path = "full_decode.rs"]
mod full_decode;
#[path = "hair_edges.rs"]
mod hair_edges;
#[path = "hover_help.rs"]
mod hover_help;
#[path = "learn_edits.rs"]
mod learn_edits;
#[path = "macos_colour.rs"]
mod macos_colour;
#[path = "mask_edge_rows.rs"]
mod mask_edge_rows;
#[path = "mask_float.rs"]
mod mask_float;
#[path = "mask_menus.rs"]
mod mask_menus;
#[path = "mask_name.rs"]
mod mask_name;
#[path = "mask_parts.rs"]
mod mask_parts;
#[path = "mask_recolor.rs"]
mod mask_recolor;
#[path = "mask_tint.rs"]
mod mask_tint;
#[path = "match_look.rs"]
mod match_look;
#[path = "object_remove.rs"]
mod object_remove;
#[path = "parse_ahead.rs"]
mod parse_ahead;
#[path = "people_parts.rs"]
mod people_parts;
#[path = "pins.rs"]
mod pins;
#[path = "portrait.rs"]
mod portrait;
#[path = "portrait_alt.rs"]
mod portrait_alt;
#[path = "portrait_background.rs"]
mod portrait_background;
#[path = "portrait_no_people.rs"]
mod portrait_no_people;
#[path = "portrait_presets.rs"]
mod portrait_presets;
#[path = "portrait_teeth_lips.rs"]
mod portrait_teeth_lips;
#[path = "quick_delete.rs"]
mod quick_delete;
#[path = "quick_filters.rs"]
mod quick_filters;
#[path = "remove_compact.rs"]
mod remove_compact;
#[path = "remove_fill.rs"]
mod remove_fill;
#[path = "remove_fixed_cost.rs"]
mod remove_fixed_cost;
#[path = "remove_lag.rs"]
mod remove_lag;
#[path = "renaming.rs"]
mod renaming;
#[path = "rough_mask.rs"]
mod rough_mask;
#[path = "selection_model.rs"]
mod selection_model;
#[path = "shortcut_backup.rs"]
mod shortcut_backup;
#[path = "shortcut_editing.rs"]
mod shortcut_editing;
#[path = "shortcut_when.rs"]
mod shortcut_when;
#[path = "shortcuts_window.rs"]
mod shortcuts_window;
#[path = "sidecar_queue.rs"]
mod sidecar_queue;
#[path = "smart_editing.rs"]
mod smart_editing;
#[path = "split_divider.rs"]
mod split_divider;
#[path = "spot_rows.rs"]
mod spot_rows;
#[path = "vision_edges.rs"]
mod vision_edges;
#[path = "zoom_reuse.rs"]
mod zoom_reuse;

/// `text` as this computer's region writes a number ("1,25" for "1.25" in the Netherlands): the framework's number
/// fields read what they show, so a test types it that way. Anything that is not a number stays as it is.
pub(crate) fn region_number(text: &str) -> String {
    let comma = craft::i18n::Region::system().decimal == Some(',');
    if comma && text.parse::<f64>().is_ok() { text.replace('.', ",") } else { text.to_owned() }
}
