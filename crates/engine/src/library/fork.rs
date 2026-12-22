//! The fork's additions to `library.rs`.

use lightcraft_catalog::Store;
use serde::Deserialize;

use super::{Library, RETRY_BACKOFF, SettingsLoad};
use crate::{EngineError, Result, Session};

impl Library {
    /// A small file of the library's own beside `prefs.json`: `Ok(None)` if it is missing, an error if it cannot be read
    /// or is larger than `max` bytes (never read whole).
    pub(crate) fn read_file(&mut self, name: &str, max: usize) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read_capped(name, max)
    }

    /// Replace such a file (atomically).
    pub(crate) fn write_file(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.write_atomic(name, data)
    }
}

/// presets.json as it is read: every list holds its entries as they are written, and each is read alone, so one entry that
/// isn't what it should be (a name that is `null`, a number among the favourites) costs that entry and not the file: the
/// rest of the user's presets, favourites and profile lists are kept and nothing is set aside.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct PresetsRead {
    #[serde(deserialize_with = "entries")]
    pub(super) user: Vec<serde_json::Value>,
    #[serde(deserialize_with = "entries")]
    pub(super) favorites: Vec<serde_json::Value>,
    #[serde(deserialize_with = "entries")]
    pub(super) groups: Vec<serde_json::Value>,
    #[serde(deserialize_with = "entries")]
    pub(super) favorite_groups: Vec<serde_json::Value>,
    #[serde(deserialize_with = "entries")]
    pub(super) profile_favorites: Vec<serde_json::Value>,
    #[serde(deserialize_with = "entries")]
    pub(super) profile_recent: Vec<serde_json::Value>,
    #[serde(deserialize_with = "entries")]
    pub(super) relight_presets: Vec<serde_json::Value>,

    #[serde(deserialize_with = "entries")]
    pub(super) mask_presets: Vec<serde_json::Value>,
}

/// A list's entries; anything that isn't a list is an empty one.
pub(super) fn entries<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<serde_json::Value>, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::Array(a) => Ok(a),
        _ => Ok(Vec::new()),
    }
}

/// Mask presets from `presets.json` (fork, issue #329): read entry by entry, the bad ones kept in a copy of the file.
pub(super) fn read_mask_presets(
    list: Vec<serde_json::Value>,
    settings: &mut SettingsLoad,
    store: &mut dyn Store,
) -> Vec<lightcraft_develop::mask_presets::MaskPreset> {
    let (masks, bad_masks) = read_each::<lightcraft_develop::mask_presets::MaskPreset>(list);
    let (masks, bad_mask_names) = crate::mask_presets::read_user(masks);
    if bad_masks + bad_mask_names > 0 {
        settings.set_aside(
            store,
            "presets.json",
            &format!("{} mask preset(s) in it aren't valid or were left out or cut", bad_masks + bad_mask_names),
        );
    }
    masks
}

/// The entries of `list` that read as `T`, and how many didn't.
pub(super) fn read_each<T: serde::de::DeserializeOwned>(list: Vec<serde_json::Value>) -> (Vec<T>, usize) {
    let total = list.len();
    let ok: Vec<T> = list.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
    let skipped = total - ok.len();
    (ok, skipped)
}

/// The strings among `list`.
pub(super) fn strings(list: Vec<serde_json::Value>) -> Vec<String> {
    list.into_iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
}

impl Session {
    /// Presets that couldn't be written are this library's only copy of them (opening another clears the lists): try once
    /// more, and stay on this library when they still can't be written, so they are never lost silently.
    pub(super) fn presets_before_switch(&mut self) -> Result<()> {
        if self.library.as_ref().is_some_and(|l| l.presets_error.is_some()) {
            let _ = self.persist();
            if let Some(why) = self.library.as_ref().and_then(|l| l.presets_error.clone()) {
                return Err(EngineError::NotSaved(format!("the open library's presets aren't saved yet, so it stays open: {why}")));
            }
        }
        Ok(())
    }

