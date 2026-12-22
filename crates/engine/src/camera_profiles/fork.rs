//! The fork's additions to `camera_profiles.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use lightcraft_pipeline::LocalUnavailable;

use super::{CameraProfile, MAX_FILE, dir, parse, write_profile};

impl CameraProfile {
    /// The profile under `name` in the Profile picker.
    pub fn named(mut self, name: &str) -> CameraProfile {
        let name = name.trim();
        self.name = (!name.is_empty()).then(|| name.chars().take(MAX_NAME).collect());
        self
    }
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// The folder tests read profiles from on this thread, instead of [`dir`]'s (so they never touch the user's own,
    /// and a test that chooses one never shows its folder to another test running at the same time).
    pub(super) static DIR_OVERRIDE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Makes [`dir`] return `dir` on this thread until the guard is dropped. Tests only: it exists in the engine's own
/// tests and in builds with the `test-hooks` feature (a dev-dependency of the crates whose tests choose a folder), never
/// in the app. Whatever reads the folder must run on the test's own thread.
#[cfg(any(test, feature = "test-hooks"))]
pub struct DirGuard(pub(super) ());

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for DirGuard {
    fn drop(&mut self) {
        DIR_OVERRIDE.with(|d| *d.borrow_mut() = None);
    }
}

/// See [`DirGuard`].
#[cfg(any(test, feature = "test-hooks"))]
pub fn use_dir_for_tests(dir: &Path) -> DirGuard {
    DIR_OVERRIDE.with(|d| *d.borrow_mut() = Some(dir.to_owned()));
    DirGuard(())
}

/// Most characters of a local profile's id (its file stem) and of its display name.
pub(super) const MAX_NAME: usize = 60;

/// Whether `id` can be the stem of a local profile file: not empty, short, no path separators or control characters
/// (it becomes `<dir>/<id>.json`, so a hostile id must never leave the folder).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= 2 * MAX_NAME
        && id == id.trim()
        && !id.starts_with('.')
        && !id.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
}

/// Write `profile` to `dir` under `name`: the file is `<name>.json` (path separators and other unsafe characters
/// become `_`) and the profile's `name` field is `name`, so it shows in the Profile picker as "name".
pub fn save_named(profile: &CameraProfile, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let stem: String = name.trim().chars().take(MAX_NAME).map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':') { '_' } else { c }).collect();
    let stem = stem.trim_start_matches('.').trim().to_owned();
    if !valid_id(&stem) {
        return Err(format!("{name:?} can't be a profile name"));
    }
    write_profile(&profile.clone().named(name), dir, &format!("{stem}.json"))
}

/// A profile file in [`dir`], read and checked: one choice in the Profile picker.
#[derive(Debug)]
pub struct LocalProfile {
    /// The file name without `.json`: what a photo stores to name it.
    pub id: String,
    /// What the picker calls it: the file's `name`, else [`Self::id`].
    pub name: String,
    /// The Exif model of the cameras it is for (empty for a file that could not be read).
    pub model: String,
    /// Changes with the file's content (the full 128-bit hash of the id and the bytes): part of the render keys of the
    /// photos on this profile.
    pub key: u128,
    /// The checked profile, or why the file is not usable.
    pub profile: Result<Arc<CameraProfile>, String>,
}

impl LocalProfile {
    pub fn valid(&self) -> bool {
        self.profile.is_ok()
    }

    /// Whether the profile is for camera `model` (Exif `Model`, trimmed).
    pub fn is_for(&self, model: &str) -> bool {
        self.valid() && self.model.trim() == model.trim()
    }

    /// Whether the profile is for a photo whose catalog camera is `camera`: the Exif make and model joined
    /// (`SONY ILCE-7M5`, `lightcraft_catalog::Meta::camera`), so the model is all of it or its last words.
    pub fn is_for_camera(&self, camera: &str) -> bool {
        let (camera, model) = (camera.trim(), self.model.trim());
        self.valid() && !model.is_empty() && (camera == model || camera.strip_suffix(model).is_some_and(|rest| rest.ends_with(' ')))
    }
}

/// Most profile files read from the folder (a hostile folder must not make every refresh read gigabytes).
pub(super) const MAX_LOCAL: usize = 256;

