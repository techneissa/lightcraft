use super::quick::QuickSource;
use super::source::{DecodedSource, SourceLevel, SourceRef, VIEW_REUSE_SLACK};
use super::{
    Arc, DevelopSettings, Hash128, Histogram, PhotoId, PreviewCache, Quality, RenderRequest, Rendered, Rgb32f, Rgba8, Source, SourceInfo, StageCache,
};

/// The view preview a grid thumbnail makes from its decode ([`RenderJob::view_after`]): the preview build's view job of
/// the photo, and the loupe's canvas the build judges it by (`cmd::previews::already_built`).
#[derive(Clone)]
pub struct ViewAlongside {
    pub job: RenderJob,
    pub loupe: (usize, usize),
}

/// A grid thumbnail's photo's view preview, from the decode the thumbnail was cut from ([`RenderJob::run_then`]).
pub struct ViewAfter(RenderJob);

impl ViewAfter {
    /// Render the view and keep it in its view cache, written to disk now as a preview build writes it (a deferred
    /// write is skipped when the writer falls behind, and the build would then decode the photo again). A panic is
    /// this preview's failure only: the build makes it later.
    pub fn run(self) {
        let mut view = self.0;
        let Some(((cache, key), generation)) = view.view_cache.take().map(|v| (v, view.cache_generation)) else { return };
        // (a view of this look at least as big is kept already, the loupe's own: not rendered, never replaced: #223)
        let (w, h) = (view.request.max_w, view.request.max_h);
        // (the render would be the kept one's size times this scale: no bigger, nothing to make)
        if cache.dims(key).is_some_and(|(kw, kh)| kw > 0 && kh > 0 && (w as f64 / kw as f64).min(h as f64 / kh as f64) <= 1.0) {
            return;
        }
        let rendered = crate::guard::catch("the view preview", || view.run_unguarded(false).rendered);
        if let Ok(Ok(rendered)) = rendered
            && !cache.put_at(generation, key, Arc::new(rendered.image))
        {
            log::debug!("grid thumbnail: its photo's view preview could not be kept");
        }
    }
}

/// Everything needed to render one photo, detached from the session.
#[derive(Clone)]
pub struct RenderJob {
    /// Assigned by a frontend to distinguish late completions, even for an identical render key.
    pub request_id: u64,
    pub cache_generation: u64,
    /// Content identity for validating a decoded source returned after a reload.
    pub source_key: Option<Hash128>,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub source: SourceRef,
    /// Where the photo's pixels come from (for executors that can't share `source`, e.g. a web
    /// worker).
    pub origin: Source,
    pub info: SourceInfo,
    pub settings: Arc<DevelopSettings>,
    pub request: RenderRequest,
    /// Identifies the result for caching: hash of settings + request.
    pub key: u64,
    /// Rendered-thumbnail cache and this job's key in it.
    pub cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// Intermediate results of this view's previous renders (set by the frontend for the loupe):
    /// slider drags then only redo the stages the changed setting feeds.
    pub stages: Option<Arc<StageCache>>,
    /// Borrow `stages` read-only without mutating or clearing them (`Slot::BrushFull` reading
    /// `Slot::Main`'s stages, issue #416).
    pub stages_readonly: bool,
    /// Keep a full-quality result here as the photo's view preview ([`crate::Session::loupe_job`]).
    pub view_cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// The original's keys in [`Self::cache`] and [`Self::view_cache`] ([`OriginalKeys`]).
    pub original_keys: OriginalKeys,
    /// Render for this monitor profile ([`Self::with_display`]).
    pub display: Option<Arc<crate::display::Display>>,
    /// Shown on screen at once and not kept: the result may stay on the GPU as a texture
    /// ([`Self::on_screen`]).
    pub on_screen: bool,
    /// Compose the render into a slideshow slide ([`Self::with_slide`]).
    pub slide: Option<Arc<crate::slide::SlideCompose>>,
    /// A face tile that can be cut from the raw's embedded preview, tried before `source`
    /// ([`crate::Session::face_job`]; `None` for every other job).
    pub preview_cut: Option<crate::face_tiles::PreviewCut>,
    /// Shrink a full-quality result to fit this size (physical pixels) with a Lanczos filter once
    /// it is rendered. The loupe renders a little larger than it is drawn (its edge is rounded up
    /// to a 64 px step) and the window would otherwise shrink the texture with 2-tap bilinear sampling, which blurs fine detail at
    /// small ratios and aliases it at large ones. The caches keep the full render.
    pub display_fit: Option<(usize, usize)>,
    /// Not a render of the photo: only the planes of masks this asks for ([`RenderResult::mask_planes`]), so a frontend can tint
    /// a mask over the photo it draws ([`Self::for_mask_planes`]).
    pub mask_ask: Option<lightcraft_pipeline::masks::PlanesAsk>,
    /// A grid thumbnail's photo's view preview, made after the thumbnail from the same decode and kept in the view
    /// cache, when the thumbnail is rendered from the file and that view isn't built yet (issue #221,
    /// [`crate::Session::grid_thumb_job`]). `None` for every other job.
    pub view_after: Option<Box<ViewAlongside>>,
    /// Set once nobody will show this render (the loupe has moved to another photo): the job stops at its next check,
    /// before the source is read and once it is decoded, with the error [`STOPPED`] ([`Self::with_stop`]).
    pub stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// AI Defringe's correction of the source picture ([`crate::aidefringe`]), when it is on and the photo has one
    /// (or, for an export, will make one).
    pub ai_defringe: Option<crate::aidefringe::ForRender>,
    /// A bounded diagnostic at a Tone Curve input, never a cached photo render.
    pub curve_input: Option<lightcraft_pipeline::curve_input::CurveInput>,
    /// Set for a grid thumbnail: when this says the job's original is online only ([`crate::cloud_files`]), only a
    /// picture already kept (the thumbnail cache) may answer the job and the original is never read, since reading it
    /// makes the cloud client download it ([`crate::Session::thumb_job`]). It is asked on the worker, and only
    /// when no picture is kept, so the grid's thread never looks at a file.
    pub cache_only: Option<CacheOnly>,
    /// Gates reuse of a cached view through the display fit: when set, a view that only covers
    /// [`Self::display_fit`] serves the job if its long edge also reaches this many pixels (within
    /// [`VIEW_REUSE_SLACK`]). It doesn't change [`Self::request`] or the size rendered
    /// ([`Self::with_source_edge`]).
    pub source_edge: Option<usize>,
}

/// The original's keys while this job's keys are salted for an offline Smart Preview; read first, never written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OriginalKeys {
    pub cache: Option<Hash128>,
    pub view: Option<Hash128>,
}

/// Keep `img` as the view of `key` (a job of `generation`), unless the cache holds one of this look at least as big
/// already: a smaller render that finishes later, such as a prefetch held at the memory gate behind the loupe's own,
/// would replace the bigger view, and the next visit would render the photo again (#223).
pub(crate) fn keep_view(cache: &Arc<PreviewCache>, generation: u64, key: Hash128, img: Arc<Rgba8>) {
    if cache.dims(key).is_some_and(|(w, h)| w >= img.width && h >= img.height) {
        return;
    }
    cache.put_deferred_at(generation, key, img);
}

