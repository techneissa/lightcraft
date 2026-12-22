//! The fork's modules of the loupe (`fork/merging.md`).

pub(super) mod placed;

#[path = "after_pane.rs"]
pub(super) mod after_pane;
#[path = "brush_outline.rs"]
pub(super) mod brush_outline;
#[path = "brush_panel.rs"]
pub(super) mod brush_panel;
#[path = "brush_preview.rs"]
pub(crate) mod brush_preview;
#[path = "brush_resize.rs"]
pub(crate) mod brush_resize;
// fork (issue #481): the Recolor entry's oval area
#[path = "color_swap_area.rs"]
pub(super) mod color_swap_area;
#[path = "describe_area.rs"]
pub(crate) mod describe_area;
#[path = "eyedropper.rs"]
pub(crate) mod eyedropper;
#[path = "film_bar.rs"]
pub(super) mod film_bar;
#[path = "find_overlay.rs"]
pub(super) mod find_overlay;
// fork (issue #526): off-photo fade for radial and linear gradient guides
#[path = "guide_fade.rs"]
pub(super) mod guide_fade;
#[path = "keep_color_area.rs"]
pub(super) mod keep_color_area;
#[path = "object_box.rs"]
pub(crate) mod object_box;
#[path = "object_remove.rs"]
pub(super) mod object_remove;
// fork: the people picker over the loupe (`fork/retouch-foundation.md`)
#[path = "people_picker.rs"]
pub(crate) mod people_picker;
// fork: the prefetch while culling (#224, #223)
#[path = "prefetch.rs"]
pub(super) mod prefetch;
/// Fork (issue #288): Relight's light on the photo.
#[path = "relight.rs"]
pub(super) mod relight;
/// Fork (issue #294): what ⌥ shows while a Relight control is dragged.
#[path = "relight_alt.rs"]
pub(super) mod relight_alt;
