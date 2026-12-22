//! The fork's modules beside the official ones, and what it adds to [`crate::Sam3`].

#[cfg(not(target_arch = "wasm32"))]
#[path = "boxes.rs"]
pub mod boxes;
#[cfg(not(target_arch = "wasm32"))]
#[path = "coreml.rs"]
pub mod coreml;
#[cfg(not(target_arch = "wasm32"))]
#[path = "stored.rs"]
pub mod stored;
#[path = "whole.rs"]
pub mod whole;

#[cfg(not(target_arch = "wasm32"))]
mod sam3;
#[cfg(not(target_arch = "wasm32"))]
pub use sam3::{BoxPrompt, Runtime, WarmUp};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use sam3::{CoreMlFeatures, TEXT_CACHE};