/// The error of a render stopped because nobody would show it ([`RenderJob::stop`]).
pub const STOPPED: &str = "stopped: no longer shown";

/// The alpha of each visible mask that has components (its Amount applied), 8-bit, at the size of the render it came with
/// (the window's for a window render): what a mask overlay draws over the photo.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MaskPlanes {
    /// What the planes are made from ([`lightcraft_pipeline::masks::planes_signature`]): a frontend that holds them says so in
    /// its next ask and gets no planes while it is the same.
    pub signature: u64,
    /// The asker holds the planes of this signature: `planes` is empty.
    pub unchanged: bool,
    pub width: usize,
    pub height: usize,
    /// `(Mask::id, alpha)`, `width × height` values each, in the masks' order.
    pub planes: Vec<(u32, Vec<u8>)>,
}

impl MaskPlanes {
    /// The plane of mask `id`.
    pub fn plane(&self, id: u32) -> Option<&[u8]> {
        self.planes.iter().find(|(m, _)| *m == id).map(|(_, p)| p.as_slice())
    }

    /// The largest alpha of every mask at each pixel: all the masks at once (`Overlay::AllMasks`).
    pub fn union(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.width.saturating_mul(self.height)];
        for (_, p) in &self.planes {
            out.iter_mut().zip(p).for_each(|(u, a)| *u = (*u).max(*a));
        }
        out
    }

    /// Memory held (bytes).
    pub fn bytes(&self) -> usize {
        self.planes.iter().map(|(_, p)| p.len()).sum()
    }

    fn of(out: lightcraft_pipeline::masks::PlanesOut) -> MaskPlanes {
        let signature = out.signature;
        let Some(planes) = out.planes else { return MaskPlanes { signature, unchanged: true, ..MaskPlanes::default() } };
        PLANES_MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (width, height) = planes.first().map_or((0, 0), |(_, p)| (p.width, p.height));
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let planes = planes
            .into_iter()
            .filter(|(_, p)| (p.width, p.height) == (width, height))
            .map(|(id, p)| (id, p.data.into_iter().map(q).collect()))
            .collect();
        MaskPlanes { signature, unchanged: false, width, height, planes }
    }
}

static PLANES_MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times mask planes have been read out of a render (to be handed to a frontend) in this process: a test counts what
/// showing, hiding and dragging make. A render that finds the asker holds the planes makes none.
pub fn planes_made() -> u64 {
    PLANES_MADE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the file at a path is online only ([`crate::cloud_files::path_is_placeholder`]).
pub type OnlineOnlyCheck = fn(&std::path::Path) -> bool;

/// What a grid thumbnail job needs to leave an online-only original unread ([`RenderJob::cache_only`]).
#[derive(Clone, Copy)]
pub struct CacheOnly {
    /// Whether the original is online only.
    pub check: OnlineOnlyCheck,
    /// The job's key in the thumbnail cache at the largest size, which Build Previews keeps: shrunk, it answers a
    /// job for a smaller size whose own picture is not kept.
    pub larger: Option<Hash128>,
}

impl CacheOnly {
    /// The picture kept at the larger size, shrunk to `edge`.
    pub fn kept_larger(&self, cache: &PreviewCache, edge: usize) -> Option<Rgba8> {
        let img = cache.get(self.larger?)?;
        fit_cached(&img, edge, edge)
    }
}

/// Why a [`RenderJob::cache_only`] job without a kept picture has none.
pub const ONLINE_ONLY: &str = "the original is online only; it isn't downloaded for a thumbnail";

/// `img` shrunk to fit `max_w × max_h` with a Lanczos filter (see [`RenderJob::display_fit`]).
pub fn fit_for_display(img: &Rgba8, max_w: usize, max_h: usize) -> Rgba8 {
    lightcraft_raster::resample::fit_rgba8(img, max_w.max(1), max_h.max(1), lightcraft_raster::resample::Filter::Lanczos3)
}

/// A render left on the GPU for the window to draw ([`RenderResult::frame`]).
#[cfg(not(target_arch = "wasm32"))]
pub type ScreenFrame = lightcraft_gpu::DisplayFrame;
/// A render left on the GPU for the window to draw (never, in the browser build).
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Debug)]
pub struct ScreenFrame {
    pub width: usize,
    pub height: usize,
}

pub struct RenderResult {
    pub request_id: u64,
    pub source_key: Option<Hash128>,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub key: u64,
    pub rendered: Result<Rendered, String>,
    /// Set when this job's render was tried on the GPU and fell back to the CPU: why
    /// ([`lightcraft_gpu::Fallback::Failed`]). The result is the CPU render either way.
    pub gpu_fallback: Option<String>,
    /// A source that was loaded by this job (to be inserted into the cache).
    pub loaded: Option<DecodedSource>,
    /// Set for a [`QuickJob`]'s stand-in: where the image came from.
    pub quick: Option<QuickSource>,
    /// The display profile (id) the image is encoded for; `None`: sRGB (see
    /// [`crate::display::present`]).
    pub display: Option<u64>,
    /// The result as a texture on the window's GPU device ([`RenderJob::on_screen`]); `rendered`
    /// then holds its histogram and an empty image.
    pub frame: Option<ScreenFrame>,
    /// The masks' alphas, when the job asked for them ([`RenderJob::mask_planes`]).
    pub mask_planes: Option<Arc<MaskPlanes>>,
    /// Which picture of the view this image is, and what it changed from an earlier one (issue #111).
    pub changed: Option<crate::media::dirty::Changed>,
    /// A slide job's result: the size in pixels of the photo's render the slide was composed
    /// from, which sets where the slide's layout put the photo ([`RenderJob::with_slide`]).
    pub slide_photo: Option<[usize; 2]>,
}

