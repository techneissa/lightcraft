//! The fork's modules of `render` (`fork/merging.md`).

#[path = "background.rs"]
mod background;
#[path = "prefetch.rs"]
pub(crate) mod prefetch;
#[path = "readback.rs"]
mod readback;
