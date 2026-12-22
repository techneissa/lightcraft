//! The fork's modules beside `media.rs`'s official ones.

/// The fork's modules; their files stay beside the official ones.
#[path = "."]
pub mod modules {
    pub mod dirty;
    pub(in crate::media) mod full_decode;
    pub(crate) mod shared_decode;
    pub(in crate::media) mod smart_editing;
}
