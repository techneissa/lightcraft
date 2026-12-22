//! The fork's own modules and code of this crate, kept out of official's `lib.rs`: a new module of the fork goes here,
//! and its name in the `use fork::{…}` list there.

#[path = "adaptive.rs"]
pub mod adaptive;
#[path = "color_swap.rs"]
pub mod color_swap;
#[path = "keep_color.rs"]
pub mod keep_color;
#[path = "mask_presets.rs"]
pub mod mask_presets;
#[path = "reflection_area.rs"]
pub mod reflection_area;
#[path = "relight.rs"]
pub mod relight;
#[path = "relight_effects.rs"]
pub mod relight_effects;
#[path = "relight_kinds.rs"]
pub mod relight_kinds;
#[path = "relight_presets.rs"]
pub mod relight_presets;
#[path = "relight_water.rs"]
pub mod relight_water;
#[path = "residual_look.rs"]
pub mod residual_look;
#[path = "retouch.rs"]
pub mod retouch;
#[path = "shared_strokes.rs"]
pub(crate) mod shared_strokes;
#[path = "spot_area.rs"]
pub mod spot_area;
#[path = "spot_circle.rs"]
pub mod spot_circle;

pub use color_swap::{ColorSwap, MAX_SWAPS, SwapArea};
pub use keep_color::KeepColor;
pub use reflection_area::{Glare, GlareStroke, ReflectionArea, ReflectionMode};
pub use residual_look::{LOOK_KNOTS, ResidualLook};
pub use spot_area::SpotArea;
pub use spot_circle::SpotCircle;

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    pub(super) static HASH64_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times [`DevelopSettings::hash64`] has run on this thread (a test counts what a stretch of frames hashes: each
/// call writes the whole settings, every stroke of every mask, to JSON).
#[cfg(any(test, feature = "test-hooks"))]
pub fn hash64_calls() -> usize {
    HASH64_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
#[path = "tests_prompt_region.rs"]
mod tests_prompt_region;
