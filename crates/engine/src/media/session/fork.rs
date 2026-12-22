//! The fork's additions to `session.rs`.

use super::super::quick::content_key;
use super::super::render::RenderJob;
use super::super::source::{DecodedSource, SourceLevel, SourceRef};
use super::super::{Hash128, Hasher128, MediaKind, Photo, PhotoId, SourceInfo};
use super::{render_interpretation, salt_profile};

impl crate::Session {
    /// [`Self::thumb_job`] for a grid or filmstrip cell. A raw whose thumbnail is decoded from its file makes the
    /// photo's view preview from the same decode ([`RenderJob::view_after`]), when this view's previews are built in
    /// the background (Settings ▸ Performance): the preview build would decode the photo again for it, and the loupe
    /// once more when it got there first (issue #221: of 37 raws decoded for the grid, the build decoded 33 again).
    pub fn grid_thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        let mut job = self.thumb_job(id, long_edge)?;
        job.view_after = self.view_alongside(id, &job).map(Box::new);
        Some(job)
    }

    /// The view preview a preview build would make of photo `id` ([`crate::cmd::previews::jobs_for`]), to make from
    /// the decode of its grid thumbnail `thumb`: only for a raw (a JPEG decodes faster at a smaller size, a raw
    /// doesn't) whose thumbnail decodes its file at the preview level's size or less, without a denoised picture
    /// (which a thumbnail doesn't keep), in a library on disk whose background preparation builds this photo's
    /// previews.
    pub(super) fn view_alongside(&mut self, id: PhotoId, thumb: &RenderJob) -> Option<super::super::render::ViewAlongside> {
        let p = self.catalog.photo(id)?;
        if p.kind != MediaKind::Raw || !matches!(thumb.source, SourceRef::File { .. }) || self.media.denoise.spec(id).is_some() {
            return None;
        }
        let want = self.prep_settings().mode(crate::prep::Mode::of(self));
        let in_scope = match want.scope {
            crate::prep::Scope::All => true,
            crate::prep::Scope::Marked => crate::prep::marked(self, id),
            crate::prep::Scope::OnScreen => false,
        };
        if !want.previews || !in_scope || self.library.as_ref().is_none_or(|l| !l.on_disk) {
            return None;
        }
        // (the build's view: the standard edge, never past the photo's own size)
        let full = p.width.max(p.height) as usize;
        let edge = crate::cmd::previews::standard_edge(self).min(full.max(1)).max(1);
        let view = self.loupe_job(id, edge, edge, true)?;
        let decodes = matches!(view.source, SourceRef::File { .. }) && view.level == SourceLevel::Preview;
        let loupe = crate::cmd::previews::loupe_box(self);
        (decodes && view.view_cache.is_some()).then_some(super::super::render::ViewAlongside { job: view, loupe })
    }

    /// The key the loupe's view render of photo `id` is kept under for its settings now ([`Self::loupe_job`]): its
    /// file's content, settings, crop, process version and the camera, local, lens and denoise inputs. Stable across
    /// sessions; the loupe's finished full-size picture is kept on disk under it and its render's own key (#178).
    pub fn view_cache_key(&mut self, id: PhotoId, apply_crop: bool) -> Option<Hash128> {
        let p = self.catalog.photo(id)?;
        self.media.settings_hashes.get(id, &p.develop);
        Some(self.view_keys(p, apply_crop).0)
    }

    /// Something to show in the loupe right away for `id` (see [`QuickJob`]): its cached view
    /// render, else (with `camera_jpeg`) the embedded preview of an unedited raw, else a cached or
    /// fresh thumbnail.
    ///
    /// The loupe asks for the camera's JPEG only once the raw can't be rendered: its colours and
    /// lens correction are the camera's, so swapping it for the render a moment later made the
    /// photo change colour and shift on screen.
    /// The key [`Self::quick_view_job`] gives a stand-in for `id` as the photo looks now: a stand-in
    /// texture with another key is of an older look (settings or file), and a frontend that must
    /// never show one compares it to this.
    pub fn quick_view_key(&self, id: PhotoId, apply_crop: bool, camera_jpeg: bool) -> Option<u64> {
        let p = self.catalog.photo(id)?;
        // (the loupe's render job for this frame has just remembered the hash: a frame draws without hashing the settings)
        let hash = self.media.settings_hashes.peek(id, &p.develop).unwrap_or_else(|| p.develop.hash64() ^ crate::files::render_key(&p.develop));
        Some(Self::quick_key(p, hash, apply_crop, camera_jpeg, self.media.camera_profile_salt(p, &p.develop.profile.id)) ^ self.quick_salt(p))
    }

    /// The hash of photo `id`'s develop settings as they are now (the memo [`SettingsHashes`] keeps per photo: the
    /// settings are hashed once per edit, not once per frame). `None`: no such photo.
    pub fn settings_hash(&mut self, id: PhotoId) -> Option<u64> {
        let p = self.catalog.photo(id)?;
        Some(self.media.settings_hashes.get(id, &p.develop))
    }

    /// [`Self::settings_hash`] of what a view of photo `id` shows: without the crop, its crop is no part of it.
    pub fn view_settings_hash(&mut self, id: PhotoId, with_crop: bool) -> Option<u64> {
        if with_crop {
            return self.settings_hash(id);
        }
        let uncropped = self.media.uncropped.of(id, &self.catalog.photo(id)?.develop);
        uncropped.map(|(_, hash)| hash).or_else(|| self.settings_hash(id))
    }

    /// `profile_salt`: [`MediaCache::camera_profile_salt`] of the photo's profile (0 keeps every other photo's key).
    /// `settings_hash`: the hash of `p.develop` (see [`Self::view_key_with`]).
    pub(super) fn quick_key(p: &Photo, settings_hash: u64, apply_crop: bool, camera_jpeg: bool, profile_salt: u128) -> u64 {
        let mut h = Hasher128::new();
        // (the photo too: a virtual copy shares the file and, unedited, the settings)
        h.str(&content_key(p)).str("quick").u64(settings_hash).u64(apply_crop as u64).u64(camera_jpeg as u64).u64(p.id.0);
        salt_profile(&mut h, profile_salt);
        h.finish().0 as u64 ^ render_interpretation(p).rotate_left(43)
    }

    /// What the faces, the light fields and an offline Smart Preview's white balance add to [`Self::quick_key`].
    pub(super) fn quick_salt(&self, p: &Photo) -> u64 {
        self.retouch_salt(p, &p.develop).rotate_left(53) ^ self.relight_salt(p, &p.develop).rotate_left(59) ^ self.smart_wb_key(p).rotate_left(47)
    }

    /// [`Self::accept`] of a source decoded for photo `id` at `level`: kept when it still serves the photo. Whether it was.
    pub(in crate::media) fn accept_loaded(&mut self, id: PhotoId, level: SourceLevel, source_key: Option<Hash128>, src: &DecodedSource) -> bool {
        if !self.keep_loaded(id, level, source_key, src) {
            return false;
        }
        if let Some(info) = &src.info {
            self.learn_as_shot_wb(id, info);
        }
        true
    }

    /// The facts of photo `id`'s decoded source, when one is held (not the catalog's guess before a decode).
    pub(crate) fn decoded_source_info(&self, id: PhotoId) -> Option<SourceInfo> {
        let photo = self.catalog.photo(id);
        let profile = photo.and_then(|p| self.media.camera_profile_of(p)).map(|(tag, _)| tag);
        let lens = photo.and_then(|p| super::super::cache::chosen_lens(p));
        let header = SourceInfo { raw: false, ..SourceInfo::default() };
        Some(self.media.source_facts(id, header, profile.as_deref(), lens.as_deref())).filter(|i| i.raw)
    }
}
