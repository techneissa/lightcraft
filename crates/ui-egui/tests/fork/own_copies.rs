//! Official's files the fork compiles its own copy of instead (`fork/own-copies.txt`): the tests that read the whole
//! source skip them, as no text in them is shown.

use std::path::{Path, PathBuf};

/// Whether `path` is one of official's files that the fork's own copy replaces.
pub fn is_replaced(path: &Path) -> bool {
    static REPLACED: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    let replaced = REPLACED.get_or_init(|| {
        let root = lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../..");
        let list = std::fs::read_to_string(root.join("fork/own-copies.txt")).expect("fork/own-copies.txt");
        let official = list.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.split_whitespace().next());
        official.map(|file| root.join(file).canonicalize().expect("a file of fork/own-copies.txt")).collect()
    });
    path.canonicalize().is_ok_and(|path| replaced.contains(&path))
}