    /// Let the open library's background snapshot land, and what its log's thread was handed reach the file
    /// ([`Self::open_stores`]). Fails, leaving it open, when its changes can't be written.
    pub(super) fn land_open_library(&mut self) -> Result<()> {
        let Some(old) = self.library.as_mut() else { return Ok(()) };
        if let Err(e) = old.journal.wait() {
            log::error!("library: {e}");
        }
        if let Err(e) = old.journal.flush() {
            old.log_held = old.journal.unwritten();
            // a snapshot that holds every op leaves nothing for the files to miss
            if old.journal.snapshot_seq() < old.journal.seq() {
                return Err(EngineError::NotSaved(format!("the open library's changes aren't on disk yet, so it stays open: {e}")));
            }
            log::error!("library: {e} (every change is in its snapshot)");
        }
        Ok(())
    }

    /// Turn Auto Sync on or off as the user's choice: it is kept in the library's preferences, so it
    /// survives a restart. A preferences file that can't be written is logged; the choice still
    /// holds for this session.
    pub fn set_auto_sync(&mut self, on: bool) {
        self.auto_sync = on;
        self.auto_sync_chosen = Some(on);
        if let Err(e) = self.save_prefs() {
            log::error!("library: auto sync: {e}");
        }
    }

    /// What Auto Sync is where the user has not chosen yet (the desktop app starts it on, so editing
    /// a selection edits every selected photo). A choice already saved for the open library stays.
    pub fn set_auto_sync_default(&mut self, on: bool) {
        self.auto_sync_default = on;
        if self.auto_sync_chosen.is_none() {
            self.auto_sync = on;
        }
    }

    /// Writes a settings file of the open library (a no-op for an in-memory session); a file that
    /// couldn't be read when the library opened is not overwritten (the Book module's books.json).
    pub(crate) fn write_library_file(&mut self, name: &'static str, bytes: &[u8]) -> Result<()> {
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        if lib.blocked.contains(&name) {
            return Err(EngineError::Other(format!(
                "{name} was left untouched when the library opened (see the warning shown then), so nothing is saved to it; move the file away and reopen the library to start again"
            )));
        }
        lib.files.write_atomic(name, bytes).map_err(|e| EngineError::Other(format!("{name}: {e}")))
    }

    /// A compaction asked for is a snapshot asked for now: an older snapshot that couldn't be rewritten yet (fork,
    /// `Journal::upgrade_pending`) is tried again at once, not after the back-off of a failed try.
    pub(super) fn retry_upgrade_now(&mut self) {
        if let Some(lib) = self.library.as_mut().filter(|l| l.journal.upgrade_pending()) {
            lib.retry_at = None;
        }
    }
}

impl Session {
    /// Writes the snapshot of a library whose upgrade is still pending, before anything is appended to its log.
    pub(super) fn rewrite_older_snapshot(&mut self) {
        let Some(lib) = self.library.as_mut() else { return };
        // (a snapshot of an older format that couldn't be rewritten when the library opened: the log takes nothing
        // under it, so try again now. The snapshot is of what is in memory, which includes the queued ops: they are
        // saved by it, as in `close_library`. Not mid-interaction: the catalog then holds a preview value.)
        if lib.journal.upgrade_pending() && self.interaction.is_none() && lib.retry_at.is_none_or(|t| web_time::Instant::now() >= t) {
            let unlogged = self.pending_log.len() as u64;
            match lib.journal.snapshot_with_unlogged(&self.catalog, unlogged) {
                Ok(()) => {
                    self.pending_log.clear();
                    lib.unsaved_error = None;
                    lib.retry_at = None;
                    lib.last_error = None;
                }
                Err(e) => {
                    log::warn!("library: can't rewrite the older snapshot yet: {e}");
                    lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
                }
            }
        }
    }
}
