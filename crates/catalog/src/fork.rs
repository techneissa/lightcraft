//! The fork's modules beside `lib.rs`'s official ones.

/// The fork's modules; their files stay beside the official ones.
#[path = "."]
pub mod modules {
    pub(crate) mod delta;
    pub(crate) mod delta_strokes;
    pub mod exif_override;
    pub mod fork_format;
    pub(crate) mod history_serde;
    pub(crate) mod journal_delta;
    pub mod lens_limits;
    pub mod quick_filter;
    #[cfg(test)]
    pub(crate) mod tests_delta_strokes;
    #[cfg(test)]
    pub(crate) mod tests_journal_delta;
    #[cfg(test)]
    pub(crate) mod tests_quick_filter;
}
