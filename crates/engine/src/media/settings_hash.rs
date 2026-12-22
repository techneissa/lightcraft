use super::{Arc, DevelopSettings, HashMap, Hasher128, PhotoId, VecDeque, Weak};

pub(super) const SETTINGS_HASH_ENTRIES: usize = 1024;

#[derive(Default)]
pub(super) struct SettingsHashes {
    pub(super) entries: HashMap<PhotoId, (Weak<DevelopSettings>, u64)>,
    pub(super) order: VecDeque<PhotoId>,
    #[cfg(test)]
    pub(super) computations: usize,
}

impl SettingsHashes {
    /// The remembered hash of `settings` for photo `id`, when [`Self::get`] has already hashed these very settings
    /// (the same `Arc`); for a caller that only reads.
    pub(super) fn peek(&self, id: PhotoId, settings: &Arc<DevelopSettings>) -> Option<u64> {
        self.entries.get(&id).filter(|(old, _)| old.as_ptr() == Arc::as_ptr(settings)).map(|(_, hash)| *hash)
    }

    pub(super) fn get(&mut self, id: PhotoId, settings: &Arc<DevelopSettings>) -> u64 {
        if let Some((old, hash)) = self.entries.get(&id)
            && old.as_ptr() == Arc::as_ptr(settings)
        {
            return *hash;
        }
        let hash = settings.hash64() ^ crate::files::render_key(settings);
        #[cfg(test)]
        {
            self.computations += 1;
        }
        if !self.entries.contains_key(&id) {
            if self.entries.len() >= SETTINGS_HASH_ENTRIES
                && let Some(oldest) = self.order.pop_front()
            {
                self.entries.remove(&oldest);
            }
            self.order.push_back(id);
        }
        self.entries.insert(id, (Arc::downgrade(settings), hash));
        hash
    }
}

/// A photo's settings as a view without the crop (the Crop tool's) shows them, with their hash: the crop at its default
/// and no ratio lock, the flips kept. The view's key stays the same while the crop is dragged, so nothing renders again
/// for it. The photo last asked for is remembered: the loupe asks on every frame, and a copy or a hash of the settings
/// goes over every stroke of every mask.
#[derive(Default)]
pub(super) struct Uncropped(Option<UncroppedOf>);

struct UncroppedOf {
    photo: PhotoId,
    from: Weak<DevelopSettings>,
    shown: Arc<DevelopSettings>,
    hash: u64,
}

impl Uncropped {
    /// `None` when `settings` have no crop: they are what the view shows.
    pub(super) fn of(&mut self, id: PhotoId, settings: &Arc<DevelopSettings>) -> Option<(Arc<DevelopSettings>, u64)> {
        if let Some(held) = self.0.as_ref().filter(|h| h.photo == id && h.from.as_ptr() == Arc::as_ptr(settings)) {
            return Some((held.shown.clone(), held.hash));
        }
        let shown = uncropped(settings)?;
        if let Some(held) = self.0.as_mut().filter(|h| h.photo == id && *h.shown == shown) {
            // (only the crop changed: a step of its drag)
            held.from = Arc::downgrade(settings);
            return Some((held.shown.clone(), held.hash));
        }
        let hash = shown.hash64() ^ crate::files::render_key(&shown);
        let shown = Arc::new(shown);
        self.0 = Some(UncroppedOf { photo: id, from: Arc::downgrade(settings), shown: shown.clone(), hash });
        Some((shown, hash))
    }
}

/// `s` without its crop and ratio lock; `None` when it has neither, or when a spot has no stored source: the source is
/// then chosen in the cropped picture ([`lightcraft_pipeline::spots_scale::pick_key`]), and must be the same one here.
pub(super) fn uncropped(s: &DevelopSettings) -> Option<DevelopSettings> {
    if s.spots.iter().any(|sp| sp.source_offset.is_none() && lightcraft_pipeline::spots_scale::reads_source(sp)) {
        return None;
    }
    let crop = lightcraft_develop::Crop { flip_h: s.crop.flip_h, flip_v: s.crop.flip_v, ..Default::default() };
    (s.crop != crop).then(|| DevelopSettings { crop, ..s.clone() })
}

/// Add the rendering process `s` renders with in this build to persistent render key `h`, from
/// process V3 on: a process number from a newer LightCraft renders with an older build's latest
/// process, so the same settings (and settings hash) render differently in a build that knows that
/// process, and the keys must tell those renders apart. Builds before V3 (which have no process in
/// their keys) resolve every number above V2 to V2: naming V3 and later keeps this build's renders
/// of those numbers apart from theirs, and V1 and V2 keep the keys they always had, so their
/// cached renders stay valid (`docs/process-versions.md`).
pub(super) fn with_process<'a>(h: &'a mut Hasher128, s: &DevelopSettings) -> &'a mut Hasher128 {
    let v = s.process.process().version().0;
    if v >= lightcraft_develop::Process::V3.version().0 {
        h.u64(u64::from(v));
    }
    h
}
