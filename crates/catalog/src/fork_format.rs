//! The fork's own catalog format name (fork note `fork/catalog-format.md`).
//!
//! Official builds and the fork both used to write `"format":"lightcraft-catalog"` with one version counter, so
//! the same number came to mean two formats: the fork's 12 was local camera profiles, the official 12 is shared
//! segmentation grids. From format [`VERSION`] 1 the fork writes snapshots under its own name, [`FORK_FORMAT`],
//! with its own counter:
//! - an official build refuses a fork snapshot untouched (it reads only `format` and `version`, and refuses a
//!   `format` it doesn't know before reading anything else);
//! - the fork never takes an official snapshot for one of its own.
//!
//! What this build reads ([`check`]):
//!
//! | Format | Version | Written by | Read as |
//! |---|---|---|---|
//! | `lightcraft-catalog-fork` | 1 ..= [`VERSION`] | the fork from 2026-11-09 | the fork's format of that number |
//! | `lightcraft-catalog` | 0 ..= 11 | official and fork builds alike (shared history) | older format, upgraded |
//! | `lightcraft-catalog` | 12 | official builds (shared grids) or fork builds (local camera profiles) | older format, upgraded |
//! | `lightcraft-catalog` | 13 | official builds (Lens Blur) or fork builds (local camera profiles) | older format, upgraded |
//! | `lightcraft-catalog` | 14 | official builds (bursts arranged by hand) or fork builds before the rename (edited camera values) | older format, upgraded |
//! | `lightcraft-catalog` | 15 ..= [`OFFICIAL_VERSION`] | official builds alone (per-photo denoiser, lens lookups, chosen lens profiles; from 18: source facts, measured lens shading, missing-metadata filters, the Import step, film fields, Custom Order, DNG origins) | older format, upgraded |
//! | `lightcraft-catalog` | above [`OFFICIAL_VERSION`] | a newer official build | refused, untouched |
//!
//! Why 12, 13 and 14 need no guess: a snapshot is read field by field, by name, and every field any of those
//! formats wrote is known to this build under the name it was written with. The two meanings of 12 use different
//! fields (`grids` and `SegMask.grid`; `profile.camera_colour = local | macos` and `profile.camera_profile`), and
//! so do the two meanings of 13 (the official `lens_blur` in develop settings and mask adjustments; the fork's
//! camera profiles) and of 14 (the official `Analysis.rank`; the fork's `Meta.exif`), so a file of either, or one
//! holding both, reads exactly. The official counter is at [`OFFICIAL_VERSION`] (27, official update of
//! 2026-12-22); no official build has written 28.
//!
//! **When the official format passes 27** (an official update changes its `VERSION` in `journal.rs`, which
//! clashes with the fork's line there): raise [`OFFICIAL_VERSION`] and the fork's [`VERSION`] (the fork now writes
//! the official fields too), and read the official fields. Every official number above [`LEGACY_FORK_MAX`] is the
//! official format alone; a number both wrote is read by content, refusing what is still unclear rather than
//! guessing — an official format read as the fork's would drop the official fields this build doesn't know.

use crate::CatalogError;

/// The format name this build writes.
pub const FORK_FORMAT: &str = "lightcraft-catalog-fork";
/// The official format name: read, never written.
pub const OFFICIAL_FORMAT: &str = "lightcraft-catalog";
/// The fork format this build writes (and the newest it reads). Bump it whenever an `Op` variant or a serialized
/// field is added, and add a row to `journal.rs` → *Format versions*.
pub const VERSION: u32 = 30;
/// The newest official format this build reads (official update of 2026-12-22: DNG origins).
pub const OFFICIAL_VERSION: u32 = 27;
/// The highest `lightcraft-catalog` version a fork build wrote, before the fork had its own name.
pub const LEGACY_FORK_MAX: u32 = 14;

