//! The fork's additions to `lib.rs`.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::DevelopSettings;
use serde_json::Value;

use super::{Result, Session, cmd, denoise};

/// The fork's modules; their files stay beside the official ones.
#[path = "."]
pub mod modules {
    pub mod adaptive;
    pub mod animated_gif;
    pub mod book;
    pub mod cull_eyes;
    pub mod edit_copies;
    pub mod file_trash;
    pub mod find_removals;
    #[cfg(not(target_arch = "wasm32"))]
    pub mod glare_repair;
    pub(crate) mod gpu_run;
    pub mod hair_edges;
    pub mod idle;
    pub mod lama_fill;
    pub mod layers;
    pub mod learn;
    pub mod macos_colour_job;
    /// Fork (issue #329, `fork/mask-presets.md`): masks kept as presets.
    pub mod mask_presets;
    pub mod model_runtime;
    pub mod model_units;
    pub mod names;
    pub mod parse_ahead;
    pub mod people_parsing;
    pub mod portrait_presets;
    pub mod reflections;
    /// Fork (issue #288, `fork/relight.md`): each photo's Relight field.
    pub mod relight;
    /// Fork (issue #301, `fork/relight.md`): light presets placed round the subject.
    pub mod relight_presets;
    pub mod rename_job;
    pub mod retouch_background;
    pub mod retouch_input;
    pub mod select_people;
    #[cfg(not(target_arch = "wasm32"))]
    pub mod settings_folder;
    pub mod shared_models;
    pub mod sidecar_queue;
    pub mod spot_area;
    pub mod spot_source;
}

impl Session {
    /// A history step that answered the one-time local profile question was undone (`answered` false: the question is
    /// open again) or redone (`answered` true).
    pub(super) fn offer_answered(&mut self, id: Option<&str>, answered: bool) {
        let Some(id) = id else { return };
        self.local_profile_asked.retain(|x| x != id);
        if answered {
            self.local_profile_asked.push(id.to_owned());
        }
        if let Err(e) = self.save_prefs() {
            log::warn!("local camera profiles: {e}");
        }
    }

    /// The active photo and how many spots it has: what an undo or redo compares to know the selected spot's
    /// index may point at another spot now.
    pub(super) fn active_spots(&self) -> Option<(PhotoId, usize)> {
        let id = self.active()?;
        Some((id, self.develop_of(id).map_or(0, |d| d.spots.len())))
    }

    /// After an undo or redo: the selected spot is forgotten when the active photo's spots were added or removed
    /// (or another photo became active), since its index may name a different spot now.
    pub(super) fn reconcile_spot(&mut self, before: Option<(PhotoId, usize)>) {
        if self.active_spots() != before {
            self.active_spot = None;
        }
    }

    /// The crop of photo `x` (settings `d`) once Auto Sync carries a turn of the active photo's to it (`old` to `new`): its
    /// own, at the same angle, with its own ratio, orientation and lock. The active photo's rectangle has another shape on
    /// a photo of other proportions. A photo with no crop yet is locked to the ratio the crop tool shows for it: the one
    /// given with the command, else the one the active photo's first crop took in the drag that ends now (issue #568).
    pub(super) fn turned_crop(&self, x: PhotoId, d: &DevelopSettings, old: &DevelopSettings, new: &DevelopSettings) -> lightcraft_develop::Crop {
        let (w, h) = cmd::develop::crop_dims(self, x);
        let taken = || new.crop.aspect.filter(|_| old.crop == Default::default()).map(|(w, h)| cmd::develop::InitialRatio::Of(w, h));
        let mut own = DevelopSettings { crop: d.crop, ..Default::default() };
        cmd::develop::lock_untouched(&mut own, w, h, self.first_crop_ratio.or_else(taken));
        own.crop.geometry = own.crop.geometry.with_angle(new.crop.geometry.angle, w, h);
        own.crop
    }

    pub(super) fn lacks_denoiser_pin(&self, id: PhotoId, settings: &DevelopSettings) -> bool {
        settings.enhance.needs_denoise_model() && self.catalog.photo(id).is_some_and(|photo| denoise::eligible(photo))
    }

    /// The photos a Develop slider changes: the active photo, and with Auto Sync on every selected
    /// photo (the active one first).
    pub fn slider_targets(&self) -> Vec<PhotoId> {
        let Some(active) = self.active() else { return Vec::new() };
        if !self.auto_sync || self.selection.ids.len() < 2 || !self.selection.contains(active) {
            return vec![active];
        }
        std::iter::once(active).chain(self.selection.ids.iter().copied().filter(|x| *x != active)).collect()
    }
}

impl Session {
    /// After the outermost command `id`: a running AI selection stops when its photo or masks went, and the AI mask parts
    /// that came from another photo are found on this one.
    pub(super) fn masks_after_command(&mut self, id: &str, was_active: Option<PhotoId>, had_masks: bool, log_start: usize, r: &mut Result<Value>) {
        self.reconcile_segmenter();
        let clear_ai = self.active() != was_active
            || (had_masks
                && matches!(id, "edit.undo" | "edit.reset" | "mask.delete" | "mask.deleteAll" | "mask.component")
                && self.active().and_then(|p| self.develop_of(p)).is_some_and(|d| d.masks.is_empty()));
        if clear_ai {
            self.segmenter.cancel_all();
        }
        // AI mask parts that came from another photo, or wait on the photo just opened, are found on it
        // (fork, `fork/adaptive-masks.md`)
        let opened = self.active().filter(|_| self.active() != was_active);
        self.adaptive_after(log_start, opened);
        // pasted masks whose brush and gradient parts couldn't follow their AI part: the command says so (issue #355)
        if let Some(note) = self.adaptive_note()
            && let Ok(serde_json::Value::Object(o)) = r
        {
            o.insert("maskNote".into(), serde_json::Value::String(note));
        }
    }
}
