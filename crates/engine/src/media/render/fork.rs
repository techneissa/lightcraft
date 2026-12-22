//! The fork's additions to `render.rs`.

use super::super::source::SourceRef;
use super::super::{Arc, DevelopSettings, Hash128, Histogram, PreviewCache, RenderRequest, Rendered, Rgb32f, Rgba8, Source, SourceInfo, StageCache};
use super::{RenderJob, RenderResult, develop_image};

/// The view preview a grid thumbnail makes from its decode ([`RenderJob::view_after`]): the preview build's view job of
/// the photo, and the loupe's canvas the build judges it by (`cmd::previews::already_built`).
#[derive(Clone)]
pub struct ViewAlongside {
    pub job: RenderJob,
    pub loupe: (usize, usize),
}

/// A grid thumbnail's photo's view preview, from the decode the thumbnail was cut from ([`RenderJob::run_then`]).
pub struct ViewAfter(pub(super) RenderJob);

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

    pub(super) fn of(out: lightcraft_pipeline::masks::PlanesOut) -> MaskPlanes {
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

pub(super) static PLANES_MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times mask planes have been read out of a render (to be handed to a frontend) in this process: a test counts what
/// showing, hiding and dragging make. A render that finds the asker holds the planes makes none.
pub fn planes_made() -> u64 {
    PLANES_MADE.load(std::sync::atomic::Ordering::Relaxed)
}

impl RenderJob {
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

    /// Stop at the next check once `stop` is set ([`Self::stop`]).
    pub fn with_stop(mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.stop = Some(stop);
        self
    }

    /// Whether the job was told to stop ([`Self::stop`]).
    pub(super) fn stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// [`Self::run`], handing back the view preview a grid thumbnail leaves for after it ([`Self::view_after`]) instead
    /// of making it first: a frontend shows the thumbnail, then runs [`ViewAfter::run`] on the same worker.
    pub fn run_then(self) -> (RenderResult, Option<ViewAfter>) {
        let failed = self.failed(String::new());
        crate::guard::catch("the render", || self.run_split()).unwrap_or_else(|e| (RenderResult { rendered: Err(e), ..failed }, None))
    }

    pub(super) fn run_split(mut self) -> (RenderResult, Option<ViewAfter>) {
        match self.view_after.take() {
            Some(view) => self.run_with_view(*view),
            None => (self.run_unguarded(false), None),
        }
    }

    /// This grid thumbnail and `view`, its photo's view preview, from one decode (issue #221). A raw costs about the
    /// same to decode at any size below its full one (the Mac's decoder 361 ms at 512 px, 345 ms at 2560 on the same 36
    /// raws), so the thumbnail is cut from the view's source, as a preview build cuts it, and the view is rendered from
    /// it and kept where the build and the loupe look for it: neither decodes the photo again. The thumbnail is
    /// rendered first and handed back; the view is what is left for after it, only when the thumbnail had to be
    /// rendered, the view isn't built and the GPU is ready (a render that would wait for the device is left to the
    /// build). Otherwise, or when the view's source can't be read, the thumbnail renders as any other.
    pub(super) fn run_with_view(self, along: ViewAlongside) -> (RenderResult, Option<ViewAfter>) {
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

    /// The corrected pictures are made per render and only weakly memoised, so the view's stage cache keeps them (else
    /// every render re-corrects and misses the stages); a render without one lets the kept ones go. `corrected` is
    /// `plain` with its reflection correction, `defringed` that with AI Defringe's.
    pub(super) fn keep_corrections(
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
}

/// The planes `ask` names for `req`: from the GPU's masks when `gpu` is set and it renders them, else the CPU's. The stage caches
/// `stages` hold the evaluated alphas of the render that went before, so nothing is evaluated again.
pub(super) fn masks_of(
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
pub(super) fn keep_thumbnail(cache: &PreviewCache, generation: u64, key: Hash128, image: Arc<Rgba8>, require: bool) -> Result<(), String> {
    if !cache.put_at(generation, key, image) && require {
        log::warn!("building previews: the grid thumbnail could not be kept");
        Err("the grid thumbnail could not be kept".to_string())
    } else {
        Ok(())
    }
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
pub(super) fn develop_reporting_for_job(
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
pub(super) fn develop_reporting_shared(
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

/// The full picture behind a display fit, where the fit changed, and whether the device made it.
type FitMade = (Arc<Rgba8>, Option<Vec<crate::media::dirty::Rect>>, bool);

/// The request, source, photo, level and key a job's result carries.
type JobKeys = (u64, Option<Hash128>, crate::PhotoId, crate::media::SourceLevel, u64);

/// What a job for the masks' planes returns: no picture.
pub(super) fn planes_result(
    (request_id, source_key, photo, level, key): JobKeys,
    planes: Arc<MaskPlanes>,
    loaded: Option<crate::media::DecodedSource>,
) -> RenderResult {
    let none = lightcraft_raster::Rgba8 { width: 0, height: 0, data: Vec::new() };
    RenderResult {
        request_id,
        source_key,
        photo,
        level,
        key,
        rendered: Ok(Rendered { histogram: Histogram::of_srgb8(&none), image: none, deep: None }),
        gpu_fallback: None,
        loaded,
        quick: None,
        display: None,
        frame: None,
        mask_planes: Some(planes),
        changed: None,
        slide_photo: None,
    }
}

/// What the render changed on screen since the view's last one, and what the next job starts from (issue #111).
pub(super) fn changed_of(
    p: crate::media::dirty::Patch,
    stages: Option<&StageCache>,
    (converts, srgb): (Option<u64>, Option<Arc<Rgba8>>),
    fit_made: Option<FitMade>,
    image: &Rgba8,
) -> Option<crate::media::dirty::Changed> {
    let rects = match &fit_made {
        Some((_, rects, _)) => rects.clone(),
        None => p.rects().map(<[_]>::to_vec),
    };
    let size = fit_made.as_ref().map_or((image.width, image.height), |(f, ..)| (f.width, f.height));
    let fitted = fit_made.as_ref().map(|(.., device)| *device);
    // (a copy of the picture only where the next job starts from it: a job that keeps what it made, the
    // picture converted for a display, a fit made on the host)
    let converts_here = converts.is_some();
    let made = p.keeps(stages).then(|| match fit_made {
        Some((full, _, device)) => {
            crate::media::dirty::Made { srgb, converted: converts_here.then_some(full), fit: (!device).then(|| Arc::new(image.clone())) }
        }
        None => crate::media::dirty::Made { srgb, converted: converts_here.then(|| Arc::new(image.clone())), fit: None },
    });
    p.finish(stages, (converts, size, fitted), made, rects)
}

/// The profiling line of a finished job.
pub(super) fn log_times([t_job, t_display, t_caches, t_fit]: [Option<web_time::Instant>; 4], converted: bool, fitted: bool) {
    use crate::media::dirty::ms;
    let end = crate::media::dirty::clock();
    eprintln!(
        "  job: display {:.1} ms ({}), caches {:.1} ms, fit {:.1} ms ({}), whole job {:.1} ms",
        ms(t_display, t_caches),
        if converted { "converted" } else { "none" },
        ms(t_caches, t_fit),
        ms(t_fit, end),
        if fitted { "asked" } else { "none" },
        ms(t_job, end)
    );
}