/// `(length, modified)` of a file as it was when it was read.
pub(super) type FileStamp = (u64, std::time::Duration);

/// A profile file as it was read, with the stamp it had.
pub(super) struct Cached {
    pub(super) stamp: FileStamp,
    pub(super) local: Arc<LocalProfile>,
}

pub(super) fn files() -> &'static Mutex<HashMap<PathBuf, Cached>> {
    static FILES: OnceLock<Mutex<HashMap<PathBuf, Cached>>> = OnceLock::new();
    FILES.get_or_init(Default::default)
}

/// A profile file. With `verify` the content is always read and hashed, so a replacement of the same length and
/// modification time (a copy that keeps its time, a coarse file system clock) is seen too; without it a file whose
/// length and time are unchanged is not read again (the listing the picker draws every frame). The file is read with no
/// lock held. A file that is gone leaves no entry behind.
pub(super) fn read_local(path: &Path, id: &str, verify: bool) -> Option<Arc<LocalProfile>> {
    let Some(meta) = std::fs::metadata(path).ok().filter(|m| m.is_file()) else {
        files().lock().unwrap_or_else(PoisonError::into_inner).remove(path);
        return None;
    };
    let modified = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
    let stamp = (meta.len(), modified);
    let cached = files().lock().unwrap_or_else(PoisonError::into_inner).get(path).filter(|c| c.local.id == id).map(|c| (c.stamp, c.local.clone()));
    if !verify
        && let Some((seen, hit)) = &cached
        && *seen == stamp
    {
        return Some(hit.clone());
    }
    let read = if stamp.0 > MAX_FILE {
        Err(format!("{}: {} bytes is too large for a camera profile", path.display(), stamp.0))
    } else {
        std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let key = match &read {
        Ok(bytes) => lightcraft_preview::Hasher128::new().str(id).update(bytes).finish().0,
        Err(_) => lightcraft_preview::Hasher128::new().str(id).str("unreadable").finish().0,
    };
    if let Some((_, hit)) = &cached
        && hit.key == key
    {
        // the same content under a new stamp: keep what was parsed
        if let Some(entry) = files().lock().unwrap_or_else(PoisonError::into_inner).get_mut(path) {
            entry.stamp = stamp;
        }
        return Some(hit.clone());
    }
    let profile = read.and_then(|bytes| parse(&bytes, &path.display().to_string()));
    if let Err(e) = &profile {
        eprintln!("lightcraft: ignoring camera profile {e}");
    }
    let (name, model) = match &profile {
        Ok(p) => (
            p.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map_or_else(|| id.to_owned(), |n| n.chars().take(MAX_NAME).collect()),
            p.model.trim().to_owned(),
        ),
        Err(_) => (id.to_owned(), String::new()),
    };
    let local = Arc::new(LocalProfile { id: id.to_owned(), name, model, key, profile: profile.map(Arc::new) });
    let mut cache = files().lock().unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= 4 * MAX_LOCAL {
        cache.clear();
    }
    cache.insert(path.to_owned(), Cached { stamp, local: local.clone() });
    Some(local)
}

/// Every `*.json` directly in [`dir`], valid or not, by display name: the user's local profiles. The id is the file
/// stem. Cheap to call often (a file is read again only when it changed).
pub fn local_profiles() -> Vec<Arc<LocalProfile>> {
    let Some(dir) = dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut stems: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()).filter(|s| valid_id(s)).map(|s| (s.to_owned(), p.clone())))
        .collect();
    stems.sort();
    stems.truncate(MAX_LOCAL);
    let mut out: Vec<Arc<LocalProfile>> = stems.iter().filter_map(|(id, path)| read_local(path, id, false)).collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    out
}

/// The local profiles that are for camera `model` and usable: the rows of its photos' Profile picker.
pub fn local_profiles_for(model: &str) -> Vec<Arc<LocalProfile>> {
    local_profiles().into_iter().filter(|p| p.is_for(model)).collect()
}

/// [`local_profiles_for`] by the catalog's camera string (`SONY ILCE-7M5`): what a photo's Profile picker lists.
pub fn local_profiles_for_camera(camera: &str) -> Vec<Arc<LocalProfile>> {
    local_profiles().into_iter().filter(|p| p.is_for_camera(camera)).collect()
}

