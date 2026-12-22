//! The fork's additions to `previews.rs`.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::Ordering;

use super::STANDARD_EDGE;
#[cfg(not(target_arch = "wasm32"))]
use super::{Ages, DiscardRetention, PreviewBuild, SmartCounts, SmartJob};
use crate::Session;
#[cfg(not(target_arch = "wasm32"))]
use crate::activity::TaskGuard;

/// The loupe's canvas on this screen ([`Session::loupe_canvas`]), scaled up when its long side is below
/// [`STANDARD_EDGE`] (standard previews are never smaller); `(0, 0)` when not known.
pub(crate) fn loupe_box(s: &Session) -> (usize, usize) {
    let (w, h) = s.loupe_canvas;
    let long = w.max(h);
    if w == 0 || h == 0 || long > 8192 {
        return (0, 0);
    }
    let scale = (STANDARD_EDGE as f64 / long as f64).max(1.0);
    ((w as f64 * scale).round() as usize, (h as f64 * scale).round() as usize)
}

/// What a photo's smart preview should say about local camera profiles and macOS Colour, and how to load the original
/// for it: a photo on a usable local profile builds its proxy with that profile's colour, and one on macOS Colour with
/// the macOS base where this computer can make it (the proxy stands in for the original, so it must look like it);
/// every other photo keeps Camera Matching, whatever it is set to.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn smart_local(photo: &lightcraft_catalog::Photo) -> (Option<crate::media::LoadOptions>, crate::smart::LocalWant) {
    smart_colour(photo, crate::files::macos_lists(photo))
}

/// [`smart_local`], told whether this computer's raw decoder lists the photo's camera.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn smart_colour(photo: &lightcraft_catalog::Photo, macos_here: bool) -> (Option<crate::media::LoadOptions>, crate::smart::LocalWant) {
    use crate::smart::LocalWant;
    if photo.develop.profile.camera_colour == lightcraft_develop::CameraColour::Macos && photo.fitted_look() {
        return if macos_here { (Some(crate::media::LoadOptions::of(&photo.develop)), LocalWant::Macos) } else { (None, LocalWant::MacosElsewhere) };
    }
    let on_local = photo.develop.profile.camera_colour == lightcraft_develop::CameraColour::Local && photo.fitted_look();
    let id = photo.develop.profile.camera_profile.as_deref().filter(|_| on_local);
    match id.and_then(|id| crate::camera_profiles::local_profile(id).map(|l| (id, l))) {
        Some((id, l)) if l.is_for_camera(&photo.meta.camera) => {
            let options = crate::media::LoadOptions::of(&photo.develop);
            (Some(options), LocalWant::Is(crate::smart::local_stamp(id, options.profile_key.unwrap_or_default())))
        }
        _ if on_local => (None, LocalWant::Keep),
        _ => (None, LocalWant::No),
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl SmartJob {
    /// The job that builds (or, with no `source`, discards) `photo`'s proxy in `dir`, in the colour `local` says.
    pub(crate) fn new(
        s: &Session,
        dir: &std::path::Path,
        photo: &lightcraft_catalog::Photo,
        source: Option<crate::media::SourceRef>,
        local: crate::smart::LocalWant,
    ) -> SmartJob {
        SmartJob {
            refresh_only: false,
            id: photo.id,
            path: crate::smart::PreviewPath::new(dir, photo),
            source,
            ages: Ages::of(photo),
            local,
            availability: s.media.smart_availability.clone(),
        }
    }
}

/// `source` decoded with `options` when given (a smart preview of a photo on a local camera profile or macOS Colour,
/// [`smart_local`]).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn with_load_options(mut source: crate::media::SourceRef, options: Option<crate::media::LoadOptions>) -> crate::media::SourceRef {
    if let (Some(o), crate::media::SourceRef::File { options, .. }) = (options, &mut source) {
        *options = o;
    }
    source
}

/// Discard Smart Previews for one photo: remove the files of `path` that no photo kept (`retention`) still uses.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn discard_proxy(
    id: lightcraft_catalog::PhotoId,
    path: &crate::smart::PreviewPath,
    retention: &std::sync::Mutex<DiscardRetention>,
    state: Option<(&PreviewBuild, &TaskGuard)>,
    availability: &crate::smart::Availability,
    n: &mut SmartCounts,
) {
    let mut errors = Vec::new();
    for candidate in &path.candidates() {
        if path.belongs_to_other_interpretation(candidate) {
            continue;
        }
        let guard = retention.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.is_some_and(|(st, _)| st.cancel.load(Ordering::Relaxed)) {
            break;
        }
        if guard.counts.contains_key(candidate) {
            continue;
        }
        // Keep the retention guard through the unlink, including on cancellation.
        match std::fs::remove_file(candidate) {
            Ok(()) => {
                n.removed += 1;
                drop(guard);
                availability.invalidate(std::slice::from_ref(candidate));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("{}: {e}", candidate.display())),
        }
    }
    if !errors.is_empty() {
        n.fail(id, errors.join("\n"), state);
    }
}
