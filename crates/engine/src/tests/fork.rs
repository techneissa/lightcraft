//! The fork's tests beside `tests.rs`'s.

use super::*;

#[path = "animated_gif.rs"]
mod animated_gif;
#[path = "book.rs"]
mod book;
#[path = "book_preview.rs"]
mod book_preview;
#[path = "book_view.rs"]
mod book_view;
#[path = "cull_parse.rs"]
mod cull_parse;
#[path = "decode_once.rs"]
mod decode_once;
#[path = "decontaminate.rs"]
mod decontaminate;
#[path = "delete_local_rejected.rs"]
mod delete_local_rejected;
#[path = "exif_edit.rs"]
mod exif_edit;
#[path = "exif_xmp.rs"]
mod exif_xmp;
#[path = "file_trash.rs"]
mod file_trash;
#[path = "find_removals.rs"]
mod find_removals;
#[path = "hair_edges.rs"]
mod hair_edges;
#[path = "lama_fill.rs"]
mod lama_fill;
#[path = "learn.rs"]
mod learn;
#[path = "local_profiles.rs"]
mod local_profiles;
#[path = "people_parsing.rs"]
mod people_parsing;
#[path = "rename_names.rs"]
mod rename_names;
#[path = "shared_models.rs"]
mod shared_models;
#[path = "vision_edges.rs"]
mod vision_edges;
// macOS Colour needs macOS's own raw decoder: the test only means something on the Mac (fork is Mac only)
#[cfg(feature = "sam")]
#[path = "birefnet.rs"]
mod birefnet;
#[path = "brush_area.rs"]
mod brush_area;
#[path = "describe_region.rs"]
mod describe_region;
#[path = "journal_growth.rs"]
mod journal_growth;
#[cfg(target_os = "macos")]
#[path = "macos_colour.rs"]
mod macos_colour;
#[path = "macos_wb.rs"]
mod macos_wb;
#[path = "mask_clipboard.rs"]
mod mask_clipboard;
#[path = "match_look.rs"]
mod match_look;
#[path = "parse_ahead.rs"]
mod parse_ahead;
#[path = "parse_ahead_peek.rs"]
mod parse_ahead_peek;
#[path = "portrait_clipboard.rs"]
mod portrait_clipboard;
#[path = "portrait_presets.rs"]
mod portrait_presets;
#[path = "quick_filters.rs"]
mod quick_filters;
#[path = "retouch_background.rs"]
mod retouch_background;
#[path = "shared_strokes.rs"]
mod shared_strokes;
#[path = "sidecar_queue.rs"]
mod sidecar_queue;
#[path = "smart_local.rs"]
mod smart_local;
#[path = "spot_area.rs"]
mod spot_area;
#[path = "spot_rows.rs"]
mod spot_rows;
#[path = "spot_source.rs"]
mod spot_source;