impl RenderJob {
    /// Where the job's thumbnail may already be: under the original's key (see [`OriginalKeys`]), then its own.
    pub(crate) fn cache_reads(&self) -> impl Iterator<Item = (&Arc<PreviewCache>, Hash128)> + '_ {
        self.cache.iter().flat_map(move |(cache, own)| self.original_keys.cache.into_iter().chain([*own]).map(move |k| (cache, k)))
    }

    /// [`Self::cache_reads`] for the view preview.
    pub(crate) fn view_reads(&self) -> impl Iterator<Item = (&Arc<PreviewCache>, Hash128)> + '_ {
        self.view_cache.iter().flat_map(move |(cache, own)| self.original_keys.view.into_iter().chain([*own]).map(move |k| (cache, k)))
    }

    /// Sample the selected curve's input using this job's source. Frontends start with a
    /// thumbnail job to reuse the thumbnail-level source. No rendered thumbnail or view cache is read
    /// or written; changing this curve or a later one retains the same diagnostic key.
    pub fn with_curve_input(mut self, input: lightcraft_pipeline::curve_input::CurveInput) -> Self {
        let salt = |c: lightcraft_pipeline::curve_input::CurveInput| (c as u64 + 1).wrapping_mul(0xa24b_aed4_963e_e407);
        if let Some(previous) = self.curve_input {
            self.key ^= previous.settings_key(&self.settings) ^ salt(previous);
        } else {
            self.key ^= self.settings.hash64();
        }
        self.key ^= input.settings_key(&self.settings) ^ salt(input);
        self.curve_input = Some(input);
        self.cache = None;
        self.view_cache = None;
        self.preview_cut = None;
        self.slide = None;
        self.display_fit = None;
        self
    }

    /// Render at draft quality (interactive drags). Gets its own result key.
    /// Shrink the full-quality result to fit `w × h` pixels with a Lanczos filter (see
    /// [`Self::display_fit`]). Gets its own result key, so a change of drawn size renders again.
    pub fn with_display_fit(mut self, w: usize, h: usize) -> Self {
        self.display_fit = Some((w, h));
        self.key ^= ((w as u64) << 32 | h as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self
    }

    /// Don't let a cached view whose long edge is below `edge` pixels serve this job through the
    /// display fit (see [`Self::source_edge`]). The request and its size are left as they are.
    pub fn with_source_edge(mut self, edge: usize) -> Self {
        self.source_edge = Some(edge);
        self
    }

    pub fn draft(mut self) -> Self {
        if self.request.quality != Quality::Draft {
            self.request.quality = Quality::Draft;
            self.key ^= 0x9e37_79b9_7f4a_7c15;
        }
        self
    }

    /// Draw a diagnostic overlay over the result (e.g. Point Color's visualized range). Gets its
    /// own result key.
    pub fn with_overlay(mut self, overlay: lightcraft_pipeline::Overlay) -> Self {
        if self.request.overlay != overlay {
            self.key ^= self.request.overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
            self.request.overlay = overlay;
            self.key ^= overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        // a diagnostic view (visualized range / spots) must never become the photo's cached preview
        if overlay != lightcraft_pipeline::Overlay::None {
            self.view_cache = None;
        }
        self
    }

    /// Soft-proof the result (see [`lightcraft_pipeline::Proof`]). Gets its own result key and is
    /// never kept as the photo's cached preview.
    pub fn with_proof(mut self, proof: Option<lightcraft_pipeline::Proof>) -> Self {
        if self.request.proof != proof {
            let k = |p: Option<lightcraft_pipeline::Proof>| p.map_or(0, |p| p.key()).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
            self.key ^= k(self.request.proof) ^ k(proof);
            self.request.proof = proof;
        }
        if proof.is_some() {
            self.view_cache = None;
        }
        self
    }

    /// Render into `space` (8-bit). Gets its own result key (none changes for sRGB, and switching
    /// back restores it) and, in another space, is never kept as the photo's preview or thumbnail.
    pub fn with_space(mut self, space: lightcraft_pipeline::OutputSpace) -> Self {
        use lightcraft_pipeline::OutputSpace;
        if self.request.space != space {
            let k = |s: OutputSpace| if s == OutputSpace::Srgb { 0 } else { (s as u64 + 1).wrapping_mul(0xa076_1d64_78bd_642f) };
            self.key ^= k(self.request.space) ^ k(space);
            self.request.space = space;
        }
        if space != OutputSpace::Srgb {
            self.cache = None;
            self.view_cache = None;
        }
        self
    }

    /// The result is only drawn (an interactive draft of a view): when the GPU renderer runs on the
    /// window's device it may hand back a texture ([`RenderResult::frame`]) instead of reading the
    /// pixels back. Ignored where pixels are needed: thumbnails (cached), a full-quality render
    /// kept as the view preview, and a monitor profile (corrected on the CPU).
    pub fn on_screen(mut self) -> Self {
        self.on_screen = true;
        self
    }

    /// This job does not render the photo: it answers `ask` with the planes of the masks it names
    /// ([`RenderResult::mask_planes`]), from the alphas the photo's own render kept, without finishing the picture. The overlay
    /// that tints a mask is drawn by the frontend over the plain render from them: showing it, hiding it and changing its
    /// opacity, colour or view start no render of the photo. Gets its own result key.
    pub fn for_mask_planes(mut self, ask: lightcraft_pipeline::masks::PlanesAsk) -> Self {
        use lightcraft_pipeline::masks::MaskWant;
        let (kind, id) = match ask.want {
            MaskWant::All => (1u64, 0),
            MaskWant::One(id) => (2, u64::from(id)),
        };
        self.key ^= (0x4d41_534b_504c_4e53 ^ kind << 40 ^ id ^ ask.known.unwrap_or(0).rotate_left(23)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.mask_ask = Some(ask);
        self.cache = None;
        self.view_cache = None;
        self.display_fit = None;
        self.on_screen = false;
        self
    }

    /// Render with some colour grading wheels (shadows, midtones, highlights) switched off for
    /// viewing (the wheel eyes in the Edit panel). The photo's settings are untouched; the result
    /// gets its own key and is never cached as the photo's preview or thumbnail.
    pub fn with_hidden_grading(self, hidden: [bool; 3]) -> Self {
        if !hidden.iter().any(|h| *h) {
            return self;
        }
        let mut s = (*self.settings).clone();
        let g = &mut s.grading;
        for (off, wheel) in hidden.into_iter().zip([&mut g.shadows, &mut g.midtones, &mut g.highlights]) {
            if off {
                *wheel = lightcraft_develop::Wheel::default();
            }
        }
        let bits = hidden.iter().enumerate().fold(0u64, |b, (i, h)| b | ((*h as u64) << i));
        self.view_settings(s, bits)
    }

    /// Preview the global edits alone. The masks and their individual visibility stay on the
    /// photo, and exporting or building a thumbnail still uses those original settings.
    pub fn without_masks(self) -> Self {
        if self.settings.masks.is_empty() {
            return self;
        }
        let mut s = (*self.settings).clone();
        // Global Lens Blur uses the shape of its focus mask even when that mask's own
        // adjustments are hidden. Removing the shape would refocus the photo.
        s.masks.retain_mut(|mask| {
            mask.visible = false;
            Some(mask.id) == s.lens_blur.focus_mask
        });
        // The three lower bits identify the hidden grading wheels.
        self.view_settings(s, 1 << 3)
    }

    /// A temporary view needs a distinct result key and must never populate the photo's caches.
    fn view_settings(mut self, s: DevelopSettings, bits: u64) -> Self {
        self.key ^= s.hash64() ^ self.settings.hash64() ^ bits.wrapping_mul(0xd6e8_feb8_6659_fd93);
        self.settings = Arc::new(s);
        self.cache = None;
        self.view_cache = None;
        self.preview_cut = None;
        self
    }

    /// Stop at the next check once `stop` is set ([`Self::stop`]).
    pub fn with_stop(mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.stop = Some(stop);
        self
    }

    /// Whether the job was told to stop ([`Self::stop`]).
    fn stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Reuse `stages` across this view's renders.
    pub fn with_stages(mut self, stages: Arc<StageCache>) -> Self {
        self.stages = Some(stages);
        self.stages_readonly = false;
        self
    }

    /// Borrow `stages` read-only for this render without mutating or clearing them (`Slot::BrushFull`).
    pub fn with_readonly_stages(mut self, stages: Arc<StageCache>) -> Self {
        self.stages = Some(stages);
        self.stages_readonly = true;
        self
    }

    /// Render for a monitor profile: into the display's primaries (its gamut, not sRGB's), ready
    /// to show ([`RenderResult::display`]). The histogram and the cached view preview stay sRGB.
    /// Gets its own result key. Thumbnail jobs (rendered-thumbnail cache) are left as they are:
    /// [`crate::display::present`] converts their sRGB results.
    pub fn with_display(mut self, display: Option<Arc<crate::display::Display>>) -> Self {
        // (a slide is composed in sRGB, backdrop colours included; the frontend presents it)
        if self.cache.is_some() || self.slide.is_some() || self.request.depth != lightcraft_pipeline::OutputDepth::U8 {
            return self;
        }
        let k = |d: &Option<Arc<crate::display::Display>>| d.as_ref().map_or(0, |d| d.id()).wrapping_mul(0xd6e8_feb8_6659_fd93);
        self.key ^= k(&self.display) ^ k(&display);
        self.request.display = display.as_ref().map(|d| d.space);
        self.display = display;
        self
    }

    /// Render. A panic inside (a decoder or pipeline bug) is this job's failure: the view waiting
    /// for it is told, instead of waiting forever on a worker that died (the pool doesn't replace
    /// it, so a few such panics used to stop every render).
    pub fn run(self) -> RenderResult {
        let (r, after) = self.run_then();
        if let Some(view) = after {
            view.run();
        }
        r
    }

    /// A preview build treats a thumbnail cache write failure as a render error.
    pub(crate) fn run_for_preview_build(self) -> RenderResult {
        let failed = self.failed(String::new());
        crate::guard::catch("the render", || self.run_unguarded(true)).unwrap_or_else(|e| RenderResult { rendered: Err(e), ..failed })
    }

    /// [`Self::run`], handing back the view preview a grid thumbnail leaves for after it ([`Self::view_after`]) instead
    /// of making it first: a frontend shows the thumbnail, then runs [`ViewAfter::run`] on the same worker.
    pub fn run_then(self) -> (RenderResult, Option<ViewAfter>) {
        let failed = self.failed(String::new());
        crate::guard::catch("the render", || self.run_split()).unwrap_or_else(|e| (RenderResult { rendered: Err(e), ..failed }, None))
    }

    fn run_split(mut self) -> (RenderResult, Option<ViewAfter>) {
        match self.view_after.take() {
            Some(view) => self.run_with_view(*view),
            None => (self.run_unguarded(false), None),
        }
    }

    /// A result of this job without a picture: `e` says why.
    pub fn failed(&self, e: String) -> RenderResult {
        RenderResult {
            request_id: self.request_id,
            source_key: self.source_key,
            photo: self.photo,
            level: self.level,
            key: self.key,
            rendered: Err(e),
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            frame: None,
            mask_planes: None,
            changed: None,
            slide_photo: None,
        }
    }

    /// Compose the render into a slideshow slide (layout, options, backdrop): the result is the
    /// slide, not the photo. Gets its own result key; the photo's cached view preview stays the
    /// photo. The slide stays sRGB ([`Self::with_display`] leaves it alone).
    pub fn with_slide(mut self, slide: Arc<crate::slide::SlideCompose>) -> Self {
        let k = |s: &Option<Arc<crate::slide::SlideCompose>>| s.as_ref().map_or(0, |s| s.key()).wrapping_mul(0xa24b_aed4_963e_e407);
        self.key ^= k(&self.slide);
        self.key ^= k(&Some(slide.clone()));
        self.slide = Some(slide);
        self
    }

    /// [`Self::run_photo`], composed into its slide when this is a slide job (inside [`Self::run`]'s guard).
    fn run_unguarded(self, require_thumbnail: bool) -> RenderResult {
        let slide = self.slide.clone();
        let mut r = self.run_photo(require_thumbnail);
        if let (Some(slide), Ok(rendered)) = (slide, r.rendered.as_mut()) {
            r.slide_photo = Some([rendered.image.width, rendered.image.height]);
            rendered.image = slide.compose(&rendered.image);
            rendered.deep = None;
        }
        r
    }

    /// The view render kept for this job's photo and settings ([`Self::view_cache`]), fitted to the
    /// size asked for, when it is at least that big, or unchanged when it covers the job's display
    /// fit and reaches its [`Self::source_edge`] if one is set (else `None`: render). Only for what the cached
    /// view is: a full-quality, 8-bit, whole-frame SDR render (the cache holds sRGB; a display
    /// profile is applied to it like to any cached picture, [`crate::display::present`]).
    pub fn cached_view(&self) -> Option<Rgba8> {
        if self.request.quality != Quality::Full
            || self.request.depth != lightcraft_pipeline::OutputDepth::U8
            || self.request.window.is_some()
            || self.settings.hdr.enabled
            || self.slide.is_some()
        {
            return None;
        }
        self.view_reads().find_map(|(cache, key)| {
            let img = cache.get_at(self.cache_generation, key)?;
            fit_cached(&img, self.request.max_w, self.request.max_h).or_else(|| {
                // the loupe at rest asks for at least the preview level and shows the render shrunk to
                // the drawn size (the display fit): a cached view that covers the drawn size is enough,
                // unless a source edge was asked for explicitly: then the view must reach that edge
                let (fw, fh) = self.display_fit?;
                let (w, h) = (img.width, img.height);
                let s = (fw as f64 / w.max(1) as f64).min(fh as f64 / h.max(1) as f64);
                let edge_met = self.source_edge.is_none_or(|edge| edge as f64 / w.max(h).max(1) as f64 <= 1.0 + VIEW_REUSE_SLACK);
                (w > 0 && h > 0 && fw > 0 && fh > 0 && s <= 1.0 + VIEW_REUSE_SLACK && edge_met).then(|| Arc::unwrap_or_clone(img))
            })
        })
    }

    /// This grid thumbnail and `view`, its photo's view preview, from one decode (issue #221). A raw costs about the
    /// same to decode at any size below its full one (the Mac's decoder 361 ms at 512 px, 345 ms at 2560 on the same 36
    /// raws), so the thumbnail is cut from the view's source, as a preview build cuts it, and the view is rendered from
    /// it and kept where the build and the loupe look for it: neither decodes the photo again. The thumbnail is
    /// rendered first and handed back; the view is what is left for after it, only when the thumbnail had to be
    /// rendered, the view isn't built and the GPU is ready (a render that would wait for the device is left to the
    /// build). Otherwise, or when the view's source can't be read, the thumbnail renders as any other.
    fn run_with_view(self, along: ViewAlongside) -> (RenderResult, Option<ViewAfter>) {
        let ViewAlongside { job: mut view, loupe } = along;
        // (an online-only original isn't read for a thumbnail, so not for its view either: `cache_only`)
        let online_only = matches!((self.cache_only, &self.origin), (Some(only), Source::File { path }) if (only.check)(std::path::Path::new(path)));
        let thumbnail_kept = self.cache.as_ref().is_some_and(|(cache, key)| cache.dims(*key).is_some());
        if online_only || thumbnail_kept || !lightcraft_gpu::ready() || crate::cmd::previews::already_built(std::slice::from_ref(&view), loupe) {
            return (self.run_unguarded(false), None);
        }
        let Ok(source) = view.source.load_source() else { return (self.run_unguarded(false), None) };
        let max_edge = self.level.max_edge();
        let thumbnail = RenderJob { source: SourceRef::Fit { from: Box::new(source.clone()), max_edge }, ..self };
        let r = thumbnail.run_unguarded(false);
        view.source = SourceRef::Loaded(Box::new(source));
        (r, Some(ViewAfter(view)))
    }

    /// The picture a cache already holds of this job: the loupe's view render, else the job's own. `require_thumbnail`:
    /// one kept only in memory is written to disk again, and a failure to is the job's.
    fn run_cached(&self, require_thumbnail: bool) -> Option<RenderResult> {
        // the loupe: a cached view render of these settings at least this big is the render (built
        // previews and the photos prepared ahead are used, not rendered again; PERF-PREVIEW-REUSE)
        if let Some(mut image) = self.cached_view() {
            // as for a render: the histogram of the full picture, then the display fit
            let histogram = Histogram::of_srgb8(&image);
            if let Some((fw, fh)) = self.display_fit
                && (image.width > fw.max(1) || image.height > fh.max(1))
            {
                image = fit_for_display(&image, fw, fh);
            }
            return Some(RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Ok(Rendered { image, histogram, deep: None }),
                gpu_fallback: None,
                loaded: None,
                quick: Some(QuickSource::Cached),
                display: None,
                frame: None,
                mask_planes: None,
                changed: None,
                slide_photo: None,
            });
        }
        let kept = self.cache_reads().find_map(|(cache, key)| {
            let img = cache.get_at(self.cache_generation, key)?;
            let saved = if require_thumbnail && cache.stored_dims(key).is_none() {
                // A failed disk write leaves a memory copy. Retry only under the job's writable key.
                if self.original_keys.cache == Some(key) {
                    return None;
                }
                keep_thumbnail(cache, self.cache_generation, key, img.clone(), true)
            } else {
                Ok(())
            };
            Some((img, saved))
        });
        if let Some((img, saved)) = kept {
            let image = Arc::unwrap_or_clone(img);
            let histogram = Histogram::of_srgb8(&image);
            return Some(RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: saved.map(|()| Rendered { image, histogram, deep: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                mask_planes: None,
                changed: None,
                slide_photo: None,
            });
        }
        None
    }

    /// The corrected pictures are made per render and only weakly memoised, so the view's stage cache keeps them (else
    /// every render re-corrects and misses the stages); a render without one lets the kept ones go. `corrected` is
    /// `plain` with its reflection correction, `defringed` that with AI Defringe's.
    fn keep_corrections(
        &self,
        plain: &Arc<lightcraft_raster::Rgb32f>,
        corrected: &Arc<lightcraft_raster::Rgb32f>,
        defringed: Option<&Arc<lightcraft_raster::Rgb32f>>,
    ) {
        let Some(st) = self.stages.as_ref().filter(|_| !self.stages_readonly) else { return };
        // (a correction that changed no pixel hands back the source itself: not kept, it is the media cache's)
        let reflection = (!Arc::ptr_eq(corrected, plain)).then(|| corrected.clone());
        let fringe = defringed.filter(|d| !Arc::ptr_eq(d, corrected)).cloned();
        st.keep_sources(reflection.into_iter().chain(fringe).collect());
    }

    /// The photo's render (without slide composition).
    fn run_photo(self, require_thumbnail: bool) -> RenderResult {
        if let Some(kept) = self.run_cached(require_thumbnail) {
            return kept;
        }
        let generation = self.cache_generation;
        let keep_thumbnail = |cache: &PreviewCache, key, image| keep_thumbnail(cache, generation, key, image, require_thumbnail);
        let t_job = crate::media::dirty::clock();
        if let (Some(only), lightcraft_catalog::Source::File { path }) = (self.cache_only, &self.origin)
            && (only.check)(std::path::Path::new(path))
        {
            if let Some((cache, _)) = &self.cache
                && let Some(image) = only.kept_larger(cache, self.request.max_w.max(self.request.max_h))
            {
                let histogram = Histogram::of_srgb8(&image);
                return RenderResult { rendered: Ok(Rendered { image, histogram, deep: None }), ..self.failed(String::new()) };
            }
            return self.failed(ONLINE_ONLY.to_string());
        }
        // a face tile of an unedited raw: cut from the camera's embedded preview when it is big enough
        // (the sensor data is never read for it), else rendered from `source` below
        if let Some(image) = self.preview_cut.as_ref().and_then(|c| c.cut()) {
            let saved = self.cache.as_ref().map_or(Ok(()), |(cache, key)| keep_thumbnail(cache, *key, Arc::new(image.clone())));
            let histogram = Histogram::of_srgb8(&image);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: saved.map(|()| Rendered { image, histogram, deep: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                mask_planes: None,
                changed: None,
                slide_photo: None,
            };
        }
        let was_loaded = matches!(self.source, SourceRef::Loaded(_));
        // nobody will show it any more: neither read nor developed (a running job can't be taken off its worker)
        if self.stopped() {
            return self.failed(STOPPED.to_string());
        }
        // The app is closing (issue #620): nobody is left to show this, and quitting waits for the
        // jobs that are running. Without this, one that lost the GPU mid-way would render on the CPU.
        let closing = || lightcraft_gpu::shutting_down().then(|| "LightCraft is closing".to_string());
        let source = match closing() {
            Some(e) => Err(e),
            None => self.source.load_source().and_then(|s| closing().map_or(Ok(s), Err)),
        };
        // (stepped past while it was decoded: the develop, as long again, is not made)
        if source.is_ok() && self.stopped() {
            return self.failed(STOPPED.to_string());
        }
        // Fork feature (fork/reflection-removal.md): validate and load the reflection correction before entering the
        // pipeline; errors stay visible, exports included, instead of silently producing an uncorrected picture.
        let source = source.and_then(|source| {
            let plain = source.image_for(self.settings.denoise_amount());
            let corrected =
                crate::reflections::apply(&plain, &self.settings.reflection, self.source_key, source.info_or(self.info.clone()).mattes.as_deref())?;
            Ok((source, plain, corrected))
        });
        match source {
            Ok((source, plain, corrected)) => {
                // the plain picture, or (Denoise amount above 0 and a denoised picture cached) the mix the amount asks for
                let src = &corrected;
                // …with AI Defringe's correction
                let defringed = match self.ai_defringe.as_ref().map(|a| a.apply(src)).transpose() {
                    Ok(img) => img,
                    Err(e) => return self.failed(e),
                };
                self.keep_corrections(&plain, src, defringed.as_ref());
                let src = defringed.as_ref().unwrap_or(src);
                let info = source.info_or(self.info);
                if let Some(input) = self.curve_input {
                    // (an over-budget brush mask fails here, as below, rather than sampling a mask missing its later strokes)
                    let rendered = lightcraft_pipeline::curve_input::render(src, &info, &self.settings, &self.request, self.stages.as_deref(), input);
                    return RenderResult {
                        request_id: self.request_id,
                        source_key: self.source_key,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered,
                        gpu_fallback: None,
                        loaded: (!was_loaded).then_some(source),
                        quick: None,
                        display: self.display.as_ref().map(|d| d.id()),
                        frame: None,
                        mask_planes: None,
                        changed: None,
                        slide_photo: None,
                    };
                }
                // Views and exports use the GPU when there is one (waiting for the device if it is
                // still being created). Thumbnails (grid, filmstrip, preset and profile previews)
                // use it once it is ready - ~20-30 % faster than the CPU at 256 px with six jobs
                // side by side (`crates/gpu/tests/it/thumbs_bench.rs`), and the cores stay free for
                // decoding - but never wait for it: at startup they render on the CPU.
                let gpu = self.cache.is_none() || lightcraft_gpu::ready();
                // a clipping preview tests sRGB values, like the histogram: rendered in sRGB, then
                // converted for the display below
                let clip_view = self.request.overlay.is_clipping();
                let request = if clip_view { RenderRequest { display: None, ..self.request } } else { self.request };
                if let Err(e) = lightcraft_pipeline::check_brush_budget(src, &info, &self.settings, &request) {
                    return RenderResult {
                        request_id: self.request_id,
                        source_key: self.source_key,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered: Err(e),
                        gpu_fallback: None,
                        loaded: (!was_loaded).then_some(source),
                        quick: None,
                        display: None,
                        frame: None,
                        mask_planes: None,
                        changed: None,
                        slide_photo: None,
                    };
                }
                // a job for the masks' planes: the photo is not rendered (the stage caches hold the alphas of the render that went before)
                if let Some(ask) = &self.mask_ask {
                    let planes = masks_of(src, &info, &self.settings, &request, self.stages.as_deref(), gpu, ask);
                    let none = lightcraft_raster::Rgba8 { width: 0, height: 0, data: Vec::new() };
                    return RenderResult {
                        request_id: self.request_id,
                        source_key: self.source_key,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered: Ok(Rendered { histogram: Histogram::of_srgb8(&none), image: none, deep: None }),
                        gpu_fallback: None,
                        loaded: (!was_loaded).then_some(source),
                        quick: None,
                        display: None,
                        frame: None,
                        mask_planes: Some(planes),
                        changed: None,
                        slide_photo: None,
                    };
                }
                let display_needs_cpu = self.display.as_ref().is_some_and(|d| d.profile.is_cms());
                let pixels_needed = self.cache.is_some() || display_needs_cpu || (self.view_cache.is_some() && self.request.quality == Quality::Full);
                crate::media::dirty::Patch::clear();
                let on_screen_fit = self.display_fit.filter(|_| self.request.quality == Quality::Full);
                let on_screen_curves = self.display.as_ref().and_then(|d| d.profile.curves());
                let frame = (self.on_screen && !pixels_needed && gpu && !self.stages_readonly)
                    .then(|| develop_on_screen(src, &info, &self.settings, &request, self.stages.as_deref(), on_screen_fit, on_screen_curves));
                let mut fitted: Option<Rgba8> = None;
                let (mut rendered, gpu_fallback) = match frame {
                    Some(OnScreen::Frame(frame, histogram)) => {
                        return RenderResult {
                            request_id: self.request_id,
                            source_key: self.source_key,
                            photo: self.photo,
                            level: self.level,
                            key: self.key,
                            rendered: Ok(Rendered {
                                image: lightcraft_raster::Rgba8 { width: 0, height: 0, data: Vec::new() },
                                histogram,
                                deep: None,
                            }),
                            gpu_fallback: None,
                            loaded: (!was_loaded).then_some(source),
                            quick: None,
                            display: self.display.as_ref().map(|d| d.id()),
                            frame: Some(frame),
                            mask_planes: None,
                            changed: None,
                            slide_photo: None,
                        };
                    }
                    Some(OnScreen::Pixels(r)) => (r, None),
                    None => {
                        // the display fit is made on the device before the readback; a picture converted for a monitor after it
                        // has its fit converted the same way (below). (It used to fit on the CPU then, about 70 ms at rest for a
                        // 45 MP photo on a Mac, which shows every photo through the screen's profile: issue #175.)
                        let fit = self.display_fit.filter(|_| self.request.quality == Quality::Full);
                        let t = crate::media::dirty::clock();
                        let (r, fallback, f) =
                            develop_reporting_for_job(src, &info, &self.settings, &request, (self.stages.as_deref(), self.stages_readonly), gpu, fit);
                        if lightcraft_pipeline::profiling() {
                            use crate::media::dirty::{clock, ms};
                            eprintln!("  job: before develop {:.1} ms, develop {:.1} ms", ms(t_job, t), ms(t, clock()));
                        }
                        fitted = f;
                        (r, fallback)
                    }
                };
                // what the render changed since the view's last one, and what the last job kept of that (issue #111)
                let plain = self.request.overlay == lightcraft_pipeline::Overlay::None
                    && self.request.quality == Quality::Full
                    && rendered.deep.is_none()
                    && !self.stages_readonly;
                let converts = self.display.as_ref().filter(|_| self.request.display.is_some()).map(|d| d.id());
                let patch = plain.then(|| crate::media::dirty::Patch::after_render(self.stages.as_deref(), &rendered.image, converts));
                // for a display profile: the image goes to the display's values, the histogram
                // and the cached view preview stay sRGB
                let t_display = crate::media::dirty::clock();
                let mut srgb = None;
                let display = match (&self.display, self.request.display) {
                    // a diagnostic view: the histogram stays the photo's (taken before the overlay
                    // was drawn), and nothing goes to the view cache
                    (Some(d), Some(_)) if self.request.overlay != lightcraft_pipeline::Overlay::None => {
                        let convert = |img: &mut Rgba8| {
                            let converted = if clip_view { d.profile.from_srgb(img) } else { d.profile.correct(img) };
                            if let Err(e) = converted {
                                log::warn!("display profile: {e}");
                            }
                        };
                        convert(&mut rendered.image);
                        if let Some(f) = fitted.as_mut() {
                            convert(f);
                        }
                        Some(d.id())
                    }
                    (Some(d), Some(_)) => {
                        // (the device's fit of the render, converted as the render is: the fit of the converted render within
                        // a level of rounding)
                        if let Some(f) = fitted.as_mut()
                            && let Err(e) = d.profile.correct(f)
                        {
                            log::warn!("display profile: {e}");
                            fitted = None;
                        }
                        let keep = self.view_cache.is_some() && self.request.quality == Quality::Full;
                        // (only the rectangles the render changed, when the last job's images are kept)
                        let patched = patch.as_ref().and_then(|p| p.convert(&mut rendered.image, d, keep));
                        let (s, h) = patched.unwrap_or_else(|| crate::display::finish_render(&mut rendered.image, d, keep));
                        // (an HDR edit's HDR histogram stays)
                        if let Some(h) = h.filter(|_| rendered.histogram.hdr.is_none()) {
                            rendered.histogram = h;
                        }
                        srgb = s;
                        Some(d.id())
                    }
                    _ => None,
                };
                let t_caches = crate::media::dirty::clock();
                // A product can disappear after this job gets its key. Show the plain fallback, but
                // keep it out of the slots reserved for the denoised render.
                let missing_denoise = self.settings.denoise_amount() > 0.0
                    && source.denoised.is_none()
                    && matches!(&self.source, SourceRef::File { denoise: Some(_), .. });
                // A Smart Preview used after a failed original read can use different
                // color facts. The job's keys were reserved for the original.
                let proxy_fallback = source.from_proxy && matches!(self.source, SourceRef::File { .. });
                let can_keep = !missing_denoise && !proxy_fallback;
                let saved = if let Some((cache, key)) = &self.cache
                    && can_keep
                {
                    keep_thumbnail(cache, *key, Arc::new(rendered.image.clone()))
                } else {
                    Ok(())
                };
                let srgb = srgb.map(Arc::new);
                if let Some((cache, key)) = &self.view_cache
                    && can_keep
                    && self.request.quality == Quality::Full
                    && (display.is_none() || srgb.is_some())
                {
                    keep_view(cache, self.cache_generation, *key, srgb.clone().unwrap_or_else(|| Arc::new(rendered.image.clone())));
                }
                let t_fit = crate::media::dirty::clock();
                // the display fit, after the caches have the full render
                let mut fit_made: Option<(Arc<Rgba8>, Option<Vec<crate::media::dirty::Rect>>, bool)> = None;
                if let Some((fw, fh)) = self.display_fit
                    && self.request.quality == Quality::Full
                {
                    let (w, h) = (rendered.image.width, rendered.image.height);
                    if w > fw.max(1) || h > fh.max(1) {
                        let size = lightcraft_raster::resample::fit_size(w, h, fw.max(1), fh.max(1));
                        let p = patch.as_ref();
                        let (img, rects, device) = match fitted.take() {
                            Some(f) if (f.width, f.height) == size => {
                                (f, p.and_then(|p| p.rects()).map(|r| crate::media::dirty::fitted_rects((w, h), size, r)), true)
                            }
                            _ => match p.and_then(|p| p.fit(&rendered.image, (fw, fh))) {
                                Some((f, rects)) => (f, Some(rects), false),
                                None => (fit_for_display(&rendered.image, fw, fh), None, false),
                            },
                        };
                        let full = std::mem::replace(&mut rendered.image, img);
                        fit_made = Some((Arc::new(full), rects, device));
                    }
                }
                let changed = patch.and_then(|p| {
                    let rects = match &fit_made {
                        Some((_, rects, _)) => rects.clone(),
                        None => p.rects().map(<[_]>::to_vec),
                    };
                    let size = fit_made.as_ref().map_or((rendered.image.width, rendered.image.height), |(f, ..)| (f.width, f.height));
                    let fitted = fit_made.as_ref().map(|(.., device)| *device);
                    // (a copy of the picture only where the next job starts from it: a job that keeps what it made, the
                    // picture converted for a display, a fit made on the host)
                    let converts_here = converts.is_some();
                    let made = p.keeps(self.stages.as_deref()).then(|| match fit_made {
                        Some((full, _, device)) => crate::media::dirty::Made {
                            srgb,
                            converted: converts_here.then_some(full),
                            fit: (!device).then(|| Arc::new(rendered.image.clone())),
                        },
                        None => crate::media::dirty::Made { srgb, converted: converts_here.then(|| Arc::new(rendered.image.clone())), fit: None },
                    });
                    p.finish(self.stages.as_deref(), (converts, size, fitted), made, rects)
                });
                if lightcraft_pipeline::profiling() {
                    use crate::media::dirty::ms;
                    let end = crate::media::dirty::clock();
                    eprintln!(
                        "  job: display {:.1} ms ({}), caches {:.1} ms, fit {:.1} ms ({}), whole job {:.1} ms",
                        ms(t_display, t_caches),
                        if self.display.is_some() { "converted" } else { "none" },
                        ms(t_caches, t_fit),
                        ms(t_fit, end),
                        if self.display_fit.is_some() { "asked" } else { "none" },
                        ms(t_job, end)
                    );
                }
                RenderResult {
                    request_id: self.request_id,
                    source_key: self.source_key,
                    photo: self.photo,
                    level: self.level,
                    key: self.key,
                    rendered: saved.map(|()| rendered),
                    gpu_fallback,
                    loaded: (!was_loaded).then_some(source),
                    quick: None,
                    display,
                    frame: None,
                    mask_planes: None,
                    changed,
                    slide_photo: None,
                }
            }
            Err(e) => self.failed(e),
        }
    }
}

/// The planes `ask` names for `req`: from the GPU's masks when `gpu` is set and it renders them, else the CPU's. The stage caches
/// `stages` hold the evaluated alphas of the render that went before, so nothing is evaluated again.
fn masks_of(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
    ask: &lightcraft_pipeline::masks::PlanesAsk,
) -> Arc<MaskPlanes> {
    #[cfg(not(target_arch = "wasm32"))]
    let on_gpu = gpu.then(|| lightcraft_gpu::mask_planes(src, info, s, req, stages, ask)).flatten();
    #[cfg(target_arch = "wasm32")]
    let on_gpu = {
        let _ = gpu;
        None::<lightcraft_pipeline::masks::PlanesOut>
    };
    let out = on_gpu.unwrap_or_else(|| lightcraft_pipeline::mask_planes(src, info, s, req, stages, ask));
    Arc::new(MaskPlanes::of(out))
}

/// Keep `image` as a job's thumbnail. With `require`, one that could not be kept is an error.
fn keep_thumbnail(cache: &PreviewCache, generation: u64, key: Hash128, image: Arc<Rgba8>, require: bool) -> Result<(), String> {
    if !cache.put_at(generation, key, image) && require {
        log::warn!("building previews: the grid thumbnail could not be kept");
        Err("the grid thumbnail could not be kept".to_string())
    } else {
        Ok(())
    }
}

/// `img` fitted into `max_w × max_h` (its aspect kept), when it is big enough to need no
/// enlarging (within [`VIEW_REUSE_SLACK`]): as it is, or shrunk by averaging.
pub fn fit_cached(img: &Rgba8, max_w: usize, max_h: usize) -> Option<Rgba8> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    if !s.is_finite() || s > 1.0 + VIEW_REUSE_SLACK {
        return None;
    }
    let (nw, nh) = (((w as f64 * s).round() as usize).clamp(1, w), ((h as f64 * s).round() as usize).clamp(1, h));
    if nw == w && nh == h {
        return Some(img.clone());
    }
    Some(shrink_rgba(img, nw, nh))
}

/// `img` shrunk to `nw × nh` (no larger than it), each pixel the average of the ones it covers.
fn shrink_rgba(img: &Rgba8, nw: usize, nh: usize) -> Rgba8 {
    let (w, h) = (img.width, img.height);
    let (nw, nh) = (nw.clamp(1, w.max(1)), nh.clamp(1, h.max(1)));
    // the source columns / rows each output column / row covers: [start, end)
    let spans = |n: usize, of: usize| -> Vec<(usize, usize)> {
        (0..n)
            .map(|i| {
                let a = i.saturating_mul(of) / n;
                let b = (i.saturating_add(1).saturating_mul(of) / n).max(a.saturating_add(1)).min(of);
                (a, b)
            })
            .collect()
    };
    let (xs, ys) = (spans(nw, w), spans(nh, h));
    let mut data = Vec::with_capacity(nw.saturating_mul(nh));
    let mut row = vec![[0u32; 4]; nw];
    for &(y0, y1) in &ys {
        row.iter_mut().for_each(|r| *r = [0; 4]);
        for y in y0..y1 {
            let Some(line) = img.data.get(y * w..(y + 1) * w) else { continue };
            for (acc, &(x0, x1)) in row.iter_mut().zip(&xs) {
                for px in line.get(x0..x1).unwrap_or(&[]) {
                    for (a, v) in acc.iter_mut().zip(px) {
                        *a += u32::from(*v);
                    }
                }
            }
        }
        for (acc, &(x0, x1)) in row.iter().zip(&xs) {
            let n = (x1.saturating_sub(x0).saturating_mul(y1.saturating_sub(y0))).max(1) as u32;
            data.push(acc.map(|a| ((a + n / 2) / n).min(255) as u8));
        }
    }
    Rgba8 { width: nw, height: nh, data }
}

/// Render `src`: on the GPU when `gpu` is set and a GPU is available (`lightcraft_gpu`), else on
/// the CPU, reusing `stages` either way. Both produce the same image within 1–3 LSB (see
/// `docs/gpu-pipeline.md`); `LIGHTCRAFT_GPU=0` or [`lightcraft_gpu::set_enabled`] forces the CPU.
pub fn develop(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, stages: Option<&StageCache>, gpu: bool) -> Rendered {
    develop_reporting(src, info, s, req, stages, gpu).0
}

/// [`develop`], also saying why the render fell back from the GPU to the CPU when it did (`None`:
/// it rendered on the GPU, or the GPU was not tried). The reason is this render's own, not the
/// process-wide [`lightcraft_gpu::last_fallback`].
pub fn develop_reporting(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
) -> (Rendered, Option<String>) {
    let (rendered, fallback, _) = develop_reporting_fit(src, info, s, req, stages, gpu, None);
    (rendered, fallback)
}

/// [`develop_reporting`], also giving the picture fitted to `fit` (see [`fit_for_display`]) when the GPU made it before the
/// readback: the same picture the CPU's fit gives, within a level of rounding. `None` there: fit it on the CPU.
pub fn develop_reporting_fit(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
    fit: Option<(usize, usize)>,
) -> (Rendered, Option<String>, Option<Rgba8>) {
    let (mut rendered, fallback, fitted) = develop_image(src, info, s, req, stages, gpu, fit);
    // an HDR edit's preview is its SDR rendition: its histogram shows the HDR range instead
    if let Some(h) = lightcraft_pipeline::hdr_histogram(src, info, s, req) {
        rendered.histogram = h;
    }
    (rendered, fallback, fitted)
}

/// Dispatch [`develop_reporting_fit`] or [`develop_reporting_shared`] according to `read_only`.
fn develop_reporting_for_job(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    (stages, read_only): (Option<&StageCache>, bool),
    gpu: bool,
    fit: Option<(usize, usize)>,
) -> (Rendered, Option<String>, Option<Rgba8>) {
    if read_only { develop_reporting_shared(src, info, s, req, stages, gpu, fit) } else { develop_reporting_fit(src, info, s, req, stages, gpu, fit) }
}

/// [`develop_reporting_fit`] borrowing `stages` read-only on the GPU (no mutation of `stages`,
/// CPU fallback uses no stage cache).
fn develop_reporting_shared(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
    fit: Option<(usize, usize)>,
) -> (Rendered, Option<String>, Option<Rgba8>) {
    let fallback = if gpu {
        match lightcraft_gpu::try_render_shared(src, info, s, req, stages, fit) {
            Ok((mut r, fitted)) => {
                if let Some(h) = lightcraft_pipeline::hdr_histogram(src, info, s, req) {
                    r.histogram = h;
                }
                return (r, None, fitted);
            }
            Err(lightcraft_gpu::Fallback::NotTried) => None,
            Err(lightcraft_gpu::Fallback::Failed(reason)) => Some(reason),
        }
    } else {
        None
    };
    let mut rendered = lightcraft_pipeline::render(src, info, s, req);
    if let Some(h) = lightcraft_pipeline::hdr_histogram(src, info, s, req) {
        rendered.histogram = h;
    }
    (rendered, fallback, None)
}

fn develop_image(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
    fit: Option<(usize, usize)>,
) -> (Rendered, Option<String>, Option<Rgba8>) {
    // (LUT profiles, Refine Edges and soft proofs render on the GPU too)
    let fallback = if gpu {
        let tried = match fit {
            Some(fit) => lightcraft_gpu::try_render_fit(src, info, s, req, stages, fit),
            None => lightcraft_gpu::try_render(src, info, s, req, stages).map(|r| (r, None)),
        };
        match tried {
            Ok((r, fitted)) => return (r, None, fitted),
            Err(lightcraft_gpu::Fallback::Failed(why)) => Some(why),
            Err(lightcraft_gpu::Fallback::NotTried) => None,
        }
    } else {
        None
    };
    let rendered = match stages {
        Some(st) => lightcraft_pipeline::render_cached(src, info, s, req, st),
        None => lightcraft_pipeline::render(src, info, s, req),
    };
    (rendered, fallback, None)
}

/// What [`develop_on_screen`] made.
enum OnScreen {
    /// A texture on the window's device, and the histogram (never in the browser build).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Frame(ScreenFrame, Histogram),
    /// Pixels (GPU or CPU).
    Pixels(Rendered),
}

/// [`develop`] for a render that is only drawn: a texture on the window's device when the GPU
/// renderer can hand one over, else the pixels.
fn develop_on_screen(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    fit: Option<(usize, usize)>,
    curves: Option<&[[u8; 256]; 3]>,
) -> OnScreen {
    #[cfg(not(target_arch = "wasm32"))]
    match lightcraft_gpu::render_display_for(src, info, s, req, stages, fit, curves) {
        // an HDR edit's histogram shows the HDR range, as `develop_reporting` gives it
        Some(lightcraft_gpu::Output::Display { frame, histogram }) => {
            OnScreen::Frame(frame, lightcraft_pipeline::hdr_histogram(src, info, s, req).unwrap_or(histogram))
        }
        Some(lightcraft_gpu::Output::Image(mut r)) => {
            if let Some(h) = lightcraft_pipeline::hdr_histogram(src, info, s, req) {
                r.histogram = h;
            }
            OnScreen::Pixels(r)
        }
        // (a render for the photo's pixels never answers with the masks' alphas)
        Some(lightcraft_gpu::Output::Masks(_) | lightcraft_gpu::Output::ImageFit(..)) | None => {
            OnScreen::Pixels(develop(src, info, s, req, stages, false))
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (fit, curves);
        OnScreen::Pixels(develop(src, info, s, req, stages, false))
    }
}