/// The local profile file `<id>.json`, whether usable or not; `None` when there is no such file (or `id` is no file
/// stem: a stored id is hostile input and never leaves the folder).
pub fn local_profile(id: &str) -> Option<Arc<LocalProfile>> {
    if !valid_id(id) {
        return None;
    }
    let path = dir()?.join(format!("{id}.json"));
    read_local(&path, id, true)
}

/// What a photo's [`LoadOptions`](crate::media::LoadOptions) remembers of its local profile.
pub(super) struct Registered {
    pub(super) id: String,
    pub(super) local: Option<Arc<LocalProfile>>,
}

/// The profiles keys were made for: the decoder gets only the key and finds the profile here. A key stays as long as
/// the process runs, except that an id keeps its newest [`KEYS_PER_ID`] (a file edited that often while a render of an
/// older version is still in flight does not happen); a key that is gone is found again from the folder.
#[derive(Default)]
pub(super) struct Registry {
    pub(super) by_key: HashMap<u128, Arc<Registered>>,
    pub(super) by_id: HashMap<String, std::collections::VecDeque<u128>>,
}

/// Versions of one profile file the registry keeps.
pub(super) const KEYS_PER_ID: usize = 8;

/// Most keys the registry holds (a catalog full of junk ids must not grow it without end).
pub(super) const MAX_REGISTERED: usize = 100_000;

pub(super) fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

pub(super) fn register(key: u128, registered: Registered) {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if r.by_key.contains_key(&key) {
        return;
    }
    if r.by_key.len() >= MAX_REGISTERED {
        return;
    }
    let id = registered.id.clone();
    r.by_key.insert(key, Arc::new(registered));
    let keys = r.by_id.entry(id).or_default();
    keys.push_back(key);
    let old = if keys.len() > KEYS_PER_ID { keys.pop_front() } else { None };
    if let Some(old) = old {
        r.by_key.remove(&old);
    }
}

/// The key of local profile `id` as it is now: a hash of the id and the file's content (a missing file has a key of
/// its own), read from the file every time, so a replaced file is seen whatever its time says. It is part of the photo's
/// [`LoadOptions`](crate::media::LoadOptions), so a changed, replaced, removed or restored file decodes the photo again,
/// and of the render keys of the photos on the profile. The profile itself is found again from the key by
/// [`resolve_local`].
pub fn local_key(id: &str) -> u128 {
    let local = local_profile(id);
    let key = local.as_ref().map_or_else(|| lightcraft_preview::Hasher128::new().str(id).str("missing").finish().0, |l| l.key);
    register(key, Registered { id: id.to_owned(), local });
    key
}

/// The profile a photo's [`local_key`] stands for, for a photo of camera `model`; `Err(id, why)` when it cannot be
/// used (the id is for the note). A key the registry no longer holds is looked for among the folder's files; one that is
/// in neither counts as a missing file.
pub fn resolve_local(key: u128, model: &str) -> Result<(String, Arc<CameraProfile>), (String, LocalUnavailable)> {
    let held = registry().lock().unwrap_or_else(PoisonError::into_inner).by_key.get(&key).cloned();
    let registered = held.or_else(|| {
        let found = local_profiles().into_iter().find(|l| l.key == key)?;
        register(key, Registered { id: found.id.clone(), local: Some(found.clone()) });
        Some(Arc::new(Registered { id: found.id.clone(), local: Some(found) }))
    });
    let Some(registered) = registered else { return Err((String::new(), LocalUnavailable::Missing)) };
    let id = registered.id.clone();
    match registered.local.as_deref() {
        None => Err((id, LocalUnavailable::Missing)),
        Some(l) => match &l.profile {
            Err(_) => Err((id, LocalUnavailable::Invalid)),
            Ok(p) if l.is_for(model) => Ok((id, p.clone())),
            Ok(_) => Err((id, LocalUnavailable::OtherCamera)),
        },
    }
}

/// Forget every key (tests: what a registry that lost a key looks like).
#[cfg(test)]
pub(super) fn forget_registry() {
    *registry().lock().unwrap_or_else(PoisonError::into_inner) = Registry::default();
}
