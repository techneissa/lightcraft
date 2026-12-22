//! The fork's modules of `panels` (`fork/merging.md`).

use super::{TOAST_FADE_SECONDS, TOAST_REPAINT_MS};

#[path = "activity_ring.rs"]
pub mod activity_ring;
#[path = "book.rs"]
pub mod book;
#[path = "camera_colour.rs"]
pub mod camera_colour;
#[path = "clipping.rs"]
pub mod clipping;
#[path = "command_palette.rs"]
pub mod command_palette;
#[path = "decontaminate.rs"]
pub mod decontaminate;
#[path = "denoise_auto.rs"]
pub mod denoise_auto;
#[path = "depth_range.rs"]
pub mod depth_range;
#[path = "edit_all.rs"]
pub mod edit_all;
#[path = "edit_sections.rs"]
pub mod edit_sections;
#[path = "mask_favorites.rs"]
pub(crate) mod mask_favorites;
#[path = "mask_float.rs"]
pub(crate) mod mask_float;
#[path = "mask_grading.rs"]
pub mod mask_grading;
#[path = "mask_list.rs"]
pub(crate) mod mask_list;
#[path = "mask_menus.rs"]
pub mod mask_menus;
#[path = "mask_name.rs"]
pub mod mask_name;
#[path = "mask_parts.rs"]
pub mod mask_parts;
#[path = "mask_presets.rs"]
pub mod mask_presets;
#[path = "mask_recolor.rs"]
pub mod mask_recolor;
#[path = "mask_stop_ai.rs"]
pub mod mask_stop_ai;
#[path = "mask_thumbs.rs"]
pub(crate) mod mask_thumbs;
#[path = "mask_tiles.rs"]
pub mod mask_tiles;
#[path = "match_look.rs"]
pub mod match_look;
#[path = "person_parts_menu.rs"]
pub mod person_parts_menu;
#[path = "photo_menu.rs"]
pub mod photo_menu;
// fork: the Portrait tab (`fork/retouch-foundation.md`)
#[path = "portrait.rs"]
pub mod portrait;
#[path = "quick_filters.rs"]
pub mod quick_filters;
#[path = "rough_mask.rs"]
pub mod rough_mask;
#[path = "select_people.rs"]
pub mod select_people;
#[path = "selection_model.rs"]
pub mod selection_model;
#[path = "selection_order.rs"]
pub mod selection_order;
#[path = "split_divider.rs"]
pub mod split_divider;
#[path = "tool_strip_order.rs"]
pub mod tool_strip_order;
#[path = "topbar_items.rs"]
pub mod topbar_items;

/// How long to sleep after drawing a toast with `left` seconds to go: until its fade starts (the
/// toast is still), then a frame every 30 ms while it fades.
pub(super) fn toast_wake(left: f64) -> std::time::Duration {
    if left > TOAST_FADE_SECONDS {
        std::time::Duration::try_from_secs_f64(left - TOAST_FADE_SECONDS).unwrap_or_default()
    } else {
        std::time::Duration::from_millis(TOAST_REPAINT_MS)
    }
}

#[cfg(test)]
mod tests;
