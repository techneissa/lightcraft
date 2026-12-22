//! The fork's own modules and code of this crate, kept out of official's `lib.rs`: a new module of the fork goes here,
//! and its name in the `use fork::{…}` list there.

// `fork/perf-decontam-gpu.md`
#[cfg(not(target_arch = "wasm32"))]
#[path = "decontam.rs"]
pub(crate) mod decontam;
#[cfg(not(target_arch = "wasm32"))]
#[path = "dirty.rs"]
pub(crate) mod dirty;
#[cfg(not(target_arch = "wasm32"))]
#[path = "masks.rs"]
pub(crate) mod masks;
// `fork/perf-portrait-draft.md`
#[cfg(not(target_arch = "wasm32"))]
#[path = "pre_retouch.rs"]
pub(crate) mod pre_retouch;
#[cfg(not(target_arch = "wasm32"))]
#[path = "spots_keep.rs"]
pub(crate) mod spots_keep;

#[cfg(not(target_arch = "wasm32"))]
pub use crate::ctx::readbacks;
#[cfg(not(target_arch = "wasm32"))]
pub use crate::render::{device_fits, drafts_resampled, linear_stages_made};
#[cfg(not(target_arch = "wasm32"))]
pub use decontam::edge_uploads;
#[cfg(not(target_arch = "wasm32"))]
pub use dirty::{FrameNote, HostData, TILE, host_of, keep_host, take_frame_note, tiles_rendered};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use pre_retouch::full_upload as retouch_full_upload;

use super::{ENABLED, Fallback};
#[cfg(not(target_arch = "wasm32"))]
use super::{GpuStages, Output, ctx, render, run};
use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::{RenderRequest, Rendered, SourceInfo, StageCache};
use lightcraft_raster::Rgb32f;
use std::sync::Arc;
use std::sync::atomic::Ordering;

thread_local! {
    /// The rendering preference for this thread's renders when set ([`set_enabled_here`]), instead of the process's.
    static ENABLED_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Test hook: renders on this thread take `on` as the rendering preference (`None`: the process's, [`set_enabled`]),
/// so a test that counts its renders' work is not moved between the GPU and the CPU by another test's preference.
#[doc(hidden)]
pub fn set_enabled_here(on: Option<bool>) {
    let _ = ENABLED_HERE.try_with(|c| c.set(on));
}

/// The rendering preference for this thread: [`set_enabled_here`], else [`set_enabled`].
pub(super) fn preference() -> bool {
    ENABLED_HERE.try_with(std::cell::Cell::get).ok().flatten().unwrap_or_else(|| ENABLED.load(Ordering::Relaxed))
}

/// Where the device's free memory is unknown (a Mac), size the bands of the joint colour noise reduction to
/// `bytes` each from now on. The output is the same for any size. A band is never so small that it keeps less
/// than half its rows (the rest is its halo), even when that takes more than `bytes`.
pub fn set_band_budget(bytes: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    ctx::BAND_BUDGET.store(bytes, Ordering::Relaxed);
    #[cfg(target_arch = "wasm32")]
    let _ = bytes;
}

/// What a view's GPU stages hold, by part (bytes; a buffer two parts share counts in the first).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageParts {
    /// The images of each kept output size: the resampled source, the linear image, the last output.
    pub images: usize,
    /// Their spatial planes (local contrast, sharpening, noise reduction's chromaticity…).
    pub planes: usize,
    /// The uploaded source.
    pub source: usize,
    /// The last render's mask alphas.
    pub alphas: usize,
    /// Mask alphas of earlier windows and scales.
    pub other_alphas: usize,
    /// Brush parts' planes.
    pub brushes: usize,
    /// Host images kept with the stages (the loupe job's, Auto Mask brush planes).
    pub host: usize,
    /// Spots' patches and decontaminated edges.
    pub other: usize,
}

impl StageParts {
    pub fn total(&self) -> usize {
        [self.images, self.planes, self.source, self.alphas, self.other_alphas, self.brushes, self.host, self.other]
            .iter()
            .fold(0, |a, b| a.saturating_add(*b))
    }
}

/// [`stage_bytes`] by part.
pub fn stage_parts(stages: &StageCache) -> StageParts {
    #[cfg(not(target_arch = "wasm32"))]
    {
        stages.peek_extension::<GpuStages>().map(|g| g.parts()).unwrap_or_default()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = stages;
        StageParts::default()
    }
}

/// [`try_render`], also giving the picture shrunk to fit `fit` (long edge and short edge: `(max_w, max_h)`, aspect kept) with a
/// Lanczos filter on the device before it is read back, as the CPU's `fit_for_display` does (within a level of rounding). `None` in
/// the second place: the picture already fits, a diagnostic overlay is drawn on it, the render is a window, or the device cannot hold it:
/// fit it on the CPU.
pub fn try_render_fit(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    fit: (usize, usize),
) -> Result<(Rendered, Option<lightcraft_raster::Rgba8>), Fallback> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match run(src, info, s, req, stages, false, render::Want::ImageFit(fit))? {
            render::Output::Image(r) => Ok((r, None)),
            render::Output::ImageFit(r, f) => Ok((r, f)),
            render::Output::Display { .. } | render::Output::Masks(_) => Err(Fallback::NotTried),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (src, info, s, req, stages, fit);
        Err(Fallback::NotTried)
    }
}

/// [`try_render_fit`] (or [`try_render`] when `fit` is `None`) borrowing `stages` read-only: reuses
/// its cached geometry, linear image, planes and unchanged masks without mutating or clearing the
/// view's stages (used by `Slot::BrushFull` sharing `Slot::Main`'s stages, issue #416).
pub fn try_render_shared(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    fit: Option<(usize, usize)>,
) -> Result<(Rendered, Option<lightcraft_raster::Rgba8>), Fallback> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let want = match fit {
            Some(max) => render::Want::ImageFit(max),
            None => render::Want::Image,
        };
        match run(src, info, s, req, stages, true, want)? {
            render::Output::Image(r) => Ok((r, None)),
            render::Output::ImageFit(r, f) => Ok((r, f)),
            render::Output::Display { .. } | render::Output::Masks(_) => Err(Fallback::NotTried),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (src, info, s, req, stages, fit);
        Err(Fallback::NotTried)
    }
}

/// [`render_display`], optionally shrinking the texture on the device to `fit` (Lanczos3, as
/// [`try_render_fit`]) and applying a matrix/TRC display profile's per-channel `curves` table.
#[cfg(not(target_arch = "wasm32"))]
pub fn render_display_for(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    fit: Option<(usize, usize)>,
    curves: Option<&[[u8; 256]; 3]>,
) -> Option<Output> {
    run(src, info, s, req, stages, false, render::Want::Display { fit, curves }).ok()
}

/// The planes `ask` names, as [`render`] would evaluate the masks for `req` (each with its Amount applied), without finishing the
/// photo: `lightcraft_pipeline::mask_planes` on the device. Reuses the device alphas kept with `stages`, reads back only the
/// wanted planes and none the asker holds. `None`: the GPU did not render it (use the CPU's).
#[cfg(not(target_arch = "wasm32"))]
pub fn mask_planes(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    ask: &lightcraft_pipeline::masks::PlanesAsk,
) -> Option<lightcraft_pipeline::masks::PlanesOut> {
    match run(src, info, s, req, stages, false, render::Want::MaskPlanes(ask)).ok()? {
        Output::Masks(planes) => Some(planes),
        _ => None,
    }
}
