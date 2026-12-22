//! The fork's modules beside `camera_preview.rs`'s official ones.

/// The fork's modules; their files stay beside the official ones.
#[path = "."]
pub(super) mod modules {
    pub(crate) mod colour_transfer;
    pub(in crate::camera_preview) mod local;
    #[cfg(test)]
    pub(in crate::camera_preview) mod local_tests;
    pub(in crate::camera_preview) mod macos_base;
}
