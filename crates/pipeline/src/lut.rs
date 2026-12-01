//! 3D LUT profiles, backed by `craft_develop::lut`.

pub use craft_develop::lut::{Lut3d, get, is_lut_profile};

/// Bumped whenever a LUT is registered or forgotten, so a table built from one (Match Look's residual Look composed
/// with a LUT profile, fork) knows when it is stale.
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The registry's generation (see [`GENERATION`]).
pub fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

/// Make a LUT available to renders under profile id `id` (`lut:…`), [`craft_develop::lut::register`], and move the
/// generation on (fork).
pub fn register(id: &str, lut: Lut3d) {
    craft_develop::lut::register(id, lut);
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Forget a LUT profile, [`craft_develop::lut::unregister`], and move the generation on (fork).
pub fn unregister(id: &str) {
    craft_develop::lut::unregister(id);
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}
