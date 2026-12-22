//! The fork's test modules (`fork/merging.md`).

#[path = "../../tests/fork/own_copies.rs"]
mod own_copies;

pub(crate) use own_copies::is_replaced;

mod crop_auto;
mod crop_steady;
