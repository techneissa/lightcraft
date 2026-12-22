//! The fork's modules of `brush_live` (`fork/merging.md`).

#[path = "auto.rs"]
pub mod auto;
#[path = "composite.rs"]
pub mod composite;
#[path = "feather.rs"]
pub(super) mod feather;
#[path = "target.rs"]
pub mod target;