/// How a snapshot header reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Header {
    /// This build's format: nothing to upgrade.
    Current,
    /// An older format this build reads and upgrades: `fork` is whether it is a fork format version.
    Older { fork: bool, version: u32 },
}

/// Checks a snapshot's `format` and `version` before anything else of it is read (see the module docs).
pub fn check(format: &str, version: u32) -> Result<Header, CatalogError> {
    match format {
        FORK_FORMAT if version == VERSION => Ok(Header::Current),
        FORK_FORMAT if version > VERSION => Err(newer(format!("catalog.snap is fork catalog format v{version}"))),
        FORK_FORMAT => Ok(Header::Older { fork: true, version }),
        OFFICIAL_FORMAT if version > OFFICIAL_VERSION.max(LEGACY_FORK_MAX) => Err(newer(format!("catalog.snap is catalog format v{version}"))),
        OFFICIAL_FORMAT => Ok(Header::Older { fork: false, version }),
        other => Err(CatalogError::Corrupt(format!("catalog.snap: not a LightCraft catalog (format {other:?})"))),
    }
}

/// The newest official format a library in format `header` holds and its readers replay, so the journal can tell what
/// they would drop (the official `*_FORMAT_VERSION` limits in `journal.rs`). A fork format counts as the official one
/// its builds read: fork 1 to 9 as 12, fork 10 (the official 13's Lens Blur) to 26 as 13, fork 27 (the official 14)
/// and 28 as 14, fork 29 (the official 15 to 17) as 17, this build's as [`OFFICIAL_VERSION`].
pub fn official_level(header: Header) -> u32 {
    match header {
        Header::Current => OFFICIAL_VERSION,
        Header::Older { fork: false, version } => version,
        Header::Older { fork: true, version } => match version {
            0..=9 => 12,
            10..=26 => 13,
            27 | 28 => 14,
            29 => 17,
            _ => OFFICIAL_VERSION,
        },
    }
}

/// The error for a library written by a newer LightCraft.
pub fn newer(what: String) -> CatalogError {
    CatalogError::Newer(format!(
        "{what}; this version reads fork catalog format v{VERSION} and catalog format v{} and older",
        OFFICIAL_VERSION.max(LEGACY_FORK_MAX)
    ))
}

/// The first fork format whose develop settings number the fork's own processes above the official ones (official
/// update of 2026-12-01, `fork/catalog-format.md`): before it the fork saved brush Flow per radius as process 9 and a
/// stroke's one soft edge as 10, which are V15 and V16 now (9 names no process, 10 is the official checked white
/// balance). The official update of 2026-12-12 took the same two changes as its own V15 and V16, so they keep their
/// numbers there.
pub const RENUMBERED_PROCESSES: u32 = 27;

/// In a fork library older than [`RENUMBERED_PROCESSES`] (`header`), the fork's processes 9 and 10 become 15 and 16
/// in every settings holder (develop settings, versions, history steps, import look), so photos edited on the fork
/// keep their look. Any other library is left as it is. Returns how many settings were renumbered.
pub(crate) fn renumber_processes(catalog: &mut crate::Catalog, header: Header) -> usize {
    use lightcraft_develop::ProcessVersion;
    let Header::Older { fork: true, version } = header else { return 0 };
    if version >= RENUMBERED_PROCESSES {
        return 0;
    }
    let renumbered = |p: ProcessVersion| match p.0 {
        9 => Some(ProcessVersion(15)),
        10 => Some(ProcessVersion(16)),
        _ => None,
    };
    let mut n = 0;
    for p in catalog.photos_mut() {
        if !p.settings_holders().any(|s| renumbered(s.process).is_some()) {
            continue;
        }
        for s in std::sync::Arc::make_mut(p).settings_holders_mut() {
            if let Some(to) = renumbered(s.process) {
                std::sync::Arc::make_mut(s).process = to;
                n += 1;
            }
        }
    }
    n
}

#[cfg(test)]
#[path = "tests_fork_format.rs"]
mod tests;
